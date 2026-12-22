//! The only place that knows about ACP. Each session gets one task and one
//! agent process, so a crash takes down a single session. This module turns
//! ACP messages into tectr events and tectr commands into ACP messages.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::v1::ConnectionTo;
use agent_client_protocol::v1::schema::{
    CancelNotification, ClientCapabilities, ClientSessionCapabilities, CompactionCapabilities,
    ContentBlock, ElicitationCapabilities, ElicitationFormCapabilities, ElicitationUrlCapabilities,
    EmbeddedResource, EmbeddedResourceResource, EnvVariable, ForkSessionRequest, ImageContent,
    InitializeRequest, InitializeResponse, McpServer, McpServerHttp, McpServerStdio, Meta,
    NewSessionRequest, NoticeCapabilities, PermissionOption, PermissionOptionKind,
    PlanCapabilities, PromptRequest, RequestPermissionOutcome, RequestPermissionRequest,
    RequestPermissionResponse, ResumeSessionRequest, SelectedPermissionOutcome, SessionConfigKind,
    SessionConfigOption, SessionConfigOptionCategory, SessionConfigOptionValue,
    SessionConfigSelect, SessionConfigSelectOption, SessionConfigSelectOptions, SessionId,
    SessionModeState, SetSessionConfigOptionRequest, SetSessionModeRequest, StopReason,
    SubagentCapabilities, SystemPrompt, TextContent, TextResourceContents,
};
use agent_client_protocol::{
    AcpAgent, AcpAgentConfig, Agent, Client, JsonRpcNotification, JsonRpcRequest, JsonRpcResponse,
};
use anyhow::{Result, anyhow, bail};
use protocol as tp;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::agent_context::AgentContext;
use crate::agents::AgentLauncher;
use crate::core::{Core, Prompt, QuestionResponder, SessionCommand, SessionSettings};
use crate::mcp::{self, AgentConnector, AgentMcp, Isolation};
use crate::updates::{Shared, Updates, patch_from_update};

/// An agent mid-turn can be slow to answer, but nothing else reaches it until it does, and
/// that includes cancelling. So one that takes this long is treated as having failed.
const SETTINGS_TIMEOUT: Duration = Duration::from_secs(15);

/// A `session/update` taken as it comes, so that one of a kind this daemon doesn't know is
/// skipped instead of failing to parse, which would end the connection.
#[derive(Debug, Clone, Serialize, Deserialize, JsonRpcNotification)]
#[notification(method = "session/update")]
#[serde(rename_all = "camelCase")]
struct RawUpdate {
    session_id: String,
    update: Value,
}

/// One of Claude Code's own messages, which Claude's adapter passes on when the session's
/// `_meta` asks for them.
#[derive(Debug, Clone, Serialize, Deserialize, JsonRpcNotification)]
#[notification(method = "_claude/sdkMessage")]
#[serde(rename_all = "camelCase")]
struct ClaudeMessage {
    session_id: String,
    message: Value,
}

/// An agent asking for a form, taken as it comes, because the schemas agents send vary more
/// than ACP's types allow and a request that fails to parse can't be answered at all.
#[derive(Debug, Clone, Serialize, Deserialize, JsonRpcRequest)]
#[request(method = "elicitation/create", response = Value)]
#[serde(transparent)]
struct RawElicitation(Value);

/// Puts a message into the turn that's running, as typing while Claude Code works does.
/// Claude's adapter offers it and says so in its `initialize` answer.
#[derive(Debug, Clone, Serialize, Deserialize, JsonRpcRequest)]
#[request(method = "_session/steering", response = SteerResponse)]
#[serde(rename_all = "camelCase")]
struct SteerRequest {
    session_id: String,
    prompt: Vec<ContentBlock>,
    #[serde(rename = "_meta")]
    meta: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonRpcResponse)]
struct SteerResponse {
    outcome: String,
}

/// What tectr can show, so agents send it. A form question needs a client that can lay one
/// out, and Claude's adapter only offers its questions tool to one that can.
fn client_capabilities() -> ClientCapabilities {
    ClientCapabilities::new()
        .session(
            ClientSessionCapabilities::new()
                .notices(NoticeCapabilities::new())
                .compaction(CompactionCapabilities::new()),
        )
        .elicitation(
            ElicitationCapabilities::new()
                .form(ElicitationFormCapabilities::new())
                .url(ElicitationUrlCapabilities::new()),
        )
        .subagents(SubagentCapabilities::new())
        .plan(PlanCapabilities::new())
}

/// Whether the agent takes messages into a running turn.
fn steers(init: &InitializeResponse) -> bool {
    init.meta
        .as_ref()
        .and_then(|meta| meta.get("steering")?.get("supported")?.as_bool())
        .unwrap_or(false)
}

pub struct AgentSpawn {
    pub session_id: tp::SessionId,
    /// Where the agent is and how it reaches tectr.
    pub context: AgentContext,
    /// Tells this process apart from a later one for the same session.
    pub run: String,
    pub cwd: PathBuf,
    pub launcher: AgentLauncher,
    pub settings: SessionSettings,
    /// The agent's own session ID, if this session has run before.
    pub resume: Option<String>,
    /// Where the agent's session is copied from, if it has none yet and is a branch.
    pub fork: Option<ForkPoint>,
    /// The MCP servers it gets, and the only ones apart from `connectors`.
    pub mcp: Vec<AgentMcp>,
    /// Its agent's own connectors that its topic turns on.
    pub connectors: Vec<AgentConnector>,
}

/// Where a branch starts: an answer in another of the agent's own sessions.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ForkPoint {
    pub agent_session_id: String,
    /// What [`tp::SessionEventKind::TurnEnded`] holds as the answer's last message.
    pub message_id: String,
}

/// Starts the agent with its own MCP servers switched off.
async fn launch(core: &Core, launcher: &AgentLauncher, isolation: &Isolation) -> Result<AcpAgent> {
    let (program, mut args) = core.resolve_launcher(launcher).await?;
    args.extend(isolation.args.iter().cloned());
    let program = program_path(program, &isolation.env)?;
    let config = AcpAgentConfig::new(program)
        .args(args)
        .envs(isolation.env.iter().cloned());
    Ok(AcpAgent::new(config))
}

/// The program as a path, found on the `PATH` the agent gets. Given a bare name and a `PATH`
/// of its own, std forks rather than using posix_spawn, so it can search that `PATH` itself.
/// Once Apple's Network framework has run in the daemon, a forked child crashes before exec
/// (see `terminal::launch_shell`), and the agent dies with SIGSEGV.
fn program_path(program: PathBuf, env: &[(String, String)]) -> Result<PathBuf> {
    if program.components().count() != 1 || program.is_absolute() {
        return Ok(program);
    }
    let path = match env.iter().rev().find(|(key, _)| key == "PATH") {
        Some((_, path)) => std::ffi::OsString::from(path),
        None => std::env::var_os("PATH").unwrap_or_default(),
    };
    std::env::split_paths(&path)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(&program))
        .find(|candidate| is_executable(candidate))
        .ok_or_else(|| anyhow!("couldn't find {} on PATH", program.display()))
}

fn is_executable(path: &std::path::Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

/// The servers as ACP passes them. An agent that can't use HTTP servers goes without them,
/// and the session says so rather than failing.
fn acp_servers(
    core: &Core,
    id: &tp::SessionId,
    servers: &[AgentMcp],
    init: &InitializeResponse,
) -> Vec<McpServer> {
    let http = init.agent_capabilities.mcp_capabilities.http;
    let mut left_out = vec![];
    let mut passed = vec![];
    for server in servers {
        match server {
            AgentMcp::Stdio {
                name,
                command,
                args,
                env,
            } => passed.push(McpServer::Stdio(
                McpServerStdio::new(name.clone(), command.clone())
                    .args(args.clone())
                    .env(
                        env.iter()
                            .map(|(key, value)| EnvVariable::new(key.clone(), value.clone()))
                            .collect(),
                    ),
            )),
            AgentMcp::Http { name, url } if http => {
                passed.push(McpServer::Http(McpServerHttp::new(
                    name.clone(),
                    url.clone(),
                )));
            }
            AgentMcp::Http { name, .. } => left_out.push(name.clone()),
        }
    }
    if !left_out.is_empty() {
        core.agent_event(
            id,
            tp::SessionEventKind::Error {
                message: format!(
                    "This agent can't use HTTP MCP servers, so it doesn't get {}",
                    left_out.join(", ")
                ),
            },
        );
    }
    passed
}

pub async fn run(
    core: Arc<Core>,
    spawn: AgentSpawn,
    commands: mpsc::UnboundedReceiver<SessionCommand>,
) {
    let session_id = spawn.session_id.clone();
    let run = spawn.run.clone();
    let result = drive(&core, spawn, commands).await;
    core.agent_exited(&session_id, &run, result);
}

async fn drive(
    core: &Arc<Core>,
    spawn: AgentSpawn,
    mut commands: mpsc::UnboundedReceiver<SessionCommand>,
) -> Result<()> {
    let mut isolation = mcp::isolation(
        &spawn.launcher,
        &spawn.cwd,
        &spawn.mcp,
        &spawn.connectors,
        core.config_home(),
        core.data_dir(),
    );
    isolation.env.extend(spawn.context.env.iter().cloned());
    // Codex has no system prompt over ACP, but takes developer instructions from its config,
    // in place of any set there.
    if let (AgentLauncher::CodexAdapter, Some(text)) =
        (&spawn.launcher, &spawn.context.instructions)
    {
        isolation.args.extend([
            "-c".to_owned(),
            format!("developer_instructions={}", toml_string(text)),
        ]);
    }
    if spawn.launcher.is_claude() {
        isolation.meta = Some(for_claude(isolation.meta.take()));
    }
    let agent = launch(core, &spawn.launcher, &isolation).await?;

    let id = spawn.session_id.clone();
    let updates = Arc::new(Updates::new(
        core.clone(),
        id.clone(),
        spawn.launcher.clone(),
    ));
    let shared = updates.shared.clone();
    let on_update = updates.clone();
    let on_message = updates.clone();
    let on_permission = (core.clone(), updates.clone());
    let on_question = (core.clone(), updates.clone());

    // These callbacks run in the connection's dispatch loop, which keeps events
    // in order. They must not wait for anything, so a request stores its
    // responder and returns straight away.
    Client
        .v1()
        .on_receive_notification(
            async move |notification: RawUpdate, _connection| {
                on_update.session_update(&notification.session_id, notification.update);
                Ok(())
            },
            agent_client_protocol::on_receive_notification!(),
        )
        .on_receive_notification(
            async move |notification: ClaudeMessage, _connection| {
                on_message.claude_message(&notification.message);
                Ok(())
            },
            agent_client_protocol::on_receive_notification!(),
        )
        .on_receive_request(
            async move |request: RequestPermissionRequest, responder, _connection| {
                let (core, updates) = &on_permission;
                if updates.auto_approving()
                    && let Some(option_id) = allow_option_id(&request.options)
                {
                    let outcome = RequestPermissionOutcome::Selected(
                        SelectedPermissionOutcome::new(option_id),
                    );
                    let _ = responder.respond(RequestPermissionResponse::new(outcome));
                    return Ok(());
                }
                core.permission_requested(
                    &updates_id(updates),
                    updates.subagent_of(&request.session_id.to_string()),
                    patch_from_update(request.tool_call.fields),
                    request.options.iter().map(option_from_acp).collect(),
                    Box::new(move |answer| {
                        let outcome = match answer {
                            Some(option_id) => RequestPermissionOutcome::Selected(
                                SelectedPermissionOutcome::new(option_id),
                            ),
                            None => RequestPermissionOutcome::Cancelled,
                        };
                        // This only fails if the agent has already gone away.
                        let _ = responder.respond(RequestPermissionResponse::new(outcome));
                    }),
                );
                Ok(())
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |request: RawElicitation, responder, _connection| {
                let (core, updates) = &on_question;
                let request = request.0;
                let subagent = request
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .and_then(|session| updates.subagent_of(session));
                let message = request
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                let (fields, url) = match request.get("mode").and_then(Value::as_str) {
                    Some("url") => (
                        vec![],
                        request.get("url").and_then(Value::as_str).map(str::to_owned),
                    ),
                    _ => (
                        crate::questions::fields(
                            request.get("requestedSchema").unwrap_or(&Value::Null),
                        ),
                        None,
                    ),
                };
                let answer: QuestionResponder = Box::new(move |answer| {
                    let response = match answer {
                        Some((tp::QuestionAnswer::Accept { .. }, content)) => {
                            json!({ "action": "accept", "content": content })
                        }
                        Some((tp::QuestionAnswer::Decline, _)) => json!({ "action": "decline" }),
                        _ => json!({ "action": "cancel" }),
                    };
                    // This only fails if the agent has already gone away.
                    let _ = responder.respond(response);
                });
                core.question_asked(&updates_id(updates), subagent, message, fields, url, answer);
                Ok(())
            },
            agent_client_protocol::on_receive_request!(),
        )
        .connect_with(agent, async |connection: ConnectionTo<Agent>| {
            let init = connection
                .send_request(
                    InitializeRequest::new(ProtocolVersion::V1)
                        .client_capabilities(client_capabilities()),
                )
                .block_task()
                .await?;
            let servers = acp_servers(core, &id, &spawn.mcp, &init);
            let opening = session_opening(&spawn, &init, servers, isolation.meta.clone());
            let mut agent_session =
                open_session(core, &spawn, &connection, &init, opening, &updates)
                .await
                .map_err(|error| acp_error(&format!("{error:#}")))?;

            core.agent_ready(&id, ready_event(&init, &agent_session), steers(&init));
            updates.options_changed();

            loop {
                tokio::select! {
                    command = commands.recv() => match command {
                        Some(SessionCommand::Prompt(prompt)) => {
                            if !prompt.images.is_empty()
                                && !init.agent_capabilities.prompt_capabilities.image
                            {
                                core.turn_ended(
                                    &id,
                                    Err("This agent doesn't take images. Send it again without them".to_owned()),
                                    None,
                                );
                                continue;
                            }
                            let core = core.clone();
                            let id = id.clone();
                            let shared = shared.clone();
                            shared.lock().unwrap().last_message = None;
                            let blocks = prompt_blocks(prompt, &spawn.cwd, &init).await;
                            connection
                                .send_request(PromptRequest::new(agent_session.id.clone(), blocks))
                                .on_receiving_result(async move |result| {
                                    // Every update of the turn comes before its result.
                                    let message = shared.lock().unwrap().last_message.take();
                                    core.turn_ended(
                                        &id,
                                        result
                                            .map(|response| stop_reason_from_acp(response.stop_reason))
                                            .map_err(|error| error.to_string()),
                                        message,
                                    );
                                    // The turn may have switched branches. Git is asked
                                    // elsewhere, because this runs in the dispatch loop.
                                    tokio::spawn(core.refresh_branches(Some(id)));
                                    Ok(())
                                })?;
                        }
                        Some(SessionCommand::Steer(prompt)) => {
                            let core = core.clone();
                            let id = id.clone();
                            let retry = prompt.clone();
                            let blocks = prompt_blocks(prompt, &spawn.cwd, &init).await;
                            connection
                                .send_request(SteerRequest {
                                    session_id: agent_session.id.to_string(),
                                    prompt: blocks,
                                    meta: json!({ "steering": { "idleBehavior": "promptRequired" } }),
                                })
                                .on_receiving_result(async move |result| {
                                    // The turn ended on its way, so it starts a turn of its own.
                                    let missed = match result {
                                        Ok(response) => response.outcome == "promptRequired",
                                        Err(_) => true,
                                    };
                                    if missed {
                                        core.steer_missed(&id, retry);
                                    }
                                    Ok(())
                                })?;
                        }
                        Some(SessionCommand::Cancel) => {
                            connection.send_notification(CancelNotification::new(
                                agent_session.id.clone(),
                            ))?;
                        }
                        Some(SessionCommand::CancelSubagent(subagent)) => {
                            connection.send_notification(CancelNotification::new(subagent))?;
                        }
                        Some(SessionCommand::SetOption { option_id, value, reply }) => {
                            let result = tokio::time::timeout(
                                SETTINGS_TIMEOUT,
                                set_option(&connection, &agent_session.id, option_id, value),
                            )
                            .await;
                            let result = match result {
                                Ok(Ok(changed)) => {
                                    agent_session.note_options(changed);
                                    updates.options_changed();
                                    Ok(())
                                }
                                Ok(Err(error)) => Err(error.to_string()),
                                Err(_) => Err("the agent didn't answer in time".to_owned()),
                            };
                            let _ = reply.send(result);
                        }
                        Some(SessionCommand::Configure { settings, reply }) => {
                            let applied = tokio::time::timeout(
                                SETTINGS_TIMEOUT,
                                agent_session.apply(&connection, &spawn.launcher, &settings),
                            )
                            .await;
                            updates.options_changed();
                            let (result, unsure) = match applied {
                                Ok(Ok(())) => (Ok(()), false),
                                Ok(Err(error)) => (Err(format!("{error:#}")), agent_session.diverged),
                                Err(_) => (Err("the agent didn't answer in time".to_owned()), true),
                            };
                            // If only part of it took, the agent could be running with
                            // permissions nobody chose. Stopping it is safe, because the next
                            // prompt starts it again with the session's settings.
                            let stop = result.as_ref().err().filter(|_| unsure).map(|reason| {
                                acp_error(&format!(
                                    "the agent was stopped because changing its settings failed partway: {reason}"
                                ))
                            });
                            let _ = reply.send(result);
                            if let Some(error) = stop {
                                return Err(error);
                            }
                        }
                        Some(SessionCommand::Shutdown) | None => return Ok(()),
                    },
                    () = connection.incoming_closed() => {
                        return Err(acp_error("the agent process exited"));
                    }
                }
            }
        })
        .await
        .map_err(|error| anyhow!("{error}"))
}

fn updates_id(updates: &Updates) -> tp::SessionId {
    updates.session_id().clone()
}

/// Claude Code's own worktree tools. Moving there would leave the topic, its diffs and its
/// terminals in the old folder without tectr knowing, so agents move with `tectr move-topic`.
const CLAUDE_WORKTREE_TOOLS: [&str; 2] = ["EnterWorktree", "ExitWorktree"];

/// Asks Claude's adapter to pass on Claude Code's own messages about background tasks and
/// whether it's working, which ACP has no updates for, and takes away its worktree tools.
fn for_claude(meta: Option<Meta>) -> Meta {
    let mut meta = meta.unwrap_or_default();
    let filters: Vec<Value> = crate::tasks::CLAUDE_MESSAGES
        .iter()
        .map(|subtype| json!({ "type": "system", "subtype": subtype }))
        .collect();
    let claude = meta
        .entry("claudeCode".to_owned())
        .or_insert_with(|| json!({}));
    if let Some(claude) = claude.as_object_mut() {
        claude.insert("emitRawSDKMessages".to_owned(), Value::Array(filters));
        let options = claude
            .entry("options".to_owned())
            .or_insert_with(|| json!({}));
        if let Some(options) = options.as_object_mut() {
            let disallowed = options
                .entry("disallowedTools".to_owned())
                .or_insert_with(|| json!([]));
            if let Some(disallowed) = disallowed.as_array_mut() {
                disallowed.extend(CLAUDE_WORKTREE_TOOLS.map(Value::from));
            }
        }
    }
    meta
}

fn acp_error(message: &str) -> agent_client_protocol::Error {
    agent_client_protocol::Error::internal_error().data(message)
}

/// The entry agents use for "whatever you'd pick". tectr always asks for something
/// specific, so that what's shown is what runs.
const DEFAULT_ENTRY: &str = "default";

struct OpenedSession {
    id: SessionId,
    /// What the agent reported when it opened. Agents don't all use both of these.
    reported_modes: Option<SessionModeState>,
    /// The mode IDs the agent offers.
    modes: Vec<String>,
    /// The options and the mode as of the last thing the agent said or was told. Neither
    /// report above follows a mode set through the other, so they can't be asked.
    shared: Arc<Mutex<Shared>>,
    /// What was last applied in full, which is nothing until the session has opened.
    settings: Option<SessionSettings>,
    /// The last call to `apply` changed something in the agent before it failed.
    diverged: bool,
}

impl OpenedSession {
    fn options(&self) -> Vec<SessionConfigOption> {
        self.shared.lock().unwrap().options.clone()
    }

    fn current_mode(&self) -> Option<String> {
        self.shared.lock().unwrap().current_mode.clone()
    }

    /// Moves the agent to these settings, sending only what's needed. The model goes first,
    /// because changing it can change the others: Claude moves from auto to acceptEdits when
    /// switched to Haiku 4.5. A mode the agent can't honor is a failure, because running with
    /// different permissions than the user chose would be worse than not running.
    async fn apply(
        &mut self,
        connection: &ConnectionTo<Agent>,
        launcher: &AgentLauncher,
        wanted: &SessionSettings,
    ) -> Result<()> {
        self.diverged = false;
        let previous = self.settings.clone();
        let model_changed = previous.as_ref().is_none_or(|p| p.model != wanted.model);
        if model_changed && let Some(model) = &wanted.model {
            let option = select_in(&self.options(), &SessionConfigOptionCategory::Model)
                .map_or_else(|| "model".to_owned(), |(option, _)| option.id.to_string());
            let changed = set_option(connection, &self.id, option, model.clone())
                .await
                .map_err(|error| anyhow!("failed to set the model to {model}: {error}"))?;
            self.diverged = true;
            self.note_options(changed);
        }

        let mode = launcher
            .mode_id(wanted.mode)
            .ok_or_else(|| anyhow!("this agent has no permission mode matching that choice"))?;
        self.modes = mode_ids(self.reported_modes.as_ref(), &self.options());
        if self.modes.is_empty() {
            bail!("this agent doesn't report permission modes, so {mode} can't be applied");
        }
        if !self.modes.iter().any(|offered| offered == mode) {
            bail!("this agent doesn't offer the permission mode {mode}");
        }
        let auto_approve = launcher.auto_approves(wanted.mode);
        if !auto_approve {
            self.shared.lock().unwrap().auto_approve = false;
        }
        if self.current_mode().as_deref() != Some(mode) {
            let failed = |error| anyhow!("failed to set the permission mode to {mode}: {error}");
            let mode_option = select_in(&self.options(), &SessionConfigOptionCategory::Mode)
                .map(|(option, _)| option.id.to_string());
            match (&self.reported_modes, mode_option) {
                (None, Some(option)) => {
                    let changed = set_option(connection, &self.id, option, mode.to_owned())
                        .await
                        .map_err(failed)?;
                    self.note_options(changed);
                }
                _ => {
                    connection
                        .send_request(SetSessionModeRequest::new(self.id.clone(), mode))
                        .block_task()
                        .await
                        .map_err(failed)?;
                }
            }
            self.diverged = true;
            self.shared.lock().unwrap().current_mode = Some(mode.to_owned());
        }
        self.shared.lock().unwrap().auto_approve = auto_approve;

        let effort_changed =
            model_changed || previous.as_ref().is_none_or(|p| p.effort != wanted.effort);
        if effort_changed && let Some(effort) = &wanted.effort {
            let Some((option, _)) =
                select_in(&self.options(), &SessionConfigOptionCategory::ThoughtLevel)
                    .map(|(option, select)| (option.id.to_string(), select.clone()))
            else {
                bail!("this agent has no effort setting for that model");
            };
            let changed = set_option(connection, &self.id, option, effort.clone())
                .await
                .map_err(|error| anyhow!("failed to set the effort to {effort}: {error}"))?;
            self.note_options(changed);
        }

        // The person's choices for the agent's own options, where it still offers them.
        for (option_id, value) in &wanted.options {
            let current = self.options().into_iter().find_map(|option| {
                let SessionConfigKind::Select(select) = &option.kind else {
                    return None;
                };
                (option.id.to_string() == *option_id).then(|| select.current_value.to_string())
            });
            if current.is_some_and(|current| current != *value) {
                let changed = set_option(connection, &self.id, option_id.clone(), value.clone())
                    .await
                    .map_err(|error| anyhow!("failed to set {option_id} to {value}: {error}"))?;
                self.note_options(changed);
            }
        }

        self.settings = Some(wanted.clone());
        Ok(())
    }

    /// Takes in what the agent says its options are after a change, which can include a mode
    /// it moved to by itself.
    fn note_options(&mut self, changed: Vec<SessionConfigOption>) {
        if changed.is_empty() {
            return;
        }
        let mode = select_in(&changed, &SessionConfigOptionCategory::Mode)
            .map(|(_, select)| select.current_value.to_string());
        let mut shared = self.shared.lock().unwrap();
        shared.options = changed;
        if let Some(mode) = mode {
            shared.current_mode = Some(mode);
        }
    }
}

/// An agent's select option in a category, such as its models.
fn select_in<'a>(
    options: &'a [SessionConfigOption],
    category: &SessionConfigOptionCategory,
) -> Option<(&'a SessionConfigOption, &'a SessionConfigSelect)> {
    options
        .iter()
        .filter(|option| option.category.as_ref() == Some(category))
        .find_map(|option| match &option.kind {
            SessionConfigKind::Select(select) => Some((option, select)),
            _ => None,
        })
}

fn select_values(select: &SessionConfigSelect) -> Vec<&SessionConfigSelectOption> {
    match &select.options {
        SessionConfigSelectOptions::Ungrouped(options) => options.iter().collect(),
        SessionConfigSelectOptions::Grouped(groups) => {
            groups.iter().flat_map(|group| &group.options).collect()
        }
        _ => vec![],
    }
}

/// The agent's mode IDs. Some agents only report them as a config option.
fn mode_ids(modes: Option<&SessionModeState>, options: &[SessionConfigOption]) -> Vec<String> {
    match modes {
        Some(modes) => modes
            .available_modes
            .iter()
            .map(|mode| mode.id.to_string())
            .collect(),
        None => select_in(options, &SessionConfigOptionCategory::Mode)
            .map(|(_, select)| select_values(select))
            .unwrap_or_default()
            .iter()
            .map(|option| option.value.to_string())
            .collect(),
    }
}

async fn set_option(
    connection: &ConnectionTo<Agent>,
    session: &SessionId,
    option: String,
    value: String,
) -> Result<Vec<SessionConfigOption>, agent_client_protocol::Error> {
    let response = connection
        .send_request(SetSessionConfigOptionRequest::new(
            session.clone(),
            option,
            SessionConfigOptionValue::value_id(value),
        ))
        .block_task()
        .await?;
    Ok(response.config_options)
}

/// Creates or resumes the agent's session, then applies this session's settings.
/// What a session opens with, besides where and as what.
struct Opening {
    servers: Vec<McpServer>,
    meta: Option<Meta>,
    prompt: Option<SystemPrompt>,
}

async fn open_session(
    core: &Core,
    spawn: &AgentSpawn,
    connection: &ConnectionTo<Agent>,
    init: &InitializeResponse,
    Opening {
        servers,
        meta,
        prompt,
    }: Opening,
    updates: &Updates,
) -> Result<OpenedSession> {
    let (id, modes, options): (SessionId, _, _) = match (&spawn.resume, &spawn.fork) {
        (Some(agent_id), _) => {
            if init
                .agent_capabilities
                .session_capabilities
                .resume
                .is_none()
            {
                bail!("this agent can't resume a session after its process has stopped");
            }
            let response = connection
                .send_request(
                    ResumeSessionRequest::new(agent_id.clone(), spawn.cwd.clone())
                        .mcp_servers(servers)
                        .system_prompt(prompt)
                        .meta(meta),
                )
                .block_task()
                .await
                .map_err(|error| anyhow!("failed to resume the agent's session: {error}"))?;
            (
                agent_id.clone().into(),
                response.modes,
                response.config_options.unwrap_or_default(),
            )
        }
        (None, Some(fork)) => {
            if init.agent_capabilities.session_capabilities.fork.is_none() {
                bail!("this agent can't branch a session");
            }
            let response = connection
                .send_request(
                    ForkSessionRequest::new(fork.agent_session_id.clone(), spawn.cwd.clone())
                        .mcp_servers(servers)
                        .system_prompt(prompt)
                        .meta(fork_meta(meta, &fork.message_id)),
                )
                .block_task()
                .await
                .map_err(|error| anyhow!("failed to branch the agent's session: {error}"))?;
            core.agent_session_created(&spawn.session_id, &response.session_id.to_string());
            (
                response.session_id,
                response.modes,
                response.config_options.unwrap_or_default(),
            )
        }
        (None, None) => {
            let response = connection
                .send_request(
                    NewSessionRequest::new(spawn.cwd.clone())
                        .mcp_servers(servers)
                        .system_prompt(prompt)
                        .meta(meta),
                )
                .block_task()
                .await
                .map_err(|error| anyhow!("failed to start the agent's session: {error}"))?;
            core.agent_session_created(&spawn.session_id, &response.session_id.to_string());
            (
                response.session_id,
                response.modes,
                response.config_options.unwrap_or_default(),
            )
        }
    };

    // The config option is the newer of the two.
    let current_mode = select_in(&options, &SessionConfigOptionCategory::Mode)
        .map(|(_, select)| select.current_value.to_string())
        .or_else(|| modes.as_ref().map(|m| m.current_mode_id.to_string()));
    {
        let mut shared = updates.shared.lock().unwrap();
        shared.root = Some(id.to_string());
        shared.options = options;
        shared.current_mode = current_mode;
    }
    let mut session = OpenedSession {
        id,
        reported_modes: modes,
        modes: vec![],
        shared: updates.shared.clone(),
        settings: None,
        diverged: false,
    };
    session
        .apply(connection, &spawn.launcher, &spawn.settings)
        .await?;
    Ok(session)
}

/// Prepares the MCP servers, `_meta`, and system prompt addition for opening a session.
/// Agents receive tectr's instructions whichever way they advertise: standard ACP
/// `systemPrompt`, Antigravity's `_meta.antigravity.systemPrompt.append`, or (for Codex, set
/// before launch) its `-c developer_instructions=...` flag.
fn session_opening(
    spawn: &AgentSpawn,
    init: &InitializeResponse,
    servers: Vec<McpServer>,
    mut meta: Option<Meta>,
) -> Opening {
    let mut prompt = None;
    if let Some(text) = &spawn.context.instructions
        && !matches!(spawn.launcher, AgentLauncher::CodexAdapter)
    {
        if init
            .agent_capabilities
            .session_capabilities
            .system_prompt
            .is_some()
        {
            prompt = Some(SystemPrompt::new(vec![ContentBlock::Text(
                TextContent::new(text.clone()),
            )]));
        } else if supports_antigravity_system_prompt(init) {
            meta = Some(with_antigravity_system_prompt(meta, text));
        }
    }
    Opening {
        servers,
        meta,
        prompt,
    }
}

fn supports_antigravity_system_prompt(init: &InitializeResponse) -> bool {
    init.agent_capabilities
        .meta
        .as_ref()
        .and_then(|meta| {
            meta.get("antigravity")?
                .get("systemPrompt")?
                .get("append")?
                .as_bool()
        })
        .unwrap_or(false)
}

fn with_antigravity_system_prompt(meta: Option<Meta>, text: &str) -> Meta {
    let mut meta = meta.unwrap_or_default();
    let antigravity = meta
        .entry("antigravity".to_owned())
        .or_insert_with(|| json!({}));
    if let Some(antigravity) = antigravity.as_object_mut() {
        let system_prompt = antigravity
            .entry("systemPrompt".to_owned())
            .or_insert_with(|| json!({}));
        if let Some(system_prompt) = system_prompt.as_object_mut() {
            system_prompt.insert("append".to_owned(), Value::String(text.to_owned()));
        }
    }
    meta
}

/// A TOML string, as Codex's `-c` reads values. JSON's escapes are all valid in TOML.
fn toml_string(text: &str) -> String {
    serde_json::Value::String(text.to_owned()).to_string()
}

/// Asks for the copy to end at the answer. ACP's fork has no field for that yet, so it goes
/// where Claude's adapter reads it, a key it shares with JetBrains AIR. Another agent that
/// offers fork but ignores the key would copy its whole session, later answers included.
fn fork_meta(meta: Option<Meta>, message_id: &str) -> Meta {
    let mut meta = meta.unwrap_or_default();
    meta.insert(
        "jetbrains".to_owned(),
        serde_json::json!({ "air": { "fork": { "version": 1, "messageId": message_id } } }),
    );
    meta
}

/// The text as typed, then each image after the name the text calls it by, so the agent can
/// tell which one `[Image #2]` means, then each file the text mentions as `@path`, for an
/// agent that takes files in prompts.
async fn prompt_blocks(
    prompt: Prompt,
    cwd: &std::path::Path,
    init: &InitializeResponse,
) -> Vec<ContentBlock> {
    let files = if init.agent_capabilities.prompt_capabilities.embedded_context {
        crate::mentions::attachments(cwd, &prompt.text).await
    } else {
        vec![]
    };
    let mut blocks = vec![ContentBlock::Text(TextContent::new(prompt.text))];
    for (image, data) in prompt.images {
        blocks.push(ContentBlock::Text(TextContent::new(image.token())));
        blocks.push(ContentBlock::Image(ImageContent::new(data, image.mime)));
    }
    for (path, text) in files {
        let uri = format!("file://{}", path.display());
        blocks.push(ContentBlock::Resource(EmbeddedResource::new(
            EmbeddedResourceResource::TextResourceContents(TextResourceContents::new(text, uri)),
        )));
    }
    blocks
}

/// Starts an agent just long enough to ask what it offers. It sends no prompt,
/// and the session it opens is never used.
pub async fn probe(
    core: &Core,
    name: &str,
    launcher: &AgentLauncher,
    cwd: PathBuf,
) -> Result<tp::Provider> {
    // Its own servers would only slow it down, and it uses none.
    let isolation = mcp::isolation(
        launcher,
        &cwd,
        &[],
        &[],
        core.config_home(),
        core.data_dir(),
    );
    let agent = launch(core, launcher, &isolation).await?;
    let probe_session = Arc::new(Mutex::new(None::<String>));
    let opened = probe_session.clone();
    let result = Client
        .v1()
        .connect_with(agent, async |connection: ConnectionTo<Agent>| {
            let init = connection
                .send_request(
                    InitializeRequest::new(ProtocolVersion::V1)
                        .client_capabilities(client_capabilities()),
                )
                .block_task()
                .await?;
            let session = connection
                .send_request(NewSessionRequest::new(cwd.clone()).meta(isolation.meta.clone()))
                .block_task()
                .await?;
            *opened.lock().unwrap() = Some(session.session_id.to_string());
            let options = session.config_options.unwrap_or_default();

            let available = mode_ids(session.modes.as_ref(), &options);
            let modes: Vec<_> = tp::PermissionMode::ALL
                .into_iter()
                .filter(|mode| {
                    launcher
                        .mode_id(*mode)
                        .is_some_and(|id| available.iter().any(|mode| mode == id))
                })
                .collect();
            if modes.is_empty() {
                return Err(acp_error(
                    "this agent offers no permission mode tectr can use",
                ));
            }

            // Effort levels depend on the model, so each one has to be selected
            // to find out. A model that can't be selected isn't worth offering.
            let model_select = select_in(&options, &SessionConfigOptionCategory::Model);
            let mut models: Vec<tp::ProviderModel> = vec![];
            let mut recommended_name = None;
            if let Some((option, select)) = model_select {
                for model in select_values(select) {
                    let id = model.value.to_string();
                    // Claude's "Default (recommended)" entry names the real model.
                    if id == DEFAULT_ENTRY {
                        recommended_name.clone_from(&model.description);
                        continue;
                    }
                    let changed = set_option(
                        &connection,
                        &session.session_id,
                        option.id.to_string(),
                        id.clone(),
                    )
                    .await;
                    match changed {
                        Ok(changed) => models.push(tp::ProviderModel {
                            id,
                            name: model.name.clone(),
                            efforts: efforts_in(&changed),
                        }),
                        Err(error) => tracing::warn!(model = %id, "skipping a model: {error}"),
                    }
                }
            }

            let recommended_model = recommended_name
                .and_then(|name| models.iter().find(|model| model.name == name))
                .map(|model| model.id.clone());
            let starts_on = model_select
                .map(|(_, select)| select.current_value.to_string())
                .filter(|id| models.iter().any(|model| &model.id == id));
            let default_model = recommended_model
                .clone()
                .or(starts_on)
                .or_else(|| models.first().map(|model| model.id.clone()));
            let default_effort = select_in(&options, &SessionConfigOptionCategory::ThoughtLevel)
                .map(|(_, select)| select.current_value.to_string())
                .filter(|effort| {
                    models
                        .iter()
                        .find(|model| Some(&model.id) == default_model.as_ref())
                        .is_some_and(|model| model.efforts.iter().any(|e| &e.id == effort))
                });

            Ok(tp::Provider {
                agent: name.to_owned(),
                name: launcher.display_name(name),
                version: init.agent_info.as_ref().map(|info| info.version.clone()),
                modes,
                models,
                default_model,
                default_effort,
                recommended_model,
                can_fork: init.agent_capabilities.session_capabilities.fork.is_some(),
            })
        })
        .await
        .map_err(|error| anyhow!("{error}"));
    // Antigravity saves a conversation record on `session/new` under `~/.gemini/antigravity-cli`
    // (where Linux also stores its OAuth token, so probing can't use a separate `--gemini-dir`).
    // Delete just the empty probe session after the process exits.
    let session_id = probe_session.lock().unwrap().take();
    if matches!(launcher, AgentLauncher::Antigravity)
        && let Some(session_id) = session_id
    {
        clean_antigravity_probe(&session_id, &isolation.env).await;
    }
    result
}

async fn clean_antigravity_probe(session_id: &str, env: &[(String, String)]) {
    if session_id.is_empty()
        || !session_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-')
    {
        return;
    }
    let Ok(program) = program_path(PathBuf::from("agy"), env) else {
        return;
    };
    let mut command = tokio::process::Command::new(program);
    command
        .args(["conversations", "clean", "--yes", session_id])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    if let Err(error) = tokio::time::timeout(Duration::from_secs(10), command.status()).await {
        tracing::debug!(
            session_id,
            "cleaning Antigravity probe session timed out: {error}"
        );
    }
}

fn efforts_in(options: &[SessionConfigOption]) -> Vec<tp::ProviderEffort> {
    select_in(options, &SessionConfigOptionCategory::ThoughtLevel)
        .map(|(_, select)| select_values(select))
        .unwrap_or_default()
        .iter()
        .filter(|option| option.value.to_string() != DEFAULT_ENTRY)
        .map(|option| tp::ProviderEffort {
            id: option.value.to_string(),
            name: option.name.clone(),
        })
        .collect()
}

fn ready_event(init: &InitializeResponse, session: &OpenedSession) -> tp::SessionEventKind {
    let info = init.agent_info.as_ref();
    tp::SessionEventKind::AgentReady {
        name: info.map_or_else(|| "unknown".to_owned(), |info| info.name.clone()),
        version: info.map(|info| info.version.clone()),
        modes: session.modes.clone(),
        current_mode: session.current_mode(),
    }
}

/// The option to pick when tectr auto-approves a permission request in yolo mode.
fn allow_option_id(options: &[PermissionOption]) -> Option<String> {
    options
        .iter()
        .find(|option| option.kind == PermissionOptionKind::AllowOnce)
        .or_else(|| {
            options
                .iter()
                .find(|option| option.kind == PermissionOptionKind::AllowAlways)
        })
        .map(|option| option.option_id.to_string())
}

fn option_from_acp(option: &PermissionOption) -> tp::PermissionOption {
    tp::PermissionOption {
        id: option.option_id.to_string(),
        name: option.name.clone(),
        kind: match option.kind {
            PermissionOptionKind::AllowOnce => tp::PermissionOptionKind::AllowOnce,
            PermissionOptionKind::AllowAlways => tp::PermissionOptionKind::AllowAlways,
            PermissionOptionKind::RejectOnce => tp::PermissionOptionKind::RejectOnce,
            PermissionOptionKind::RejectAlways => tp::PermissionOptionKind::RejectAlways,
            _ => tp::PermissionOptionKind::Unknown,
        },
    }
}

fn stop_reason_from_acp(reason: StopReason) -> tp::StopReason {
    match reason {
        StopReason::EndTurn => tp::StopReason::EndTurn,
        StopReason::MaxTokens => tp::StopReason::MaxTokens,
        StopReason::MaxTurnRequests => tp::StopReason::MaxTurnRequests,
        StopReason::Refusal => tp::StopReason::Refusal,
        StopReason::Cancelled => tp::StopReason::Cancelled,
        _ => tp::StopReason::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;

    use super::*;

    #[test]
    fn claude_keeps_its_mcp_options_but_loses_its_worktree_tools() {
        let isolation = json!({ "claudeCode": { "options": { "strictMcpConfig": true } } });
        let Value::Object(isolation) = isolation else {
            unreachable!()
        };
        let meta = for_claude(Some(isolation));
        let options = &meta["claudeCode"]["options"];
        assert_eq!(options["strictMcpConfig"], json!(true));
        assert_eq!(
            options["disallowedTools"],
            json!(["EnterWorktree", "ExitWorktree"])
        );
        assert!(meta["claudeCode"]["emitRawSDKMessages"].is_array());
    }

    #[test]
    fn antigravity_system_prompt_merges_into_meta() {
        let existing = json!({ "other": 1 });
        let Value::Object(existing) = existing else {
            unreachable!()
        };
        let meta = with_antigravity_system_prompt(Some(existing), "hello tectr");
        assert_eq!(meta["other"], json!(1));
        assert_eq!(
            meta["antigravity"]["systemPrompt"]["append"],
            json!("hello tectr")
        );
    }

    #[test]
    fn allow_option_prefers_allow_once_then_allow_always() {
        let once = PermissionOption::new("allow", "Allow", PermissionOptionKind::AllowOnce);
        let always = PermissionOption::new("always", "Always", PermissionOptionKind::AllowAlways);
        let deny = PermissionOption::new("deny", "Deny", PermissionOptionKind::RejectOnce);
        assert_eq!(
            allow_option_id(&[deny.clone(), always.clone(), once]).as_deref(),
            Some("allow")
        );
        assert_eq!(
            allow_option_id(&[deny.clone(), always]).as_deref(),
            Some("always")
        );
        assert_eq!(allow_option_id(&[deny]), None);
    }

    fn write(path: &Path, mode: u32) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "").unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    fn env_path(dirs: &[&Path]) -> Vec<(String, String)> {
        let path = std::env::join_paths(dirs).unwrap();
        vec![("PATH".to_owned(), path.into_string().unwrap())]
    }

    #[test]
    fn a_bare_program_is_found_on_the_agents_own_path_so_std_never_forks() {
        let dir = tempfile::tempdir().unwrap();
        let (first, second) = (dir.path().join("a"), dir.path().join("b"));
        write(&first.join("node"), 0o644);
        write(&second.join("node"), 0o755);
        write(&dir.path().join("c").join("node"), 0o755);
        let env = env_path(&[&first, &second, &dir.path().join("c")]);
        assert_eq!(
            program_path(PathBuf::from("node"), &env).unwrap(),
            second.join("node")
        );
    }

    #[test]
    fn a_program_with_a_folder_is_left_alone() {
        let env = env_path(&[Path::new("/nowhere")]);
        for program in ["/usr/bin/agent", "./agent", "bin/agent"] {
            assert_eq!(
                program_path(PathBuf::from(program), &env).unwrap(),
                PathBuf::from(program)
            );
        }
    }

    #[test]
    fn a_program_missing_from_the_path_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let error = program_path(PathBuf::from("opencode"), &env_path(&[dir.path()])).unwrap_err();
        assert_eq!(error.to_string(), "couldn't find opencode on PATH");
    }
}
