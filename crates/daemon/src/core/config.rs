//! `daemon.lua`: this machine's daemon config, next to the desktop app's `client.lua`. What it
//! sets wins over what the apps choose, which then show it as set here and can't change it.
//! It can also run code when an agent's status changes, and start commands with `tectr.run`.
//!
//! What it sets is written into the daemon's state the way a client's choice would be, so
//! taking a line out leaves the value where it was, and the apps can change it again. Only
//! this machine's disk is ever read: no client can write the file, and nothing it can set
//! reaches where the daemon listens.

use std::path::{Path, PathBuf};
use std::sync::{Arc, PoisonError};
use std::time::{Duration, SystemTime};
use std::{collections::BTreeMap, fs};

use lua::{Api, Host, Script, Shared};
use mlua::{Lua, Table, Value as LuaValue};
use protocol::{DaemonConfig, DaemonState, Session, SessionStatus, StateChange};
use serde_json::json;
use tokio::sync::broadcast::error::RecvError;
use toml_edit::InlineTable;

use super::{Core, Signal};

pub const FILE: &str = "daemon.lua";
pub const REFERENCE: &str = "daemon.d.lua";
const EVENTS: &[&str] = &["status"];
/// How often the folder is checked for a saved change. Polling is plain and catches a
/// symlinked or replaced file without any special case.
const POLL: Duration = Duration::from_secs(1);
/// A command from a hook that's still running after this is stopped.
const RUN_TIME: Duration = Duration::from_secs(60);
/// The most hook problems kept at once, so one failing on every change doesn't fill the list.
const MAX_HANDLER_PROBLEMS: usize = 10;

static API: Api = Api {
    name: FILE,
    events: EVENTS,
    prelude: PRELUDE,
    install,
};

const PRELUDE: &str = r#"
local tectr, raw = ...

--- Starts a program with its arguments, without a shell, and doesn't wait for it.
function tectr.run(command)
  local problem = raw.run(command)
  if problem then
    error(problem, 2)
  end
end
"#;

const STARTER: &str = "\
-- tectr daemon config for this machine. Changes apply as soon as this file is saved.
--
-- What it sets wins over what's chosen in the apps, which show it as set here. Every setting
-- and the tectr module are in daemon.d.lua, next to this file.

---@type tectr.DaemonConfig
return {
}
";

const LUARC: &str = "{\n  \"runtime.version\": \"Lua 5.4\"\n}\n";

fn install(lua: &Lua, raw: &Table, shared: &Shared) -> mlua::Result<()> {
    let runs = shared.clone();
    raw.set(
        "run",
        lua.create_function(move |_, command: LuaValue| {
            const SHAPE: &str =
                "tectr.run takes a program and its arguments, like { \"say\", \"done\" }";
            if !runs.in_handler() {
                return Ok(Some(
                    "tectr.run only works in a handler, from tectr.on".to_owned(),
                ));
            }
            let words: Vec<String> = match command {
                LuaValue::String(text) => vec![text.to_str()?.to_string()],
                LuaValue::Table(table) => {
                    // Only text: a number would quietly become a word.
                    let mut words = Vec::new();
                    for value in table.sequence_values::<LuaValue>() {
                        match value? {
                            LuaValue::String(word) => words.push(word.to_str()?.to_string()),
                            _ => return Ok(Some(SHAPE.to_owned())),
                        }
                    }
                    words
                }
                _ => return Ok(Some(SHAPE.to_owned())),
            };
            if words.first().is_none_or(|program| program.is_empty()) {
                return Ok(Some(SHAPE.to_owned()));
            }
            runs.effects().runs.push(words);
            Ok(None)
        })?,
    )
}

/// What `daemon.lua` sets.
#[derive(Debug, Default, Clone, PartialEq)]
pub(super) struct Values {
    name: Option<String>,
    keep_awake: Option<bool>,
    /// By agent ID, like `claude`.
    agents: BTreeMap<String, AgentDefaults>,
}

#[derive(Debug, Default, Clone, PartialEq)]
struct AgentDefaults {
    model: Option<String>,
    effort: Option<String>,
}

fn text(value: &toml_edit::Value, place: &str, problems: &mut Vec<String>) -> Option<String> {
    match value.as_str().map(str::trim) {
        Some(text) if !text.is_empty() => Some(text.to_owned()),
        _ => {
            problems.push(format!("{place} has to be text, so it's ignored"));
            None
        }
    }
}

fn parse(table: &InlineTable, problems: &mut Vec<String>) -> Values {
    let mut values = Values::default();
    for (key, value) in table.iter() {
        match key {
            "name" => values.name = text(value, key, problems),
            "keep_awake" => match value.as_bool() {
                Some(flag) => values.keep_awake = Some(flag),
                None => {
                    problems.push("keep_awake has to be true or false, so it's ignored".to_owned())
                }
            },
            "agents" => {
                let Some(agents) = value.as_inline_table() else {
                    problems.push("agents has to be a table of agents by their ID, like { claude = { model = \"opus\" } }".to_owned());
                    continue;
                };
                for (agent, value) in agents.iter() {
                    let place = format!("agents.{agent}");
                    let Some(table) = value.as_inline_table() else {
                        problems.push(format!(
                            "{place} has to be a table, like {{ model = \"opus\" }}"
                        ));
                        continue;
                    };
                    let mut defaults = AgentDefaults::default();
                    for (key, value) in table.iter() {
                        let place = format!("{place}.{key}");
                        match key {
                            "model" => defaults.model = text(value, &place, problems),
                            "effort" => defaults.effort = text(value, &place, problems),
                            _ => problems.push(format!(
                                "{place} isn't something an agent has, so it's ignored"
                            )),
                        }
                    }
                    values.agents.insert(agent.to_owned(), defaults);
                }
            }
            _ => problems.push(format!(
                "{key} isn't something daemon.lua sets, so it's ignored"
            )),
        }
    }
    values
}

/// The file, the script it ran as, and what came of it.
#[derive(Debug, Default)]
pub(super) struct Runtime {
    path: Option<PathBuf>,
    /// The last version that ran, whose hooks keep running while a newer one doesn't.
    script: Option<Script>,
    values: Values,
    /// What's wrong with the file, from the last read.
    problems: Vec<String>,
    /// Hooks that failed since the last read.
    handler_problems: Vec<String>,
    /// Every config file in the folder, as last seen, to notice a save.
    stamp: Vec<(PathBuf, Option<SystemTime>, u64)>,
}

/// The Lua files a change to which could change the config: `daemon.lua` and the modules
/// next to it, but not the references or the desktop app's own.
fn stamp_of(folder: &Path) -> Vec<(PathBuf, Option<SystemTime>, u64)> {
    fn walk(folder: &Path, depth: usize, out: &mut Vec<(PathBuf, Option<SystemTime>, u64)>) {
        let Ok(entries) = fs::read_dir(folder) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(metadata) = fs::metadata(&path) else {
                continue;
            };
            if metadata.is_dir() {
                if depth < 4 {
                    walk(&path, depth + 1, out);
                }
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.ends_with(".lua") && !name.ends_with(".d.lua") && name != "client.lua" {
                out.push((path, metadata.modified().ok(), metadata.len()));
            }
        }
    }
    let mut out = Vec::new();
    walk(folder, 0, &mut out);
    out.sort();
    out
}

fn write_if_changed(path: &Path, contents: &str) -> std::io::Result<()> {
    if fs::read_to_string(path).ok().as_deref() == Some(contents) {
        return Ok(());
    }
    fs::write(path, contents)
}

/// Creates the folder, a starting `daemon.lua` and `.luarc.json` when they're missing, and
/// writes the reference next to them.
fn prepare_folder(path: &Path, agents: &[&str]) -> std::io::Result<()> {
    let folder = path.parent().unwrap_or(Path::new("."));
    fs::create_dir_all(folder)?;
    if !path.exists() {
        fs::write(path, STARTER)?;
    }
    write_if_changed(&folder.join(REFERENCE), &reference(agents))?;
    let luarc = folder.join(".luarc.json");
    if !luarc.exists() {
        fs::write(luarc, LUARC)?;
    }
    Ok(())
}

/// What a hook hears about an agent whose status changed.
fn status_context(
    state: &DaemonState,
    session: &Session,
    previous: SessionStatus,
) -> Option<serde_json::Value> {
    let (workspace, topic) = state.workspaces.iter().find_map(|workspace| {
        workspace
            .topics
            .iter()
            .find(|topic| topic.sessions.iter().any(|s| s.id == session.id))
            .map(|topic| (workspace, topic))
    })?;
    Some(json!({
        "device": { "id": state.machine.id, "name": state.machine.name },
        "workspace": { "id": workspace.id, "name": workspace.name, "path": workspace.path },
        "topic": {
            "id": topic.id,
            "name": topic.name,
            "branch": topic.worktree().map(|worktree| worktree.branch.clone()),
        },
        "session": {
            "id": session.id,
            "title": session.title.clone().unwrap_or_else(|| session.agent.clone()),
            "agent": session.agent,
            "status": session.status,
        },
        "previous": previous,
    }))
}

impl Core {
    fn config(&self) -> std::sync::MutexGuard<'_, Runtime> {
        self.config.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Reads `daemon.lua` at `path`, and again whenever it or a module next to it is saved.
    /// Creates it with the reference next to it when it isn't there yet.
    pub fn follow_config(self: &Arc<Self>, path: PathBuf) {
        let agents: Vec<&str> = self.agents.keys().map(String::as_str).collect();
        if let Err(error) = prepare_folder(&path, &agents) {
            tracing::warn!("couldn't prepare {}: {error}", path.display());
        }
        self.config().path = Some(path);
        self.reload_config();
        let core = self.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(POLL).await;
                if core
                    .shutting_down
                    .load(std::sync::atomic::Ordering::Relaxed)
                {
                    return;
                }
                let changed = {
                    let runtime = core.config();
                    let folder = runtime.path.as_deref().and_then(Path::parent);
                    folder.is_some_and(|folder| stamp_of(folder) != runtime.stamp)
                };
                if changed {
                    let core = core.clone();
                    let _ = tokio::task::spawn_blocking(move || core.reload_config()).await;
                }
            }
        });
        tokio::spawn(self.clone().follow_state());
    }

    /// Runs the file again. A file that doesn't run keeps what the last one set, and its
    /// hooks. Blocks for as long as the file takes, at most two seconds.
    pub(super) fn reload_config(&self) {
        {
            let mut runtime = self.config();
            let Some(path) = runtime.path.clone() else {
                return;
            };
            if let Some(folder) = path.parent() {
                runtime.stamp = stamp_of(folder);
            }
            runtime.handler_problems.clear();
            if !path.exists() {
                // Deleting it is a fine way to set nothing.
                runtime.script = None;
                runtime.values = Values::default();
                runtime.problems.clear();
            } else {
                match Script::load(&path, &Host::current(), &API) {
                    Ok(loaded) => {
                        let mut problems = Vec::new();
                        runtime.values = parse(&loaded.config, &mut problems);
                        runtime.problems = problems;
                        runtime.script = Some(loaded.script);
                    }
                    Err(problem) => {
                        let still = if runtime.script.is_some() {
                            "what the last version that ran set still applies"
                        } else {
                            "nothing it sets applies"
                        };
                        runtime.problems = vec![format!("{problem}. Until it runs, {still}.")];
                    }
                }
            }
        }
        self.apply_config();
    }

    /// Writes what the file sets into the state, and tells clients what it sets and what's
    /// wrong with it. Takes the config's lock and then the core's, never both at once.
    fn apply_config(&self) {
        let (values, path, mut problems) = {
            let runtime = self.config();
            let mut problems = runtime.problems.clone();
            problems.extend(runtime.handler_problems.iter().cloned());
            (
                runtime.values.clone(),
                runtime.path.as_ref().map(|path| path.display().to_string()),
                problems,
            )
        };
        let mut inner = self.lock();
        let mut locked = Vec::new();
        if let Some(name) = &values.name {
            locked.push("name".to_owned());
            if inner.state.machine.name != *name {
                match inner.store.set_machine_name(Some(name)) {
                    Ok(()) => inner.emit(StateChange::MachineRenamed { name: name.clone() }),
                    Err(error) => problems.push(format!("Couldn't save the name: {error:#}")),
                }
            }
        }
        if let Some(keep_awake) = values.keep_awake {
            locked.push("keep_awake".to_owned());
            if inner.state.settings.keep_awake != keep_awake {
                let mut settings = inner.state.settings.clone();
                settings.keep_awake = keep_awake;
                match inner.store.set_device_settings(&settings) {
                    Ok(()) => inner.emit(StateChange::DeviceSettingsChanged { settings }),
                    Err(error) => problems.push(format!("Couldn't save keep_awake: {error:#}")),
                }
            }
        }
        for (agent, defaults) in &values.agents {
            if defaults.model.is_some() {
                locked.push(format!("agents.{agent}.model"));
            }
            if defaults.effort.is_some() {
                locked.push(format!("agents.{agent}.effort"));
            }
            // An agent that isn't added gets these once it is.
            let Some(provider) = inner
                .state
                .providers
                .iter()
                .find(|provider| provider.agent == *agent)
                .cloned()
            else {
                continue;
            };
            let mut next = provider.clone();
            if let Some(model) = &defaults.model {
                if provider.model(model).is_some() {
                    next.default_model = Some(model.clone());
                } else {
                    let offered: Vec<&str> =
                        provider.models.iter().map(|m| m.id.as_str()).collect();
                    problems.push(format!(
                        "agents.{agent}.model: {} doesn't offer \"{model}\". It offers {}",
                        provider.name,
                        offered.join(", ")
                    ));
                }
            }
            if let Some(effort) = &defaults.effort {
                let model = next
                    .default_model
                    .as_deref()
                    .and_then(|id| next.model(id))
                    .or(next.models.first());
                match model {
                    Some(model) if model.efforts.iter().any(|e| &e.id == effort) => {
                        next.default_effort = Some(effort.clone());
                    }
                    Some(model) => {
                        let offered: Vec<&str> =
                            model.efforts.iter().map(|e| e.id.as_str()).collect();
                        problems.push(format!(
                            "agents.{agent}.effort: {} doesn't offer \"{effort}\". It offers {}",
                            model.name,
                            if offered.is_empty() {
                                "none".to_owned()
                            } else {
                                offered.join(", ")
                            }
                        ));
                    }
                    None => problems.push(format!(
                        "agents.{agent}.effort: {} has no models to set it on",
                        provider.name
                    )),
                }
            }
            if next != provider {
                match inner.store.upsert_provider(&next) {
                    Ok(()) => inner.emit(StateChange::ProviderChanged { provider: next }),
                    Err(error) => {
                        problems.push(format!("Couldn't save {agent}'s defaults: {error:#}"))
                    }
                }
            }
        }
        let config = DaemonConfig {
            path,
            locked,
            problems,
        };
        if *inner.state.config != config {
            inner.emit(StateChange::DaemonConfigChanged { config });
        }
    }

    /// Runs the file's hooks for an event, and returns the commands they asked for. Hooks that
    /// fail are listed with the file's problems until it's read again.
    pub(super) fn run_hooks(&self, event: &str, context: &serde_json::Value) -> Vec<Vec<String>> {
        let (runs, failed) = {
            let mut runtime = self.config();
            let Some(script) = &runtime.script else {
                return Vec::new();
            };
            if !script.events().iter().any(|listened| listened == event) {
                return Vec::new();
            }
            let (effects, problems) = script.event(event, context);
            let mut failed = false;
            for problem in problems {
                if !runtime.handler_problems.contains(&problem) {
                    runtime.handler_problems.push(problem);
                    failed = true;
                }
            }
            let overflow = runtime
                .handler_problems
                .len()
                .saturating_sub(MAX_HANDLER_PROBLEMS);
            runtime.handler_problems.drain(..overflow);
            (effects.runs, failed)
        };
        if failed {
            self.apply_config();
        }
        runs
    }

    /// Starts a command a hook asked for, and stops it if it's still going after a minute.
    /// Nothing waits for it, and what it prints goes nowhere.
    fn start_command(&self, words: Vec<String>) {
        let Some((program, args)) = words.split_first() else {
            return;
        };
        let mut command = tokio::process::Command::new(program);
        command
            .args(args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true);
        match command.spawn() {
            Ok(mut child) => {
                tokio::spawn(async move {
                    if tokio::time::timeout(RUN_TIME, child.wait()).await.is_err() {
                        let _ = child.kill().await;
                    }
                });
            }
            Err(error) => {
                let problem = format!("tectr.run couldn't start {program}: {error}");
                let mut runtime = self.config();
                if !runtime.handler_problems.contains(&problem) {
                    runtime.handler_problems.push(problem);
                    drop(runtime);
                    self.apply_config();
                }
            }
        }
    }

    /// Follows the state for what the config cares about: an agent's status changing, which
    /// runs hooks, and agents being added or reporting their models, which the defaults then
    /// apply to.
    async fn follow_state(self: Arc<Self>) {
        let (mut state, mut signals) = self.snapshot_and_subscribe();
        loop {
            let change = match signals.recv().await {
                Ok(Signal::State(change)) => change,
                Ok(Signal::Event(_)) => continue,
                Err(RecvError::Lagged(_)) => {
                    (state, signals) = self.snapshot_and_subscribe();
                    continue;
                }
                Err(RecvError::Closed) => return,
            };
            let previous = match &*change {
                StateChange::SessionChanged { session } => {
                    state.session(&session.id).map(|before| before.status)
                }
                _ => None,
            };
            state.apply(&change);
            match &*change {
                StateChange::ProviderChanged { .. } => self.apply_config(),
                StateChange::SessionChanged { session } => {
                    let Some(previous) = previous.filter(|before| *before != session.status) else {
                        continue;
                    };
                    let Some(context) = status_context(&state, session, previous) else {
                        continue;
                    };
                    let core = self.clone();
                    let runs =
                        tokio::task::spawn_blocking(move || core.run_hooks("status", &context))
                            .await
                            .unwrap_or_default();
                    for words in runs {
                        self.start_command(words);
                    }
                }
                _ => {}
            }
        }
    }
}

/// `daemon.d.lua`: what `daemon.lua` can set and the module it runs with, for the Lua
/// language server and for reading.
pub fn reference(agents: &[&str]) -> String {
    let agents = agents
        .iter()
        .map(|agent| format!("\"{agent}\""))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        r##"---@meta
-- What tectr's daemon config, daemon.lua, can set, and the tectr module it runs with. The
-- daemon rewrites this file when it starts, so don't edit it: daemon.lua, next to it, is
-- yours. client.lua, for the desktop app, is described in client.d.lua.
--
-- daemon.lua returns a table with what it sets, which wins over what's chosen in the apps:
--
--   ---@type tectr.DaemonConfig
--   return {{
--     name = "studio",
--     agents = {{ claude = {{ model = "opus", effort = "high" }} }},
--   }}
--
-- The apps show what it sets as set here, and can't change it. Taking a line out leaves the
-- value as it is, and the apps can change it again. It's read again within a second of being
-- saved, and a file that doesn't run keeps what the last version set. The device's page
-- lists what's wrong with it.
--
-- It runs in Lua 5.4 without io, package, debug or os.execute: require loads modules from
-- the same folder, and tectr.run starts commands from a hook. A run that takes longer than
-- two seconds, or a hook that takes longer than a quarter of a second, is stopped.
{module}
--- daemon.lua: runs `handler` whenever `event` happens on this device, with what it's about,
--- even with no app open. Hooks can use tectr.run.
---
--- - status: an agent's status changed, in any topic.
---@overload fun(event: "status", handler: fun(ctx: tectr.daemon.StatusContext))
---@param event "status"
---@param handler fun(ctx: table)
function tectr.on(event, handler) end

--- daemon.lua: starts a program with its arguments, without a shell, and doesn't wait for
--- it. It gets the daemon's environment, and nothing it prints is kept. One still running
--- after a minute is stopped. Only in a hook.
---
---   tectr.run({{ "say", ctx.topic.name .. " is done" }})
---@param command string|string[]
function tectr.run(command) end

---@alias tectr.daemon.Status "starting"|"ready"|"working"|"waiting_for_you"|"done"|"failed"|"stopped"

---@class tectr.daemon.Session
---@field id string
---@field title string
---@field agent string Its agent's ID, like "claude".
---@field status tectr.daemon.Status

---@class tectr.daemon.StatusContext
---@field device tectr.Device
---@field workspace tectr.Workspace
---@field topic tectr.Topic
---@field session tectr.daemon.Session
---@field previous tectr.daemon.Status

---@class tectr.DaemonConfig
---@field name? string This device's name, in every app. Default: what it was named in an app, or its hostname.
---@field keep_awake? boolean Keep the machine from sleeping while an agent starts or works. Closing a laptop's lid still sleeps. Default: true.
---@field agents? table<string, tectr.daemon.Agent> Defaults for this device's agents, by ID: {agents}. They apply once the agent is added on the device's page.

---@class tectr.daemon.Agent
---@field model? string The model new tabs start on, by its ID. The device's page lists what the agent offers.
---@field effort? string The effort new tabs start with, one the model offers.
"##,
        module = lua::MODULE_REFERENCE,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::tests::options;
    use protocol::{Command, ProviderEffort, ProviderModel};

    fn provider() -> protocol::Provider {
        let effort = |id: &str| ProviderEffort {
            id: id.to_owned(),
            name: id.to_owned(),
        };
        protocol::Provider {
            agent: "claude".to_owned(),
            name: "Claude".to_owned(),
            version: None,
            modes: Vec::new(),
            models: vec![
                ProviderModel {
                    id: "sonnet".to_owned(),
                    name: "Sonnet".to_owned(),
                    efforts: vec![effort("low"), effort("high")],
                },
                ProviderModel {
                    id: "opus".to_owned(),
                    name: "Opus".to_owned(),
                    efforts: vec![effort("high"), effort("max")],
                },
            ],
            default_model: None,
            default_effort: None,
            recommended_model: None,
            can_fork: false,
        }
    }

    struct Fixture {
        _dir: tempfile::TempDir,
        core: Arc<Core>,
        path: PathBuf,
    }

    impl Fixture {
        fn new(text: &str) -> Self {
            let dir = tempfile::tempdir().unwrap();
            fs::create_dir_all(dir.path().join("data")).unwrap();
            let core = Core::open(&dir.path().join("data"), options("host", None)).unwrap();
            {
                let mut inner = core.lock();
                let provider = provider();
                inner.store.upsert_provider(&provider).unwrap();
                inner.emit(StateChange::ProviderChanged { provider });
            }
            let path = dir.path().join("config").join(FILE);
            prepare_folder(&path, &["claude"]).unwrap();
            fs::write(&path, text).unwrap();
            core.config().path = Some(path.clone());
            core.reload_config();
            Self {
                _dir: dir,
                core,
                path,
            }
        }

        fn write(&self, text: &str) {
            fs::write(&self.path, text).unwrap();
            self.core.reload_config();
        }

        fn state(&self) -> DaemonState {
            self.core.snapshot_and_subscribe().0
        }
    }

    #[tokio::test]
    async fn what_it_sets_wins_and_the_apps_cant_change_it() {
        let fixture = Fixture::new(
            "return { name = 'studio', keep_awake = false, agents = { claude = { model = 'opus', effort = 'max' } } }",
        );
        let state = fixture.state();
        assert_eq!(state.config.problems, Vec::<String>::new());
        assert_eq!(state.machine.name, "studio");
        assert!(!state.settings.keep_awake);
        assert_eq!(state.providers[0].default_model.as_deref(), Some("opus"));
        assert_eq!(state.providers[0].default_effort.as_deref(), Some("max"));
        assert_eq!(
            state.config.locked,
            [
                "name",
                "keep_awake",
                "agents.claude.model",
                "agents.claude.effort"
            ]
        );
        assert!(state.config.path.unwrap().ends_with("daemon.lua"));

        let core = &fixture.core;
        let refused = [
            core.handle(Command::RenameMachine {
                name: "other".to_owned(),
            })
            .await,
            core.handle(Command::SetDeviceSettings {
                settings: protocol::DeviceSettings { keep_awake: true },
            })
            .await,
            core.handle(Command::SetProviderDefaults {
                agent: "claude".to_owned(),
                model: Some("sonnet".to_owned()),
                effort: Some("high".to_owned()),
            })
            .await,
        ];
        for result in refused {
            let error = result.unwrap_err();
            assert!(error.message.contains("daemon.lua"), "{}", error.message);
        }
        assert_eq!(fixture.state().machine.name, "studio");

        // Taking it out leaves the value, and the apps can change it again.
        fixture.write("return {}");
        let state = fixture.state();
        assert!(state.config.locked.is_empty());
        assert_eq!(state.machine.name, "studio");
        core.handle(Command::RenameMachine {
            name: "other".to_owned(),
        })
        .await
        .unwrap();
        assert_eq!(fixture.state().machine.name, "other");
    }

    #[tokio::test]
    async fn only_what_it_sets_is_locked() {
        let fixture = Fixture::new("return { agents = { claude = { model = 'opus' } } }");
        fixture
            .core
            .handle(Command::SetProviderDefaults {
                agent: "claude".to_owned(),
                model: Some("opus".to_owned()),
                effort: Some("max".to_owned()),
            })
            .await
            .unwrap();
        assert_eq!(
            fixture.state().providers[0].default_effort.as_deref(),
            Some("max")
        );
    }

    #[tokio::test]
    async fn mistakes_are_listed_and_a_file_that_does_not_run_keeps_what_it_set() {
        let fixture = Fixture::new(
            "return { name = 'studio', colour = 'red', agents = { claude = { model = 'gpt', speed = 1 } } }",
        );
        let problems = fixture.state().config.problems.join("\n");
        for expected in [
            "colour isn't something daemon.lua sets",
            "agents.claude.speed isn't something an agent has",
            "agents.claude.model: Claude doesn't offer \"gpt\". It offers sonnet, opus",
        ] {
            assert!(problems.contains(expected), "{expected} in:\n{problems}");
        }

        fixture.write("return { name = ");
        let state = fixture.state();
        assert_eq!(state.machine.name, "studio");
        assert_eq!(state.config.locked, ["name", "agents.claude.model"]);
        // The load error first, then what's still wrong with what still applies.
        assert_eq!(
            state.config.problems.len(),
            2,
            "{:?}",
            state.config.problems
        );
        assert!(
            state.config.problems[0].starts_with("daemon.lua:1:")
                && state.config.problems[0]
                    .contains("what the last version that ran set still applies"),
            "{:?}",
            state.config.problems
        );
    }

    #[tokio::test]
    async fn hooks_hear_status_changes_and_start_commands() {
        let fixture = Fixture::new(
            "tectr.on('status', function(ctx)
               if ctx.session.status == 'done' then
                 tectr.run({ 'touch', ctx.workspace.path .. '/' .. ctx.topic.name })
               end
             end)
             return {}",
        );
        let done = fixture._dir.path().join("done-marker");
        let context = json!({
            "workspace": { "path": fixture._dir.path().display().to_string() },
            "topic": { "name": "done-marker" },
            "session": { "status": "done" },
        });
        let runs = fixture.core.run_hooks("status", &context);
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0][0], "touch");
        for words in runs {
            fixture.core.start_command(words);
        }
        for _ in 0..50 {
            if done.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(done.exists());

        // A program that isn't there is listed, rather than lost.
        fixture
            .core
            .start_command(vec!["tectr-no-such-program".to_owned()]);
        let problems = fixture.state().config.problems.join("\n");
        assert!(
            problems.contains("tectr.run couldn't start tectr-no-such-program"),
            "{problems}"
        );
    }

    #[tokio::test]
    async fn run_is_only_for_hooks_and_takes_a_program_with_arguments() {
        let fixture = Fixture::new("tectr.run({ 'say', 'hi' })");
        assert!(fixture.state().config.problems[0].contains("tectr.run only works in a handler"));
        fixture.write("tectr.on('status', function() tectr.run({ 'say', 3 }) end) return {}");
        fixture.core.run_hooks("status", &json!({}));
        let problems = fixture.state().config.problems.join("\n");
        assert!(
            problems.contains("tectr.run takes a program and its arguments"),
            "{problems}"
        );
    }

    #[tokio::test]
    async fn the_readme_example_runs_without_problems() {
        let readme = include_str!("../../../../README.md");
        let example = readme
            .split("```lua\n")
            .nth(3)
            .and_then(|block| block.split("\n```").next())
            .expect("the README's third Lua example is daemon.lua");
        let fixture = Fixture::new(example);
        let state = fixture.state();
        assert_eq!(state.config.problems, Vec::<String>::new());
        assert_eq!(state.machine.name, "studio");
        let context = status_context_for_test("done");
        let runs = fixture.core.run_hooks("status", &context);
        assert_eq!(runs, [vec!["say".to_owned(), "tectr done".to_owned()]]);
    }

    fn status_context_for_test(status: &str) -> serde_json::Value {
        json!({ "topic": { "name": "tectr" }, "session": { "status": status } })
    }

    #[test]
    fn a_save_shows_in_the_stamp_and_the_desktop_apps_files_dont() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("daemon.lua"), "return {}").unwrap();
        fs::write(dir.path().join("client.lua"), "return {}").unwrap();
        fs::write(dir.path().join("daemon.d.lua"), "").unwrap();
        let before = stamp_of(dir.path());
        assert_eq!(before.len(), 1);
        fs::create_dir_all(dir.path().join("hooks")).unwrap();
        fs::write(dir.path().join("hooks").join("say.lua"), "return {}").unwrap();
        assert_ne!(stamp_of(dir.path()), before);
    }

    #[test]
    fn the_reference_names_every_setting_and_is_plain_ascii() {
        let reference = reference(&["claude", "codex"]);
        assert!(reference.is_ascii());
        for expected in [
            "---@class tectr.DaemonConfig",
            "---@field keep_awake? boolean",
            "\"claude\", \"codex\"",
            "function tectr.run(command) end",
            "---@class tectr.Module",
        ] {
            assert!(reference.contains(expected), "{expected}");
        }
    }

    #[test]
    fn a_new_folder_gets_a_starter_and_the_reference() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tectr").join(FILE);
        prepare_folder(&path, &["claude"]).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), STARTER);
        assert!(dir.path().join("tectr").join(REFERENCE).exists());
        // A file of its own is never written over.
        fs::write(&path, "return { name = 'x' }").unwrap();
        prepare_folder(&path, &["claude"]).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "return { name = 'x' }");
    }
}
