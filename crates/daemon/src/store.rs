//! SQLite persistence. Workspaces, topics, and session events survive a daemon
//! restart, and resuming a client's event stream reads from here.

use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use anyhow::{Context, Result};
use protocol::{
    AgentCommand, Approval, ApprovalId, ArchivedTopic, ClosedWorkspace, DaemonState,
    DeviceSettings, Diff, DiffId, DiffScope, ImageId, Machine, MachineId, McpProfileId, McpServer,
    McpServerId, PermissionMode, PromptImage, Provider, Question, QuestionId, Session,
    SessionEvent, SessionEventKind, SessionId, SessionRef, SessionStatus, Terminal, TerminalId,
    TerminalStatus, Topic, TopicId, Workspace, WorkspaceId, WorkspaceMcp, Worktree, WorktreeId,
};

use crate::acp::ForkPoint;
use crate::oauth::Login;
use rusqlite::{Connection, OptionalExtension, params};

const MIGRATIONS: &[&str] = &[
    "
    CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
    CREATE TABLE workspaces (
        id TEXT PRIMARY KEY,
        name TEXT NOT NULL,
        path TEXT NOT NULL UNIQUE
    );
    CREATE TABLE topics (
        id TEXT PRIMARY KEY,
        workspace_id TEXT NOT NULL REFERENCES workspaces(id),
        name TEXT NOT NULL
    );
    CREATE TABLE worktrees (
        id TEXT PRIMARY KEY,
        topic_id TEXT NOT NULL REFERENCES topics(id),
        path TEXT NOT NULL,
        branch TEXT NOT NULL
    );
    CREATE TABLE sessions (
        id TEXT PRIMARY KEY,
        topic_id TEXT NOT NULL REFERENCES topics(id),
        worktree_id TEXT NOT NULL REFERENCES worktrees(id),
        agent TEXT NOT NULL,
        mode TEXT NOT NULL,
        model TEXT,
        status TEXT NOT NULL,
        title TEXT,
        agent_session_id TEXT
    );
    CREATE TABLE events (
        session_id TEXT NOT NULL REFERENCES sessions(id),
        seq INTEGER NOT NULL,
        at_ms INTEGER NOT NULL,
        kind TEXT NOT NULL,
        PRIMARY KEY (session_id, seq)
    ) WITHOUT ROWID;
    CREATE TABLE pending_approvals (
        id TEXT PRIMARY KEY,
        approval TEXT NOT NULL
    );
",
    "
    ALTER TABLE sessions ADD COLUMN effort TEXT;
    CREATE TABLE providers (
        agent TEXT PRIMARY KEY,
        provider TEXT NOT NULL
    );
",
    "
    ALTER TABLE sessions ADD COLUMN closed_at_ms INTEGER;
",
    // A number can only have come from the daemon, so those topics are the ones nobody named.
    // They catch up with their first tab here, because its title won't arrive again.
    "
    ALTER TABLE topics ADD COLUMN deleted_at_ms INTEGER;
    ALTER TABLE topics ADD COLUMN auto_named INTEGER NOT NULL DEFAULT 0;
    UPDATE topics SET auto_named = 1 WHERE name GLOB 'Topic #[0-9]*';
    UPDATE topics SET name = COALESCE(
        (SELECT title FROM sessions
         WHERE sessions.topic_id = topics.id AND closed_at_ms IS NULL
         ORDER BY rowid LIMIT 1),
        name
    ) WHERE auto_named = 1;
",
    "
    ALTER TABLE sessions ADD COLUMN unread INTEGER NOT NULL DEFAULT 0;
",
    // A topic's tabs share one folder now. SQLite can't drop a column a foreign key uses, so
    // `sessions.worktree_id` stays, and is kept equal to the topic's folder.
    "
    ALTER TABLE topics RENAME COLUMN deleted_at_ms TO archived_at_ms;
    ALTER TABLE topics ADD COLUMN worktree_id TEXT REFERENCES worktrees(id);
    ALTER TABLE sessions ADD COLUMN agent_cwd TEXT;
    UPDATE sessions SET agent_cwd = (SELECT path FROM worktrees WHERE id = sessions.worktree_id)
        WHERE agent_session_id IS NOT NULL;
    UPDATE topics SET worktree_id =
        (SELECT id FROM worktrees WHERE topic_id = topics.id ORDER BY rowid LIMIT 1);
    UPDATE sessions SET worktree_id =
        (SELECT worktree_id FROM topics WHERE id = sessions.topic_id);
",
    // Logins live apart from the servers, because servers go to every client and logins never
    // leave the daemon.
    "
    CREATE TABLE mcp_servers (id TEXT PRIMARY KEY, server TEXT NOT NULL);
    CREATE TABLE mcp_logins (server_id TEXT PRIMARY KEY, login TEXT NOT NULL);
    ALTER TABLE topics ADD COLUMN mcp TEXT;
",
    "
    ALTER TABLE sessions ADD COLUMN commands TEXT;
",
    // Tabs are in the order they were opened, agents and terminals together. A session from
    // before this was opened when its first event happened.
    "
    ALTER TABLE sessions ADD COLUMN opened_at_ms INTEGER NOT NULL DEFAULT 0;
    UPDATE sessions SET opened_at_ms =
        COALESCE((SELECT MIN(at_ms) FROM events WHERE events.session_id = sessions.id), 0);
    CREATE TABLE terminals (
        id TEXT PRIMARY KEY,
        topic_id TEXT NOT NULL REFERENCES topics(id),
        title TEXT,
        cwd TEXT,
        opened_at_ms INTEGER NOT NULL,
        closed_at_ms INTEGER
    );
",
    "
    CREATE TABLE paired_clients (
        key TEXT PRIMARY KEY,
        name TEXT NOT NULL,
        paired_at_ms INTEGER NOT NULL
    );
",
    // A branch keeps where it was copied from until its agent has a session of its own, so a
    // failed copy is tried again instead of starting over empty.
    "
    ALTER TABLE sessions ADD COLUMN fork_from TEXT;
",
    "
    CREATE TABLE diffs (
        id TEXT PRIMARY KEY,
        topic_id TEXT NOT NULL REFERENCES topics(id),
        scope TEXT NOT NULL,
        opened_at_ms INTEGER NOT NULL,
        closed_at_ms INTEGER
    );
",
    // MCP servers became a library that workspaces add from, each with profiles, instead of
    // device-wide servers that topics turned on or off. Logins belonged to servers and now
    // belong to profiles, so they're all dropped and logged in again under a profile's name.
    // `topics.mcp` stays, empty: dropping a column checks every foreign key again, and one
    // dangling row would keep the daemon from starting.
    "
    DROP TABLE mcp_logins;
    CREATE TABLE mcp_logins (
        profile_id TEXT PRIMARY KEY,
        server_id TEXT NOT NULL,
        login TEXT NOT NULL
    );
    DELETE FROM mcp_servers WHERE json_extract(server, '$.topic_id') IS NOT NULL;
    UPDATE mcp_servers SET server = json_set(server, '$.needs_login', json('true'))
        WHERE json_extract(server, '$.auth') IN ('needs_login', 'logged_in');
    UPDATE mcp_servers SET server = json_remove(server, '$.topic_id', '$.enabled', '$.auth');
    UPDATE topics SET mcp = NULL;
    ALTER TABLE workspaces ADD COLUMN mcp TEXT;
",
    "
    ALTER TABLE workspaces ADD COLUMN closed_at_ms INTEGER;
",
    // Subagents' events go in their session's history, marked with whose they are. A session
    // keeps the person's choices for its agent's own options, and questions wait like
    // approvals.
    "
    ALTER TABLE events ADD COLUMN subagent TEXT;
    ALTER TABLE sessions ADD COLUMN options TEXT;
    CREATE TABLE pending_questions (
        id TEXT PRIMARY KEY,
        question TEXT NOT NULL
    );
",
    // Pairing gave way to nets, which everyone joins afresh. The net's key isn't here: it
    // lives in a file of its own, which this machine's clients read too.
    "
    DROP TABLE paired_clients;
    DELETE FROM meta WHERE key = 'remote_key';
    CREATE TABLE net_entries (entry TEXT PRIMARY KEY);
",
    // Workspaces and topics can be put in any order, which starts as the order they were added.
    "
    ALTER TABLE workspaces ADD COLUMN position INTEGER NOT NULL DEFAULT 0;
    UPDATE workspaces SET position = rowid;
    ALTER TABLE topics ADD COLUMN position INTEGER NOT NULL DEFAULT 0;
    UPDATE topics SET position = rowid;
",
];

pub struct Store {
    conn: Connection,
}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        let conn = Connection::open(path)
            .with_context(|| format!("failed to open database at {}", path.display()))?;
        Self::init(conn)
    }

    fn init(mut conn: Connection) -> Result<Self> {
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;

        let applied: usize = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
        for (index, migration) in MIGRATIONS.iter().enumerate().skip(applied) {
            let tx = conn.transaction()?;
            tx.execute_batch(migration)?;
            tx.pragma_update(None, "user_version", index + 1)?;
            tx.commit()?;
        }
        Ok(Self { conn })
    }

    /// Returns this machine's ID, generating it the first time.
    pub fn machine_id(&self) -> Result<MachineId> {
        let existing: Option<String> = self
            .conn
            .query_row("SELECT value FROM meta WHERE key = 'machine_id'", [], |r| {
                r.get(0)
            })
            .optional()?;
        if let Some(id) = existing {
            return Ok(MachineId(id));
        }
        let id = crate::new_id();
        self.conn.execute(
            "INSERT INTO meta (key, value) VALUES ('machine_id', ?1)",
            [&id],
        )?;
        Ok(MachineId(id))
    }

    /// The ID of the net this device is in, and its entries.
    pub fn net(&self) -> Result<Option<(String, Vec<String>)>> {
        let id: Option<String> = self
            .conn
            .query_row("SELECT value FROM meta WHERE key = 'net_id'", [], |r| {
                r.get(0)
            })
            .optional()?;
        let Some(id) = id else { return Ok(None) };
        let entries = self.collect("SELECT entry FROM net_entries ORDER BY rowid", [], |row| {
            row.get(0)
        })?;
        Ok(Some((id, entries)))
    }

    /// Replaces the net and its entries, or forgets both.
    pub fn save_net(&mut self, net: Option<(&str, &[String])>) -> Result<()> {
        let tx = self.conn.transaction()?;
        tx.execute("DELETE FROM net_entries", [])?;
        tx.execute("DELETE FROM meta WHERE key = 'net_id'", [])?;
        if let Some((id, entries)) = net {
            tx.execute("INSERT INTO meta (key, value) VALUES ('net_id', ?1)", [id])?;
            for entry in entries {
                tx.execute(
                    "INSERT OR IGNORE INTO net_entries (entry) VALUES (?1)",
                    [entry],
                )?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// The name someone gave this machine, if they did.
    pub fn machine_name(&self) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                "SELECT value FROM meta WHERE key = 'machine_name'",
                [],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// `None` forgets the name, so the machine goes back to its hostname.
    pub fn set_machine_name(&self, name: Option<&str>) -> Result<()> {
        match name {
            Some(name) => self.conn.execute(
                "INSERT INTO meta (key, value) VALUES ('machine_name', ?1)
                 ON CONFLICT (key) DO UPDATE SET value = excluded.value",
                [name],
            )?,
            None => self
                .conn
                .execute("DELETE FROM meta WHERE key = 'machine_name'", [])?,
        };
        Ok(())
    }

    pub fn load_state(&self, machine: Machine) -> Result<DaemonState> {
        let mut workspaces = self.collect(
            "SELECT id, name, path, mcp FROM workspaces WHERE closed_at_ms IS NULL
             ORDER BY position, rowid",
            [],
            workspace_row,
        )?;
        for workspace in &mut workspaces {
            self.fill_workspace(workspace)?;
        }
        let providers: Vec<String> =
            self.collect("SELECT provider FROM providers ORDER BY rowid", [], |row| {
                row.get(0)
            })?;
        let mcp_servers: Vec<String> =
            self.collect("SELECT server FROM mcp_servers ORDER BY rowid", [], |row| {
                row.get(0)
            })?;
        Ok(DaemonState {
            machine,
            workspaces,
            approvals: vec![],
            questions: vec![],
            session_options: BTreeMap::new(),
            session_tasks: BTreeMap::new(),
            providers: providers
                .iter()
                .map(|provider| serde_json::from_str(provider))
                .collect::<Result<_, _>>()?,
            drafts: self.meta_json("drafts")?,
            draft_images: self.meta_json("draft_images")?,
            commands: self.commands(
                "SELECT sessions.id, sessions.commands FROM sessions
                 JOIN topics ON topics.id = sessions.topic_id
                 JOIN workspaces ON workspaces.id = topics.workspace_id
                 WHERE sessions.closed_at_ms IS NULL AND topics.archived_at_ms IS NULL
                     AND workspaces.closed_at_ms IS NULL AND sessions.commands IS NOT NULL",
                [],
            )?,
            settings: self.device_settings()?,
            awake_until_ms: self.meta_json("awake_until_ms")?,
            mcp_servers: mcp_servers
                .iter()
                .filter_map(|server| serde_json::from_str(server).ok())
                .collect(),
            // The core fills these in: the net needs its key, and only a running daemon
            // has devices waiting.
            net: None,
            join_requests: Vec::new(),
            clones: Vec::new(),
            config: Box::default(),
        })
    }

    /// Like drafts, a value a newer version wrote that doesn't parse falls back to the defaults.
    fn device_settings(&self) -> Result<DeviceSettings> {
        let stored: Option<String> = self
            .conn
            .query_row("SELECT value FROM meta WHERE key = 'settings'", [], |r| {
                r.get(0)
            })
            .optional()?;
        Ok(stored
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default())
    }

    pub fn set_device_settings(&self, settings: &DeviceSettings) -> Result<()> {
        self.conn.execute(
            "INSERT INTO meta (key, value) VALUES ('settings', ?1)
             ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            [serde_json::to_string(settings)?],
        )?;
        Ok(())
    }

    /// Kept so a daemon that restarts mid-way keeps the machine awake for the rest of it.
    pub fn set_awake_until(&self, until_ms: Option<i64>) -> Result<()> {
        match until_ms {
            Some(until_ms) => self.conn.execute(
                "INSERT INTO meta (key, value) VALUES ('awake_until_ms', ?1)
                 ON CONFLICT (key) DO UPDATE SET value = excluded.value",
                [until_ms.to_string()],
            )?,
            None => self
                .conn
                .execute("DELETE FROM meta WHERE key = 'awake_until_ms'", [])?,
        };
        Ok(())
    }

    /// Its topics with their tabs, archived ones aside.
    fn fill_workspace(&self, workspace: &mut Workspace) -> Result<()> {
        workspace.topics = self.collect(
            "SELECT id, name, worktree_id FROM topics
             WHERE workspace_id = ?1 AND archived_at_ms IS NULL ORDER BY position, rowid",
            [&workspace.id.0],
            topic_row,
        )?;
        for topic in &mut workspace.topics {
            self.fill_topic(topic)?;
        }
        Ok(())
    }

    fn fill_topic(&self, topic: &mut Topic) -> Result<()> {
        topic.worktrees = self.collect(
            "SELECT id, path, branch FROM worktrees WHERE topic_id = ?1 ORDER BY rowid",
            [&topic.id.0],
            |row| {
                Ok(Worktree {
                    id: WorktreeId(row.get(0)?),
                    path: row.get(1)?,
                    branch: row.get(2)?,
                })
            },
        )?;
        topic.sessions = self.collect(
            "SELECT id, agent, mode, model, status, title, effort, unread, opened_at_ms
             FROM sessions WHERE topic_id = ?1 AND closed_at_ms IS NULL ORDER BY rowid",
            [&topic.id.0],
            |row| {
                let mode: String = row.get(2)?;
                let status: String = row.get(4)?;
                Ok(Session {
                    id: SessionId(row.get(0)?),
                    agent: row.get(1)?,
                    mode: from_column::<PermissionMode>(&mode),
                    model: row.get(3)?,
                    effort: row.get(6)?,
                    status: from_column::<SessionStatus>(&status),
                    title: row.get(5)?,
                    unread: row.get(7)?,
                    opened_at_ms: row.get(8)?,
                })
            },
        )?;
        // No shell outlives the daemon, so each starts again when it's next shown.
        topic.terminals = self.collect(
            "SELECT id, title, opened_at_ms
             FROM terminals WHERE topic_id = ?1 AND closed_at_ms IS NULL ORDER BY rowid",
            [&topic.id.0],
            |row| {
                Ok(Terminal {
                    id: TerminalId(row.get(0)?),
                    title: row.get(1)?,
                    status: TerminalStatus::Stopped,
                    opened_at_ms: row.get(2)?,
                })
            },
        )?;
        // What a diff shows is read again once the daemon is asked.
        topic.diffs = self.collect(
            "SELECT id, scope, opened_at_ms
             FROM diffs WHERE topic_id = ?1 AND closed_at_ms IS NULL ORDER BY rowid",
            [&topic.id.0],
            |row| {
                let scope: String = row.get(1)?;
                Ok(Diff {
                    id: DiffId(row.get(0)?),
                    // Like drafts, a scope a newer version wrote that doesn't parse is lost.
                    scope: serde_json::from_str(&scope).unwrap_or(DiffScope::Unknown),
                    opened_at_ms: row.get(2)?,
                    revision: 0,
                })
            },
        )?;
        Ok(())
    }

    /// An archived topic with its tabs and the workspace it's in.
    pub fn archived_topic(&self, id: &TopicId) -> Result<Option<(WorkspaceId, Topic)>> {
        let found = self
            .conn
            .query_row(
                "SELECT id, name, worktree_id, workspace_id FROM topics
                 WHERE id = ?1 AND archived_at_ms IS NOT NULL",
                [&id.0],
                |row| Ok((topic_row(row)?, WorkspaceId(row.get(3)?))),
            )
            .optional()?;
        let Some((mut topic, workspace_id)) = found else {
            return Ok(None);
        };
        self.fill_topic(&mut topic)?;
        Ok(Some((workspace_id, topic)))
    }

    /// Newest first.
    pub fn archived_topics(&self) -> Result<Vec<ArchivedTopic>> {
        self.collect(
            "SELECT id, workspace_id, name, archived_at_ms FROM topics
             WHERE archived_at_ms IS NOT NULL ORDER BY archived_at_ms DESC, rowid DESC",
            [],
            |row| {
                Ok(ArchivedTopic {
                    id: TopicId(row.get(0)?),
                    workspace_id: WorkspaceId(row.get(1)?),
                    name: row.get(2)?,
                    archived_at_ms: row.get(3)?,
                })
            },
        )
    }

    /// A closed workspace with its topics and their tabs, as opening it brings them back.
    pub fn closed_workspace(&self, id: &WorkspaceId) -> Result<Option<Workspace>> {
        let found = self
            .conn
            .query_row(
                "SELECT id, name, path, mcp FROM workspaces
                 WHERE id = ?1 AND closed_at_ms IS NOT NULL",
                [&id.0],
                workspace_row,
            )
            .optional()?;
        let Some(mut workspace) = found else {
            return Ok(None);
        };
        self.fill_workspace(&mut workspace)?;
        Ok(Some(workspace))
    }

    /// The closed workspace at a repo's path, which adding that path again opens.
    pub fn closed_workspace_at(&self, path: &str) -> Result<Option<WorkspaceId>> {
        Ok(self
            .conn
            .query_row(
                "SELECT id FROM workspaces WHERE path = ?1 AND closed_at_ms IS NOT NULL",
                [path],
                |row| Ok(WorkspaceId(row.get(0)?)),
            )
            .optional()?)
    }

    /// Newest first.
    pub fn closed_workspaces(&self) -> Result<Vec<ClosedWorkspace>> {
        self.collect(
            "SELECT id, name, path, closed_at_ms,
                 (SELECT COUNT(*) FROM topics
                  WHERE workspace_id = workspaces.id AND archived_at_ms IS NULL)
             FROM workspaces WHERE closed_at_ms IS NOT NULL
             ORDER BY closed_at_ms DESC, rowid DESC",
            [],
            |row| {
                Ok(ClosedWorkspace {
                    id: WorkspaceId(row.get(0)?),
                    name: row.get(1)?,
                    path: row.get(2)?,
                    closed_at_ms: row.get(3)?,
                    topics: row.get(4)?,
                })
            },
        )
    }

    /// How many open workspaces come before this one, which is where opening it puts it.
    pub fn workspace_position(&self, id: &WorkspaceId) -> Result<u32> {
        Ok(self.conn.query_row(
            "SELECT COUNT(*) FROM workspaces WHERE closed_at_ms IS NULL
             AND (position, rowid) < (SELECT position, rowid FROM workspaces WHERE id = ?1)",
            [&id.0],
            |row| row.get(0),
        )?)
    }

    /// How many of its workspace's open topics come before this one, which is where restoring
    /// it puts it.
    pub fn topic_position(&self, id: &TopicId) -> Result<u32> {
        Ok(self.conn.query_row(
            "SELECT COUNT(*) FROM topics AS other, topics AS this
             WHERE this.id = ?1 AND other.workspace_id = this.workspace_id
             AND other.archived_at_ms IS NULL
             AND (other.position, other.rowid) < (this.position, this.rowid)",
            [&id.0],
            |row| row.get(0),
        )?)
    }

    /// Puts the open workspaces in `order`, which names each of them.
    pub fn reorder_workspaces(&self, order: &[WorkspaceId]) -> Result<()> {
        let ids: Vec<&str> = order.iter().map(|id| id.0.as_str()).collect();
        self.reorder("workspaces", &ids)
    }

    /// Puts a workspace's open topics in `order`, which names each of them.
    pub fn reorder_topics(&self, order: &[TopicId]) -> Result<()> {
        let ids: Vec<&str> = order.iter().map(|id| id.0.as_str()).collect();
        self.reorder("topics", &ids)
    }

    /// Hands the positions these rows have between them out again in the new order, so closed
    /// and archived ones keep their places among them and come back where they were.
    fn reorder(&self, table: &str, ids: &[&str]) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        let mut positions = Vec::with_capacity(ids.len());
        for id in ids {
            let position: i64 = tx.query_row(
                &format!("SELECT position FROM {table} WHERE id = ?1"),
                [id],
                |row| row.get(0),
            )?;
            positions.push(position);
        }
        positions.sort_unstable();
        // Tied positions fall back to the order rows were added in, so they're spread apart.
        for index in 1..positions.len() {
            positions[index] = positions[index].max(positions[index - 1] + 1);
        }
        for (id, position) in ids.iter().zip(positions) {
            tx.execute(
                &format!("UPDATE {table} SET position = ?2 WHERE id = ?1"),
                params![id, position],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Every topic a workspace has, archived ones too, with their tabs.
    pub fn every_topic(&self, workspace_id: &WorkspaceId) -> Result<Vec<Topic>> {
        let mut topics = self.collect(
            "SELECT id, name, worktree_id FROM topics WHERE workspace_id = ?1
             ORDER BY position, rowid",
            [&workspace_id.0],
            topic_row,
        )?;
        for topic in &mut topics {
            self.fill_topic(topic)?;
        }
        Ok(topics)
    }

    /// The branch each of a topic's worktrees was made with, which is the one tectr owns.
    /// What's checked out there now can differ.
    pub fn made_branches(&self, topic_id: &TopicId) -> Result<Vec<(WorktreeId, String)>> {
        self.collect(
            "SELECT id, branch FROM worktrees WHERE topic_id = ?1 ORDER BY rowid",
            [&topic_id.0],
            |row| Ok((WorktreeId(row.get(0)?), row.get(1)?)),
        )
    }

    /// A value written by a newer version might not parse. Losing drafts is better than
    /// not starting.
    fn meta_json<T: serde::de::DeserializeOwned + Default>(&self, key: &str) -> Result<T> {
        let stored: Option<String> = self
            .conn
            .query_row("SELECT value FROM meta WHERE key = ?1", [key], |r| r.get(0))
            .optional()?;
        Ok(stored
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default())
    }

    /// The commands of the open tabs `sql` selects, as `(id, commands)`. Like drafts, a list a
    /// newer version wrote that doesn't parse is lost, and the agent sends it again anyway.
    fn commands(
        &self,
        sql: &str,
        params: impl rusqlite::Params,
    ) -> Result<BTreeMap<SessionId, Vec<AgentCommand>>> {
        let rows: Vec<(String, String)> =
            self.collect(sql, params, |row| Ok((row.get(0)?, row.get(1)?)))?;
        Ok(rows
            .into_iter()
            .filter_map(|(id, text)| {
                let mut commands: Vec<AgentCommand> = serde_json::from_str(&text).ok()?;
                // One stored before tectr took a command over still has it.
                commands.retain(|command| protocol::tectr_owned_command(&command.name).is_none());
                Some((SessionId(id), commands))
            })
            .collect())
    }

    /// The commands of an archived topic's open tabs, for restoring it.
    pub fn topic_commands(
        &self,
        topic_id: &TopicId,
    ) -> Result<BTreeMap<SessionId, Vec<AgentCommand>>> {
        self.commands(
            "SELECT id, commands FROM sessions
             WHERE topic_id = ?1 AND closed_at_ms IS NULL AND commands IS NOT NULL",
            [&topic_id.0],
        )
    }

    pub fn set_session_commands(&self, id: &SessionId, commands: &[AgentCommand]) -> Result<()> {
        let text = if commands.is_empty() {
            None
        } else {
            Some(serde_json::to_string(commands)?)
        };
        self.conn.execute(
            "UPDATE sessions SET commands = ?2 WHERE id = ?1",
            params![id.0, text],
        )?;
        Ok(())
    }

    pub fn set_drafts(
        &self,
        drafts: &BTreeMap<SessionId, String>,
        images: &BTreeMap<SessionId, Vec<PromptImage>>,
    ) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        for (key, value) in [
            ("drafts", serde_json::to_string(drafts)?),
            ("draft_images", serde_json::to_string(images)?),
        ] {
            tx.execute(
                "INSERT INTO meta (key, value) VALUES (?1, ?2)
                 ON CONFLICT (key) DO UPDATE SET value = excluded.value",
                [key, &value],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Takes a session out of the app. Its events stay, because they're the record of what
    /// the agent did.
    pub fn close_session(&self, id: &SessionId, at_ms: i64) -> Result<()> {
        self.conn.execute(
            "UPDATE sessions SET closed_at_ms = ?2 WHERE id = ?1",
            params![id.0, at_ms],
        )?;
        Ok(())
    }

    pub fn insert_terminal(
        &self,
        topic_id: &TopicId,
        terminal: &Terminal,
        cwd: &str,
    ) -> Result<()> {
        self.conn.execute(
            "INSERT INTO terminals (id, topic_id, title, cwd, opened_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                terminal.id.0,
                topic_id.0,
                terminal.title,
                cwd,
                terminal.opened_at_ms
            ],
        )?;
        Ok(())
    }

    pub fn set_terminal_title(&self, id: &TerminalId, title: Option<&str>) -> Result<()> {
        self.conn.execute(
            "UPDATE terminals SET title = ?2 WHERE id = ?1",
            params![id.0, title],
        )?;
        Ok(())
    }

    /// Where its shell last was, which the next one starts in.
    pub fn terminal_cwd(&self, id: &TerminalId) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row("SELECT cwd FROM terminals WHERE id = ?1", [&id.0], |row| {
                row.get(0)
            })
            .optional()?
            .flatten())
    }

    pub fn set_terminal_cwd(&self, id: &TerminalId, cwd: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE terminals SET cwd = ?2 WHERE id = ?1",
            params![id.0, cwd],
        )?;
        Ok(())
    }

    pub fn close_terminal(&self, id: &TerminalId, at_ms: i64) -> Result<()> {
        self.conn.execute(
            "UPDATE terminals SET closed_at_ms = ?2 WHERE id = ?1",
            params![id.0, at_ms],
        )?;
        Ok(())
    }

    pub fn insert_diff(&self, topic_id: &TopicId, diff: &Diff) -> Result<()> {
        self.conn.execute(
            "INSERT INTO diffs (id, topic_id, scope, opened_at_ms) VALUES (?1, ?2, ?3, ?4)",
            params![
                diff.id.0,
                topic_id.0,
                serde_json::to_string(&diff.scope)?,
                diff.opened_at_ms
            ],
        )?;
        Ok(())
    }

    pub fn set_diff_scope(&self, id: &DiffId, scope: &DiffScope) -> Result<()> {
        self.conn.execute(
            "UPDATE diffs SET scope = ?2 WHERE id = ?1",
            params![id.0, serde_json::to_string(scope)?],
        )?;
        Ok(())
    }

    pub fn close_diff(&self, id: &DiffId, at_ms: i64) -> Result<()> {
        self.conn.execute(
            "UPDATE diffs SET closed_at_ms = ?2 WHERE id = ?1",
            params![id.0, at_ms],
        )?;
        Ok(())
    }

    fn collect<P: rusqlite::Params, T>(
        &self,
        sql: &str,
        params: P,
        map: impl FnMut(&rusqlite::Row<'_>) -> rusqlite::Result<T>,
    ) -> Result<Vec<T>> {
        let mut statement = self.conn.prepare_cached(sql)?;
        let rows = statement.query_map(params, map)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn insert_workspace(&self, workspace: &Workspace) -> Result<()> {
        self.conn.execute(
            "INSERT INTO workspaces (id, name, path, position)
             VALUES (?1, ?2, ?3, (SELECT COALESCE(MAX(position), 0) + 1 FROM workspaces))",
            params![workspace.id.0, workspace.name, workspace.path],
        )?;
        Ok(())
    }

    /// `auto_named` says nobody chose this name, so the topic may go by its first tab's title.
    pub fn insert_topic(
        &self,
        workspace_id: &WorkspaceId,
        topic: &Topic,
        auto_named: bool,
    ) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        tx.execute(
            "INSERT INTO topics (id, workspace_id, name, auto_named, position)
             VALUES (?1, ?2, ?3, ?4, (SELECT COALESCE(MAX(position), 0) + 1 FROM topics))",
            params![topic.id.0, workspace_id.0, topic.name, auto_named],
        )?;
        for worktree in &topic.worktrees {
            tx.execute(
                "INSERT INTO worktrees (id, topic_id, path, branch) VALUES (?1, ?2, ?3, ?4)",
                params![worktree.id.0, topic.id.0, worktree.path, worktree.branch],
            )?;
        }
        // Set after its worktrees, because it points at one of them.
        tx.execute(
            "UPDATE topics SET worktree_id = ?2 WHERE id = ?1",
            params![topic.id.0, topic.worktree_id.0],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// `branch` is the one it's made with, which tectr owns unless it's the repo's own folder.
    pub fn insert_worktree(&self, topic_id: &TopicId, worktree: &Worktree) -> Result<()> {
        self.conn.execute(
            "INSERT INTO worktrees (id, topic_id, path, branch) VALUES (?1, ?2, ?3, ?4)",
            params![worktree.id.0, topic_id.0, worktree.path, worktree.branch],
        )?;
        Ok(())
    }

    /// Moves the topic and all its tabs to one of its worktrees.
    pub fn set_topic_worktree(&self, topic_id: &TopicId, worktree_id: &WorktreeId) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        tx.execute(
            "UPDATE topics SET worktree_id = ?2 WHERE id = ?1",
            params![topic_id.0, worktree_id.0],
        )?;
        tx.execute(
            "UPDATE sessions SET worktree_id = ?2 WHERE topic_id = ?1",
            params![topic_id.0, worktree_id.0],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// A name a person chose, which nothing changes on its own after this.
    pub fn rename_topic(&self, id: &TopicId, name: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE topics SET name = ?2, auto_named = 0 WHERE id = ?1",
            params![id.0, name],
        )?;
        Ok(())
    }

    /// Says whether the topic took the name, which it only does if nobody chose its name.
    pub fn auto_name_topic(&self, id: &TopicId, name: &str) -> Result<bool> {
        let changed = self.conn.execute(
            "UPDATE topics SET name = ?2 WHERE id = ?1 AND auto_named = 1",
            params![id.0, name],
        )?;
        Ok(changed > 0)
    }

    /// Takes a topic out of the app, keeping its tabs and their events. Only the folder its
    /// tabs work in is remembered, because that's the one restoring makes again.
    pub fn archive_topic(&self, id: &TopicId, at_ms: i64) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        tx.execute(
            "UPDATE topics SET archived_at_ms = ?2 WHERE id = ?1",
            params![id.0, at_ms],
        )?;
        tx.execute(
            "DELETE FROM worktrees WHERE topic_id = ?1
             AND id IS NOT (SELECT worktree_id FROM topics WHERE id = ?1)",
            [&id.0],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn close_workspace(&self, id: &WorkspaceId, at_ms: i64) -> Result<()> {
        self.conn.execute(
            "UPDATE workspaces SET closed_at_ms = ?2 WHERE id = ?1",
            params![id.0, at_ms],
        )?;
        Ok(())
    }

    pub fn open_workspace(&self, id: &WorkspaceId) -> Result<()> {
        self.conn.execute(
            "UPDATE workspaces SET closed_at_ms = NULL WHERE id = ?1",
            [&id.0],
        )?;
        Ok(())
    }

    /// Forgets a workspace and everything in it, transcripts included.
    pub fn remove_workspace(&self, id: &WorkspaceId) -> Result<()> {
        const TOPICS: &str = "SELECT id FROM topics WHERE workspace_id = ?1";
        let tx = self.conn.unchecked_transaction()?;
        let sessions = format!("SELECT id FROM sessions WHERE topic_id IN ({TOPICS})");
        tx.execute(
            &format!("DELETE FROM events WHERE session_id IN ({sessions})"),
            [&id.0],
        )?;
        for table in ["sessions", "terminals", "diffs"] {
            tx.execute(
                &format!("DELETE FROM {table} WHERE topic_id IN ({TOPICS})"),
                [&id.0],
            )?;
        }
        // A topic points at one of its worktrees, so that goes first.
        tx.execute(
            "UPDATE topics SET worktree_id = NULL WHERE workspace_id = ?1",
            [&id.0],
        )?;
        tx.execute(
            &format!("DELETE FROM worktrees WHERE topic_id IN ({TOPICS})"),
            [&id.0],
        )?;
        tx.execute("DELETE FROM topics WHERE workspace_id = ?1", [&id.0])?;
        tx.execute("DELETE FROM workspaces WHERE id = ?1", [&id.0])?;
        tx.commit()?;
        Ok(())
    }

    pub fn restore_topic(&self, id: &TopicId) -> Result<()> {
        self.conn.execute(
            "UPDATE topics SET archived_at_ms = NULL WHERE id = ?1",
            [&id.0],
        )?;
        Ok(())
    }

    pub fn insert_session(&self, topic_id: &TopicId, session: &Session) -> Result<()> {
        self.conn.execute(
            "INSERT INTO sessions (id, topic_id, worktree_id, agent, mode, model, status, title, effort, unread, opened_at_ms)
             VALUES (?1, ?2, (SELECT worktree_id FROM topics WHERE id = ?2), ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                session.id.0,
                topic_id.0,
                session.agent,
                to_column(&session.mode),
                session.model,
                to_column(&session.status),
                session.title,
                session.effort,
                session.unread,
                session.opened_at_ms,
            ],
        )?;
        Ok(())
    }

    /// Keeps a provider's place in the list when it's refreshed.
    pub fn upsert_provider(&self, provider: &Provider) -> Result<()> {
        self.conn.execute(
            "INSERT INTO providers (agent, provider) VALUES (?1, ?2)
             ON CONFLICT (agent) DO UPDATE SET provider = excluded.provider",
            params![provider.agent, serde_json::to_string(provider)?],
        )?;
        Ok(())
    }

    /// Keeps a server's place in the list when it changes.
    pub fn upsert_mcp_server(&self, server: &McpServer) -> Result<()> {
        self.conn.execute(
            "INSERT INTO mcp_servers (id, server) VALUES (?1, ?2)
             ON CONFLICT (id) DO UPDATE SET server = excluded.server",
            params![server.id.0, serde_json::to_string(server)?],
        )?;
        Ok(())
    }

    /// Its logins go too, and workspaces that had it lose it.
    pub fn remove_mcp_server(&self, id: &McpServerId) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        tx.execute("DELETE FROM mcp_servers WHERE id = ?1", [&id.0])?;
        tx.execute("DELETE FROM mcp_logins WHERE server_id = ?1", [&id.0])?;
        let workspaces: Vec<(String, String)> = {
            let mut statement =
                tx.prepare("SELECT id, mcp FROM workspaces WHERE mcp IS NOT NULL")?;
            let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        for (workspace, text) in workspaces {
            let mut mcp: BTreeMap<McpServerId, WorkspaceMcp> =
                serde_json::from_str(&text).unwrap_or_default();
            if mcp.remove(id).is_some() {
                tx.execute(
                    "UPDATE workspaces SET mcp = ?2 WHERE id = ?1",
                    params![workspace, serde_json::to_string(&mcp)?],
                )?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn set_workspace_mcp(
        &self,
        id: &WorkspaceId,
        mcp: &BTreeMap<McpServerId, WorkspaceMcp>,
    ) -> Result<()> {
        self.conn.execute(
            "UPDATE workspaces SET mcp = ?2 WHERE id = ?1",
            params![id.0, serde_json::to_string(mcp)?],
        )?;
        Ok(())
    }

    pub fn mcp_login(&self, profile: &McpProfileId) -> Result<Option<Login>> {
        let stored: Option<String> = self
            .conn
            .query_row(
                "SELECT login FROM mcp_logins WHERE profile_id = ?1",
                [&profile.0],
                |row| row.get(0),
            )
            .optional()?;
        Ok(stored.and_then(|text| serde_json::from_str(&text).ok()))
    }

    /// Any login of the server's profiles, whose registered client a new profile can reuse.
    pub fn any_mcp_login(&self, server: &McpServerId) -> Result<Option<Login>> {
        let stored: Option<String> = self
            .conn
            .query_row(
                "SELECT login FROM mcp_logins WHERE server_id = ?1 ORDER BY rowid LIMIT 1",
                [&server.0],
                |row| row.get(0),
            )
            .optional()?;
        Ok(stored.and_then(|text| serde_json::from_str(&text).ok()))
    }

    pub fn set_mcp_login(
        &self,
        server: &McpServerId,
        profile: &McpProfileId,
        login: &Login,
    ) -> Result<()> {
        self.conn.execute(
            "INSERT INTO mcp_logins (profile_id, server_id, login) VALUES (?1, ?2, ?3)
             ON CONFLICT (profile_id) DO UPDATE SET login = excluded.login",
            params![profile.0, server.0, serde_json::to_string(login)?],
        )?;
        Ok(())
    }

    pub fn remove_mcp_login(&self, profile: &McpProfileId) -> Result<()> {
        self.conn
            .execute("DELETE FROM mcp_logins WHERE profile_id = ?1", [&profile.0])?;
        Ok(())
    }

    /// Every login of a server, because they were made for an address it no longer has.
    pub fn remove_mcp_logins(&self, server: &McpServerId) -> Result<()> {
        self.conn
            .execute("DELETE FROM mcp_logins WHERE server_id = ?1", [&server.0])?;
        Ok(())
    }

    pub fn remove_provider(&self, agent: &str) -> Result<()> {
        self.conn
            .execute("DELETE FROM providers WHERE agent = ?1", [agent])?;
        Ok(())
    }

    pub fn update_session(&self, session: &Session) -> Result<()> {
        self.conn.execute(
            "UPDATE sessions SET status = ?2, title = ?3, mode = ?4, model = ?5, effort = ?6, unread = ?7
             WHERE id = ?1",
            params![
                session.id.0,
                to_column(&session.status),
                session.title,
                to_column(&session.mode),
                session.model,
                session.effort,
                session.unread,
            ],
        )?;
        Ok(())
    }

    /// The agent's own ID for this session, used to resume it after its
    /// process has gone away.
    pub fn agent_session_id(&self, session_id: &SessionId) -> Result<Option<String>> {
        Ok(self.conn.query_row(
            "SELECT agent_session_id FROM sessions WHERE id = ?1",
            [&session_id.0],
            |row| row.get(0),
        )?)
    }

    pub fn set_agent_session_id(&self, session_id: &SessionId, agent_id: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE sessions SET agent_session_id = ?2 WHERE id = ?1",
            params![session_id.0, agent_id],
        )?;
        Ok(())
    }

    /// The folder the agent last heard it was working in, so it can be told when that changes.
    pub fn agent_cwd(&self, session_id: &SessionId) -> Result<Option<String>> {
        Ok(self.conn.query_row(
            "SELECT agent_cwd FROM sessions WHERE id = ?1",
            [&session_id.0],
            |row| row.get(0),
        )?)
    }

    pub fn set_agent_cwd(&self, session_id: &SessionId, cwd: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE sessions SET agent_cwd = ?2 WHERE id = ?1",
            params![session_id.0, cwd],
        )?;
        Ok(())
    }

    /// Every image a sent prompt names, in every session there's a record of.
    pub fn prompt_image_ids(&self) -> Result<HashSet<ImageId>> {
        // A prompt's kind starts with its tag, so most events are passed over without parsing.
        let kinds: Vec<String> = self.collect(
            r#"SELECT kind FROM events
               WHERE kind LIKE '{"event":"user_prompt"%' AND kind LIKE '%"images":%'"#,
            [],
            |row| row.get(0),
        )?;
        Ok(kinds
            .iter()
            .filter_map(|kind| match serde_json::from_str(kind) {
                Ok(SessionEventKind::UserPrompt { images, .. }) => Some(images),
                _ => None,
            })
            .flatten()
            .map(|image| image.id)
            .collect())
    }

    pub fn insert_event(&self, event: &SessionEvent) -> Result<()> {
        self.conn
            .prepare_cached(
                "INSERT INTO events (session_id, seq, at_ms, kind, subagent)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
            )?
            .execute(params![
                event.session.session_id.0,
                event.seq,
                event.at_ms,
                serde_json::to_string(&event.kind)?,
                event.subagent,
            ])?;
        Ok(())
    }

    /// Adds a tab carrying on an agent's own conversation, with its history, all or nothing.
    pub fn import_session(
        &self,
        topic_id: &TopicId,
        session: &Session,
        agent_session_id: &str,
        agent_cwd: &str,
        events: &[SessionEvent],
    ) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        self.insert_session(topic_id, session)?;
        self.set_agent_session_id(&session.id, agent_session_id)?;
        self.set_agent_cwd(&session.id, agent_cwd)?;
        for event in events {
            self.insert_event(event)?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Adds a tab branched from another, with the history it copies, all or nothing.
    pub fn insert_branch(
        &self,
        topic_id: &TopicId,
        session: &Session,
        fork: &ForkPoint,
        agent_cwd: &str,
        events: &[SessionEvent],
    ) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        self.insert_session(topic_id, session)?;
        self.conn.execute(
            "UPDATE sessions SET fork_from = ?2 WHERE id = ?1",
            params![session.id.0, serde_json::to_string(fork)?],
        )?;
        self.set_agent_cwd(&session.id, agent_cwd)?;
        for event in events {
            self.insert_event(event)?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Where a branch's agent session is copied from. It only matters until it has its own.
    pub fn fork_from(&self, session_id: &SessionId) -> Result<Option<ForkPoint>> {
        let fork: Option<String> = self.conn.query_row(
            "SELECT fork_from FROM sessions WHERE id = ?1",
            [&session_id.0],
            |row| row.get(0),
        )?;
        fork.map(|fork| Ok(serde_json::from_str(&fork)?))
            .transpose()
    }

    /// The events of a session up to and including `seq`, in order.
    pub fn events_through(
        &self,
        machine_id: &MachineId,
        session_id: &SessionId,
        seq: u64,
    ) -> Result<Vec<SessionEvent>> {
        self.events_after(machine_id, session_id, 0, usize::try_from(seq)?)
    }

    /// The `seq` of a session's latest finished answer.
    pub fn last_turn_end(&self, session_id: &SessionId) -> Result<Option<u64>> {
        Ok(self
            .conn
            .query_row(
                r#"SELECT seq FROM events
                   WHERE session_id = ?1 AND kind LIKE '{"event":"turn_ended"%'
                   ORDER BY seq DESC LIMIT 1"#,
                [&session_id.0],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// The agents' own conversations open in a tab, as `(agent, agent session ID)`. Archived
    /// topics count, because restoring them brings their tabs back.
    pub fn open_agent_sessions(&self) -> Result<HashSet<(String, String)>> {
        Ok(self
            .collect(
                "SELECT agent, agent_session_id FROM sessions
                 WHERE agent_session_id IS NOT NULL AND closed_at_ms IS NULL",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?
            .into_iter()
            .collect())
    }

    pub fn events_after(
        &self,
        machine_id: &MachineId,
        session_id: &SessionId,
        after_seq: u64,
        limit: usize,
    ) -> Result<Vec<SessionEvent>> {
        let rows: Vec<(u64, i64, String, Option<String>)> = self.collect(
            "SELECT seq, at_ms, kind, subagent FROM events
             WHERE session_id = ?1 AND seq > ?2 ORDER BY seq LIMIT ?3",
            params![session_id.0, after_seq, limit],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )?;
        rows.into_iter()
            .map(|(seq, at_ms, kind, subagent)| {
                Ok(SessionEvent {
                    session: SessionRef {
                        machine_id: machine_id.clone(),
                        session_id: session_id.clone(),
                    },
                    seq,
                    at_ms,
                    kind: serde_json::from_str::<SessionEventKind>(&kind)?,
                    subagent,
                })
            })
            .collect()
    }

    pub fn last_seqs(&self) -> Result<Vec<(SessionId, u64)>> {
        self.collect(
            "SELECT session_id, MAX(seq) FROM events GROUP BY session_id",
            [],
            |row| Ok((SessionId(row.get(0)?), row.get(1)?)),
        )
    }

    pub fn insert_pending_approval(&self, approval: &Approval) -> Result<()> {
        self.conn.execute(
            "INSERT INTO pending_approvals (id, approval) VALUES (?1, ?2)",
            params![approval.id.0, serde_json::to_string(approval)?],
        )?;
        Ok(())
    }

    pub fn delete_pending_approval(&self, id: &ApprovalId) -> Result<()> {
        self.conn
            .execute("DELETE FROM pending_approvals WHERE id = ?1", [&id.0])?;
        Ok(())
    }

    pub fn pending_approvals(&self) -> Result<Vec<Approval>> {
        let rows: Vec<String> =
            self.collect("SELECT approval FROM pending_approvals", [], |row| {
                row.get(0)
            })?;
        rows.iter()
            .map(|row| Ok(serde_json::from_str(row)?))
            .collect()
    }

    pub fn insert_pending_question(&self, question: &Question) -> Result<()> {
        self.conn.execute(
            "INSERT INTO pending_questions (id, question) VALUES (?1, ?2)",
            params![question.id.0, serde_json::to_string(question)?],
        )?;
        Ok(())
    }

    pub fn delete_pending_question(&self, id: &QuestionId) -> Result<()> {
        self.conn
            .execute("DELETE FROM pending_questions WHERE id = ?1", [&id.0])?;
        Ok(())
    }

    pub fn pending_questions(&self) -> Result<Vec<Question>> {
        let rows: Vec<String> =
            self.collect("SELECT question FROM pending_questions", [], |row| {
                row.get(0)
            })?;
        rows.iter()
            .map(|row| Ok(serde_json::from_str(row)?))
            .collect()
    }

    /// The person's choices for a session's agent options, by option ID.
    pub fn session_options(&self, id: &SessionId) -> Result<BTreeMap<String, String>> {
        let text: Option<String> = self
            .conn
            .query_row(
                "SELECT options FROM sessions WHERE id = ?1",
                [&id.0],
                |row| row.get(0),
            )
            .optional()?
            .flatten();
        // A choice a newer version wrote that doesn't parse is lost, like a draft.
        Ok(text
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default())
    }

    pub fn set_session_options(
        &self,
        id: &SessionId,
        options: &BTreeMap<String, String>,
    ) -> Result<()> {
        let text = (!options.is_empty())
            .then(|| serde_json::to_string(options))
            .transpose()?;
        self.conn.execute(
            "UPDATE sessions SET options = ?2 WHERE id = ?1",
            params![id.0, text],
        )?;
        Ok(())
    }
}

fn workspace_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Workspace> {
    let mcp: Option<String> = row.get(3)?;
    Ok(Workspace {
        id: WorkspaceId(row.get(0)?),
        name: row.get(1)?,
        path: row.get(2)?,
        topics: vec![],
        // Like drafts, a value a newer version wrote that doesn't parse is lost.
        mcp: mcp
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default(),
    })
}

fn topic_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Topic> {
    Ok(Topic {
        id: TopicId(row.get(0)?),
        name: row.get(1)?,
        worktree_id: WorktreeId(row.get(2)?),
        worktrees: vec![],
        sessions: vec![],
        terminals: vec![],
        diffs: vec![],
    })
}

fn to_column<T: serde::Serialize>(value: &T) -> String {
    match serde_json::to_value(value) {
        Ok(serde_json::Value::String(text)) => text,
        other => unreachable!("expected a unit enum, got {other:?}"),
    }
}

fn from_column<T: serde::de::DeserializeOwned>(text: &str) -> T {
    serde_json::from_value(serde_json::Value::String(text.to_owned()))
        .expect("every enum stored here has an Unknown variant")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> Store {
        Store::init(Connection::open_in_memory().unwrap()).unwrap()
    }

    fn machine() -> Machine {
        Machine {
            id: "m".into(),
            name: "m".into(),
        }
    }

    #[test]
    fn machine_name_can_be_set_and_forgotten() {
        let store = store();
        assert_eq!(store.machine_name().unwrap(), None);
        store.set_machine_name(Some("Desk")).unwrap();
        store.set_machine_name(Some("Laptop")).unwrap();
        assert_eq!(store.machine_name().unwrap().as_deref(), Some("Laptop"));
        store.set_machine_name(None).unwrap();
        assert_eq!(store.machine_name().unwrap(), None);
    }

    #[test]
    fn the_net_survives_a_restart_until_it_is_forgotten() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tectr.db");
        let entries = vec!["a".to_owned(), "b".to_owned()];
        {
            let mut store = Store::open(&path).unwrap();
            assert_eq!(store.net().unwrap(), None);
            store.save_net(Some(("id", &entries))).unwrap();
        }
        let mut store = Store::open(&path).unwrap();
        assert_eq!(store.net().unwrap(), Some(("id".to_owned(), entries)));
        store.save_net(None).unwrap();
        assert_eq!(store.net().unwrap(), None);
    }

    #[test]
    fn machine_id_is_stable() {
        let store = store();
        assert_eq!(store.machine_id().unwrap(), store.machine_id().unwrap());
    }

    #[test]
    fn state_round_trips_through_the_database() {
        let store = store();
        let session = Session {
            id: "s".into(),
            agent: "claude".into(),
            mode: PermissionMode::Auto,
            model: Some("haiku".into()),
            effort: None,
            status: SessionStatus::Done,
            title: None,
            unread: true,
            opened_at_ms: 1000,
        };
        let topic = Topic {
            id: "t".into(),
            name: "topic".into(),
            worktree_id: "wt".into(),
            worktrees: vec![Worktree {
                id: "wt".into(),
                path: "/wt".into(),
                branch: "tectr/topic".into(),
            }],
            sessions: vec![],
            terminals: vec![],
            diffs: vec![],
        };
        let workspace = Workspace {
            id: "w".into(),
            name: "repo".into(),
            path: "/repo".into(),
            topics: vec![],
            mcp: BTreeMap::new(),
        };
        store.insert_workspace(&workspace).unwrap();
        store.insert_topic(&workspace.id, &topic, false).unwrap();
        store.insert_session(&topic.id, &session).unwrap();

        let state = store.load_state(machine()).unwrap();
        assert_eq!(state.workspaces[0].topics[0].worktrees, topic.worktrees);
        assert_eq!(state.workspaces[0].topics[0].sessions, vec![session]);
    }

    #[test]
    fn a_closed_session_stays_gone_and_what_is_on_screen_is_kept() {
        let store = store();
        let workspace = Workspace {
            id: "w".into(),
            name: "repo".into(),
            path: "/repo".into(),
            topics: vec![],
            mcp: BTreeMap::new(),
        };
        let topic = Topic {
            id: "t".into(),
            name: "topic".into(),
            worktree_id: "wt".into(),
            worktrees: vec![Worktree {
                id: "wt".into(),
                path: "/wt".into(),
                branch: "b".into(),
            }],
            sessions: vec![],
            terminals: vec![],
            diffs: vec![],
        };
        store.insert_workspace(&workspace).unwrap();
        store.insert_topic(&workspace.id, &topic, false).unwrap();
        for id in ["s1", "s2"] {
            let session = Session {
                id: id.into(),
                agent: "a".into(),
                mode: PermissionMode::Auto,
                model: None,
                effort: None,
                status: SessionStatus::Done,
                title: None,
                unread: false,
                opened_at_ms: 0,
            };
            store.insert_session(&topic.id, &session).unwrap();
        }
        store.close_session(&"s1".into(), 1).unwrap();

        let mut drafts = BTreeMap::new();
        let mut images = BTreeMap::new();
        drafts.insert(SessionId::from("s2"), "half a".to_owned());
        store.set_drafts(&drafts, &images).unwrap();
        drafts.insert(SessionId::from("s2"), "half a tho [Image #1]".to_owned());
        images.insert(
            SessionId::from("s2"),
            vec![PromptImage {
                id: "ab12".into(),
                number: 1,
                mime: "image/png".to_owned(),
                width: 4,
                height: 3,
            }],
        );
        store.set_drafts(&drafts, &images).unwrap();

        let command = |name: &str| AgentCommand {
            name: name.to_owned(),
            description: String::new(),
            hint: None,
        };
        // Stored before tectr took `model` over, and before s1 closed.
        for id in ["s1", "s2"] {
            store
                .set_session_commands(&id.into(), &[command("usage"), command("model")])
                .unwrap();
        }

        let state = store.load_state(machine()).unwrap();
        let sessions = &state.workspaces[0].topics[0].sessions;
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].id, SessionId::from("s2"));
        assert_eq!(state.drafts, drafts);
        assert_eq!(state.draft_images, images);
        assert_eq!(
            state.commands,
            BTreeMap::from([(SessionId::from("s2"), vec![command("usage")])])
        );
    }

    fn stored_topic(store: &Store, id: &str, auto_named: bool) -> Topic {
        let worktree = Worktree {
            id: format!("{id}-wt").as_str().into(),
            path: format!("/wt/{id}"),
            branch: format!("tectr/{id}"),
        };
        let topic = Topic {
            id: id.into(),
            name: "Topic #1".into(),
            worktree_id: worktree.id.clone(),
            worktrees: vec![worktree],
            sessions: vec![],
            terminals: vec![],
            diffs: vec![],
        };
        store.insert_topic(&"w".into(), &topic, auto_named).unwrap();
        topic
    }

    fn with_workspace() -> Store {
        let store = store();
        store
            .insert_workspace(&Workspace {
                id: "w".into(),
                name: "repo".into(),
                path: "/repo".into(),
                topics: vec![],
                mcp: BTreeMap::new(),
            })
            .unwrap();
        store
    }

    #[test]
    fn a_chosen_name_is_not_replaced_and_survives_a_restart() {
        let store = with_workspace();
        stored_topic(&store, "auto", true);
        stored_topic(&store, "chosen", false);

        assert!(store.auto_name_topic(&"auto".into(), "From a tab").unwrap());
        assert!(
            !store
                .auto_name_topic(&"chosen".into(), "From a tab")
                .unwrap()
        );

        store.rename_topic(&"auto".into(), "Mine").unwrap();
        assert!(!store.auto_name_topic(&"auto".into(), "Later").unwrap());

        let state = store.load_state(machine()).unwrap();
        let names: Vec<_> = state.topics().map(|t| t.name.as_str()).collect();
        assert_eq!(names, ["Mine", "Topic #1"]);
    }

    #[test]
    fn an_archived_topic_stays_gone_until_restored_with_only_its_folder() {
        let store = with_workspace();
        stored_topic(&store, "kept", false);
        let mut topic = stored_topic(&store, "gone", false);
        let left = Worktree {
            id: "left".into(),
            path: "/wt/left".into(),
            branch: "tectr/left".into(),
        };
        store.insert_worktree(&topic.id, &left).unwrap();
        store.set_topic_worktree(&topic.id, &left.id).unwrap();
        let session = Session {
            id: "s".into(),
            agent: "a".into(),
            mode: PermissionMode::Auto,
            model: None,
            effort: None,
            status: SessionStatus::Done,
            title: None,
            unread: false,
            opened_at_ms: 0,
        };
        store.insert_session(&topic.id, &session).unwrap();

        store.archive_topic(&topic.id, 7).unwrap();
        let state = store.load_state(machine()).unwrap();
        let ids: Vec<_> = state.topics().map(|t| t.id.0.as_str()).collect();
        assert_eq!(ids, ["kept"]);
        let archived = store.archived_topics().unwrap();
        assert_eq!(archived.len(), 1);
        assert_eq!(archived[0].id, topic.id);
        assert_eq!(archived[0].archived_at_ms, 7);

        store.restore_topic(&topic.id).unwrap();
        let state = store.load_state(machine()).unwrap();
        topic.worktree_id = left.id.clone();
        topic.worktrees = vec![left];
        topic.sessions = vec![session];
        assert_eq!(state.topic(&topic.id), Some(&topic));
        assert!(store.archived_topics().unwrap().is_empty());
    }

    #[test]
    fn upgrading_names_only_the_topics_nobody_named() {
        let conn = Connection::open_in_memory().unwrap();
        let before_naming = MIGRATIONS
            .iter()
            .position(|migration| migration.contains("auto_named"))
            .unwrap();
        for migration in &MIGRATIONS[..before_naming] {
            conn.execute_batch(migration).unwrap();
        }
        conn.pragma_update(None, "user_version", before_naming)
            .unwrap();
        conn.execute_batch(
            "INSERT INTO workspaces (id, name, path) VALUES ('w', 'repo', '/repo');
             INSERT INTO topics (id, workspace_id, name) VALUES
                 ('numbered', 'w', 'Topic #1'),
                 ('untitled', 'w', 'Topic #2'),
                 ('chosen', 'w', 'Fix login');
             INSERT INTO worktrees (id, topic_id, path, branch) VALUES
                 ('a', 'numbered', '/a', 'a'), ('b', 'untitled', '/b', 'b'), ('c', 'chosen', '/c', 'c');
             INSERT INTO sessions (id, topic_id, worktree_id, agent, mode, status, title, closed_at_ms) VALUES
                 ('closed', 'numbered', 'a', 'x', 'auto', 'done', 'A closed tab', 1),
                 ('first', 'numbered', 'a', 'x', 'auto', 'done', 'The first tab', NULL),
                 ('second', 'numbered', 'a', 'x', 'auto', 'done', 'The second tab', NULL),
                 ('none', 'untitled', 'b', 'x', 'auto', 'done', NULL, NULL),
                 ('other', 'chosen', 'c', 'x', 'auto', 'done', 'Not this', NULL);",
        )
        .unwrap();
        let store = Store::init(conn).unwrap();

        let state = store.load_state(machine()).unwrap();
        let names: Vec<_> = state.topics().map(|t| t.name.as_str()).collect();
        assert_eq!(names, ["The first tab", "Topic #2", "Fix login"]);
        // Each topic works in the folder its tabs were in.
        let folders: Vec<_> = state.topics().map(|t| t.worktree_id.0.as_str()).collect();
        assert_eq!(folders, ["a", "b", "c"]);
        assert!(store.auto_name_topic(&"untitled".into(), "Later").unwrap());
        assert!(!store.auto_name_topic(&"chosen".into(), "Later").unwrap());
    }

    fn login(token: &str) -> Login {
        Login {
            token_endpoint: "https://l/token".into(),
            client_id: "c".into(),
            client_secret: None,
            resource: "https://l".into(),
            redirect_uri: "http://localhost:1/oauth/callback".into(),
            access_token: Some(token.into()),
            refresh_token: Some("r".into()),
            expires_at_ms: Some(5),
        }
    }

    #[test]
    fn mcp_servers_workspaces_and_logins_survive_and_go_together() {
        let store = with_workspace();
        let server = McpServer {
            id: "x".into(),
            name: "linear".into(),
            transport: protocol::McpTransport::Http {
                url: "https://l".into(),
                headers: BTreeMap::new(),
                oauth_client_id: None,
            },
            profiles: vec![protocol::McpProfile {
                id: "work".into(),
                name: "work".into(),
                values: BTreeMap::new(),
                auth: protocol::McpAuth::LoggedIn,
            }],
            needs_login: true,
        };
        store.upsert_mcp_server(&server).unwrap();
        let mcp = BTreeMap::from([(
            McpServerId::from("x"),
            WorkspaceMcp {
                enabled: true,
                profile_id: Some("work".into()),
            },
        )]);
        store.set_workspace_mcp(&"w".into(), &mcp).unwrap();
        store
            .set_mcp_login(&server.id, &"work".into(), &login("a"))
            .unwrap();
        store
            .set_mcp_login(&server.id, &"home".into(), &login("b"))
            .unwrap();

        let state = store.load_state(machine()).unwrap();
        assert_eq!(state.mcp_servers, std::slice::from_ref(&server));
        assert_eq!(state.workspaces[0].mcp, mcp);
        assert_eq!(store.mcp_login(&"work".into()).unwrap(), Some(login("a")));
        assert_eq!(store.any_mcp_login(&server.id).unwrap(), Some(login("a")));

        store.remove_mcp_login(&"work".into()).unwrap();
        assert_eq!(store.mcp_login(&"work".into()).unwrap(), None);
        assert_eq!(store.mcp_login(&"home".into()).unwrap(), Some(login("b")));

        store.remove_mcp_server(&server.id).unwrap();
        let state = store.load_state(machine()).unwrap();
        assert!(state.mcp_servers.is_empty());
        assert!(state.workspaces[0].mcp.is_empty());
        assert_eq!(store.mcp_login(&"home".into()).unwrap(), None);
    }

    #[test]
    fn upgrading_keeps_the_library_and_drops_logins_and_topic_servers() {
        let conn = Connection::open_in_memory().unwrap();
        let before = MIGRATIONS
            .iter()
            .position(|migration| migration.contains("DROP TABLE mcp_logins"))
            .unwrap();
        for migration in &MIGRATIONS[..before] {
            conn.execute_batch(migration).unwrap();
        }
        conn.pragma_update(None, "user_version", before).unwrap();
        conn.execute_batch(
            r#"INSERT INTO workspaces (id, name, path) VALUES ('w', 'repo', '/repo');
             INSERT INTO mcp_servers (id, server) VALUES
                 ('x', '{"id":"x","name":"notion","transport":{"type":"http","url":"https://n"},"enabled":true,"auth":"logged_in"}'),
                 ('y', '{"id":"y","name":"files","transport":{"type":"stdio","command":"f"},"enabled":false}'),
                 ('z', '{"id":"z","name":"mine","topic_id":"t","transport":{"type":"stdio","command":"m"},"enabled":true}');
             INSERT INTO mcp_logins (server_id, login) VALUES ('x', '{}');"#,
        )
        .unwrap();
        let store = Store::init(conn).unwrap();

        let state = store.load_state(machine()).unwrap();
        let names: Vec<_> = state.mcp_servers.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["notion", "files"]);
        assert!(state.mcp_servers[0].needs_login);
        assert!(!state.mcp_servers[1].needs_login);
        assert!(state.mcp_servers.iter().all(|s| s.profiles.is_empty()));
        assert!(state.workspaces[0].mcp.is_empty());
        assert_eq!(store.any_mcp_login(&"x".into()).unwrap(), None);
    }

    #[test]
    fn events_after_returns_later_events_in_order() {
        let store = store();
        let workspace = Workspace {
            id: "w".into(),
            name: "repo".into(),
            path: "/repo".into(),
            topics: vec![],
            mcp: BTreeMap::new(),
        };
        store.insert_workspace(&workspace).unwrap();
        let topic = Topic {
            id: "t".into(),
            name: "topic".into(),
            worktree_id: "wt".into(),
            worktrees: vec![Worktree {
                id: "wt".into(),
                path: "/wt".into(),
                branch: "b".into(),
            }],
            sessions: vec![],
            terminals: vec![],
            diffs: vec![],
        };
        store.insert_topic(&workspace.id, &topic, false).unwrap();
        let session_id = SessionId::from("s");
        store
            .insert_session(
                &topic.id,
                &Session {
                    id: session_id.clone(),
                    agent: "a".into(),
                    mode: PermissionMode::Auto,
                    model: None,
                    effort: None,
                    status: SessionStatus::Ready,
                    title: None,
                    unread: false,
                    opened_at_ms: 0,
                },
            )
            .unwrap();
        let machine_id = MachineId::from("m");
        for seq in 1..=5 {
            store
                .insert_event(&SessionEvent {
                    session: SessionRef {
                        machine_id: machine_id.clone(),
                        session_id: session_id.clone(),
                    },
                    seq,
                    at_ms: 0,
                    kind: SessionEventKind::AgentMessage {
                        text: seq.to_string(),
                    },
                    subagent: None,
                })
                .unwrap();
        }

        let events = store.events_after(&machine_id, &session_id, 2, 2).unwrap();
        let seqs: Vec<u64> = events.iter().map(|e| e.seq).collect();
        assert_eq!(seqs, [3, 4]);
        assert_eq!(store.last_seqs().unwrap(), [(session_id.clone(), 5)]);

        // Only what prompts sent counts as an image in use, not text that looks like one.
        let image = |id: &str| PromptImage {
            id: id.into(),
            number: 1,
            mime: "image/png".to_owned(),
            width: 1,
            height: 1,
        };
        let kinds = [
            SessionEventKind::UserPrompt {
                text: "see [Image #1]".to_owned(),
                images: vec![image("a"), image("b")],
            },
            SessionEventKind::UserPrompt {
                text: "no images".to_owned(),
                images: vec![],
            },
            SessionEventKind::AgentMessage {
                text: r#"{"event":"user_prompt","images":[{"id":"c"}]}"#.to_owned(),
            },
        ];
        for (seq, kind) in (6..).zip(kinds) {
            store
                .insert_event(&SessionEvent {
                    session: SessionRef {
                        machine_id: machine_id.clone(),
                        session_id: session_id.clone(),
                    },
                    seq,
                    at_ms: 0,
                    kind,
                    subagent: None,
                })
                .unwrap();
        }
        assert_eq!(
            store.prompt_image_ids().unwrap(),
            HashSet::from([ImageId::from("a"), ImageId::from("b")])
        );
    }
}
