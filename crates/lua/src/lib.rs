//! Runs tectr's Lua configs: `client.lua` for the desktop app and `daemon.lua` for the daemon.
//! It's Lua 5.4 with what a config needs and nothing that reaches out of it by itself: no files
//! besides the modules in its own folder, no processes and no network. Each side adds what it
//! offers on top through an [`Api`], like the client's `tectr.act` or the daemon's `tectr.run`.
//! The config's own machine already trusts whoever writes it, so the limits are there so a
//! mistake can't hang or swallow the program: every run has a deadline and the state has a
//! memory limit.
//!
//! The file returns a table of settings, which becomes a `toml_edit` tree each side checks.
//! Code that runs later is registered with `tectr.on`, and lives in the state this keeps until
//! the file is read again.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use mlua::{
    Function, HookTriggers, Lua, LuaOptions, MultiValue, RegistryKey, StdLib, Table,
    Value as LuaValue, VmState,
};
use toml_edit::{Array, InlineTable, Value};

const MEMORY_LIMIT: usize = 64 << 20;
const LOAD_TIME: Duration = Duration::from_secs(2);
/// Handlers run while someone waits for the app to respond, so they get far less.
const HANDLER_TIME: Duration = Duration::from_millis(250);
/// Deeper than any config, and shallow enough that a table holding itself stops quickly.
const MAX_DEPTH: usize = 32;
const MODULE: &str = "tectr.module";
const LOADED: &str = "tectr.loaded";

const PRELUDE: &str = include_str!("prelude.lua");

/// The part of the `tectr` module every config has, as Lua language server annotations, for
/// each side's reference file. Both references describe it, which the language server merges.
pub const MODULE_REFERENCE: &str = r##"
---@class tectr.Module
---@field os "macos"|"linux"|"windows" The system it runs on.
---@field hostname string This machine's name, so one config can serve several.
---@field home string The home folder.
---@field config_dir string The folder the config is in, where require finds modules.
---@field version string tectr's version.
tectr = {}

--- A new table with every table merged into it in turn, nested tables included. Lists are
--- replaced rather than joined.
---@param ... table
---@return table
function tectr.merge(...) end

---@class tectr.Device
---@field id string
---@field name string

---@class tectr.Workspace
---@field id string
---@field name string
---@field path string

---@class tectr.Topic
---@field id string
---@field name string
---@field branch? string What its worktree has checked out.
"##;

/// What the config asked for while it ran, for the side running it to carry out.
#[derive(Debug, Default)]
pub struct Effects {
    /// The client's global actions to run, in order.
    pub actions: Vec<String>,
    /// The client's toasts to show.
    pub notices: Vec<String>,
    /// The client's overrides set, or cleared with None, in the order it happened.
    pub layers: Vec<(String, Option<InlineTable>)>,
    /// The daemon's commands to start, each a program and its arguments.
    pub runs: Vec<Vec<String>>,
}

/// What one side offers a config on top of the shared module.
pub struct Api {
    /// The config's file name, for messages from `print`.
    pub name: &'static str,
    /// What `tectr.on` can listen to.
    pub events: &'static [&'static str],
    /// Lua run after the shared prelude with the module, `raw` and the prelude's internal
    /// table, which wraps what `install` added to `raw` so mistakes point at the config.
    pub prelude: &'static str,
    /// Adds this side's functions to `raw`.
    pub install: fn(&Lua, &Table, &Shared) -> mlua::Result<()>,
}

/// What functions from `install` share with the script: where effects go, and whether a
/// handler is running, since some things only make sense in one.
#[derive(Clone, Default)]
pub struct Shared {
    effects: Arc<Mutex<Effects>>,
    in_handler: Arc<AtomicBool>,
}

impl Shared {
    /// Records an effect.
    pub fn effects(&self) -> std::sync::MutexGuard<'_, Effects> {
        lock(&self.effects)
    }

    /// Whether a handler from `tectr.on` or a bound key is running, rather than the file.
    pub fn in_handler(&self) -> bool {
        self.in_handler.load(Ordering::Relaxed)
    }
}

/// A config that ran, and the state its handlers live in.
pub struct Script {
    lua: Lua,
    api: &'static Api,
    deadline: Arc<Mutex<Instant>>,
    shared: Shared,
    /// `{ handlers = { [event] = { fn, ... } }, binds = { { key, run }, ... } }` from the prelude.
    internal: RegistryKey,
}

impl std::fmt::Debug for Script {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Script").finish_non_exhaustive()
    }
}

/// The result of running the file.
#[derive(Debug)]
pub struct Loaded {
    pub script: Script,
    pub config: InlineTable,
    /// What it did while loading, such as overrides it starts with.
    pub effects: Effects,
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// An error as one line someone can act on, with where it happened when Lua knows.
pub fn describe(error: &mlua::Error) -> String {
    let text = match error {
        mlua::Error::CallbackError { cause, .. } => return describe(cause),
        mlua::Error::SyntaxError { message, .. } => message.clone(),
        mlua::Error::RuntimeError(message) => message.clone(),
        mlua::Error::MemoryError(_) => {
            format!("it used more than {} MB of memory", MEMORY_LIMIT >> 20)
        }
        other => other.to_string(),
    };
    let text = text.split("\nstack traceback").next().unwrap_or_default();
    text.trim().to_owned()
}

/// Where a module's file is, if its name is one: dotted words, as in `require("themes.dark")`.
/// Names can't climb out of the folder, since they have no slashes or `..`.
fn module_path(folder: &Path, name: &str) -> Result<PathBuf, String> {
    let valid = !name.is_empty()
        && name.split('.').all(|part| {
            !part.is_empty()
                && part
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        });
    if !valid {
        return Err(format!(
            "\"{name}\" isn't a module name. Modules are files next to the config, named like \"themes\" or \"themes.dark\""
        ));
    }
    let relative = name.replace('.', "/");
    let file = folder.join(format!("{relative}.lua"));
    if file.is_file() {
        return Ok(file);
    }
    let init = folder.join(relative).join("init.lua");
    if init.is_file() {
        return Ok(init);
    }
    Err(format!(
        "there's no module \"{name}\": looked for {} and {}",
        file.display(),
        init.display()
    ))
}

fn shown_name(folder: &Path, path: &Path) -> String {
    path.strip_prefix(folder)
        .unwrap_or(path)
        .display()
        .to_string()
}

/// A Lua value as a setting. Functions and other things that aren't data can't be settings.
pub fn to_toml(value: &LuaValue, path: &str) -> Result<Value, String> {
    to_toml_at(value, path, 0)
}

fn to_toml_at(value: &LuaValue, path: &str, depth: usize) -> Result<Value, String> {
    let place = if path.is_empty() { "the config" } else { path };
    match value {
        LuaValue::Boolean(flag) => Ok(Value::from(*flag)),
        LuaValue::Integer(number) => Ok(Value::from(*number)),
        LuaValue::Number(number) if number.is_finite() => Ok(Value::from(*number)),
        LuaValue::Number(_) => Err(format!("{place} has to be a finite number")),
        LuaValue::String(text) => text
            .to_str()
            .map(|text| Value::from(&*text))
            .map_err(|_| format!("{place} has to be UTF-8 text")),
        LuaValue::Table(table) => {
            if depth >= MAX_DEPTH {
                return Err(format!(
                    "{place} is nested too deeply. Does a table contain itself?"
                ));
            }
            table_to_toml(table, path, depth)
        }
        LuaValue::Function(_) => Err(format!(
            "{place} is a function, which can't be a setting. Run code later with tectr.on or tectr.bind"
        )),
        LuaValue::Nil => Err(format!("{place} is nil")),
        _ => Err(format!(
            "{place} isn't a setting: it has to be text, a number, true or false, or a table"
        )),
    }
}

fn table_to_toml(table: &Table, path: &str, depth: usize) -> Result<Value, String> {
    let mut named = Vec::new();
    let mut listed = Vec::new();
    for pair in table.pairs::<LuaValue, LuaValue>() {
        let (key, value) = pair.map_err(|error| describe(&error))?;
        match key {
            LuaValue::String(key) => {
                let key = key
                    .to_str()
                    .map_err(|_| format!("{path} has a name that isn't UTF-8"))?
                    .to_string();
                named.push((key, value));
            }
            LuaValue::Integer(index) => listed.push((index, value)),
            _ => {
                return Err(format!(
                    "{path} has a key that isn't a name or a position in a list"
                ));
            }
        }
    }
    let inner = |name: &str| {
        if path.is_empty() {
            name.to_owned()
        } else {
            format!("{path}.{name}")
        }
    };
    if !listed.is_empty() {
        if !named.is_empty() {
            return Err(format!(
                "{path} mixes a list with named entries. Use one or the other"
            ));
        }
        listed.sort_by_key(|(index, _)| *index);
        let mut array = Array::new();
        for (expected, (index, value)) in (1..).zip(&listed) {
            if *index != expected {
                return Err(format!("{path} is a list with a gap at {expected}"));
            }
            array.push(to_toml_at(value, &format!("{path}[{index}]"), depth + 1)?);
        }
        return Ok(Value::Array(array));
    }
    // Sorted, so the same file always reads the same way.
    named.sort_by(|a, b| a.0.cmp(&b.0));
    let mut out = InlineTable::new();
    for (key, value) in &named {
        out.insert(key, to_toml_at(value, &inner(key), depth + 1)?);
    }
    Ok(Value::InlineTable(out))
}

/// Context from the app, as Lua sees it.
pub fn to_lua(lua: &Lua, value: &serde_json::Value) -> mlua::Result<LuaValue> {
    Ok(match value {
        serde_json::Value::Null => LuaValue::Nil,
        serde_json::Value::Bool(flag) => LuaValue::Boolean(*flag),
        serde_json::Value::Number(number) => match number.as_i64() {
            Some(whole) => LuaValue::Integer(whole),
            None => LuaValue::Number(number.as_f64().unwrap_or_default()),
        },
        serde_json::Value::String(text) => LuaValue::String(lua.create_string(text)?),
        serde_json::Value::Array(items) => {
            let table = lua.create_table()?;
            for item in items {
                table.raw_push(to_lua(lua, item)?)?;
            }
            LuaValue::Table(table)
        }
        serde_json::Value::Object(entries) => {
            let table = lua.create_table()?;
            for (key, item) in entries {
                table.raw_set(key.as_str(), to_lua(lua, item)?)?;
            }
            LuaValue::Table(table)
        }
    })
}

/// Facts about where the config runs, so one file can serve several machines.
#[derive(Debug, Clone)]
pub struct Host {
    pub os: &'static str,
    pub hostname: String,
    pub home: String,
}

impl Host {
    pub fn current() -> Self {
        let os = match std::env::consts::OS {
            "macos" => "macos",
            "windows" => "windows",
            _ => "linux",
        };
        Self {
            os,
            hostname: gethostname::gethostname().to_string_lossy().into_owned(),
            home: std::env::var("HOME").unwrap_or_default(),
        }
    }
}

/// Takes out what reaches outside the config: files, processes, and binary chunks, which
/// can crash the interpreter.
fn trim_globals(lua: &Lua) -> mlua::Result<()> {
    let globals = lua.globals();
    for name in ["dofile", "loadfile"] {
        globals.raw_set(name, LuaValue::Nil)?;
    }
    let os: Table = globals.get("os")?;
    for name in [
        "execute",
        "exit",
        "remove",
        "rename",
        "setlocale",
        "tmpname",
    ] {
        os.raw_set(name, LuaValue::Nil)?;
    }
    let string: Table = globals.get("string")?;
    string.raw_set("dump", LuaValue::Nil)?;
    Ok(())
}

impl Script {
    /// Runs the file at `path` with what `api` offers. An error is one line, with where it
    /// happened.
    pub fn load(path: &Path, host: &Host, api: &'static Api) -> Result<Loaded, String> {
        let folder = path.parent().unwrap_or(Path::new(".")).to_owned();
        let name = path.file_name().map_or_else(
            || "config".to_owned(),
            |name| name.to_string_lossy().into_owned(),
        );
        let text = fs::read_to_string(path)
            .map_err(|error| format!("Couldn't read {}: {error}", path.display()))?;
        let libs = StdLib::TABLE
            | StdLib::STRING
            | StdLib::MATH
            | StdLib::UTF8
            | StdLib::COROUTINE
            | StdLib::OS;
        let lua = Lua::new_with(libs, LuaOptions::new()).map_err(|error| describe(&error))?;
        let script = Self {
            api,
            deadline: Arc::new(Mutex::new(Instant::now() + LOAD_TIME)),
            shared: Shared::default(),
            internal: lua
                .create_registry_value(LuaValue::Nil)
                .map_err(|e| describe(&e))?,
            lua,
        };
        let internal = script
            .prepare(&folder, host)
            .map_err(|error| format!("Couldn't start Lua: {}", describe(&error)))?;
        let script = Self { internal, ..script };
        let returned: LuaValue = script
            .lua
            .load(text)
            .set_name(format!("@{name}"))
            .call(())
            .map_err(|error| describe(&error))?;
        let config = match returned {
            LuaValue::Nil => InlineTable::new(),
            LuaValue::Table(_) => match to_toml(&returned, "")? {
                Value::InlineTable(table) => table,
                _ => {
                    return Err(format!(
                        "{name} has to return a table of settings, not a list"
                    ));
                }
            },
            _ => return Err(format!("{name} has to return a table of settings")),
        };
        let effects = std::mem::take(&mut *script.shared.effects());
        Ok(Loaded {
            script,
            config,
            effects,
        })
    }

    fn prepare(&self, folder: &Path, host: &Host) -> mlua::Result<RegistryKey> {
        let lua = &self.lua;
        lua.set_memory_limit(MEMORY_LIMIT)?;
        let deadline = self.deadline.clone();
        lua.set_global_hook(
            HookTriggers::new().every_nth_instruction(1_000),
            move |_, _| {
                if Instant::now() > *lock(&deadline) {
                    Err(mlua::Error::runtime(
                        "it took too long, so it was stopped. Is there a loop that never ends?",
                    ))
                } else {
                    Ok(VmState::Continue)
                }
            },
        )?;
        trim_globals(lua)?;

        let tectr = lua.create_table()?;
        tectr.set("os", host.os)?;
        tectr.set("hostname", host.hostname.as_str())?;
        tectr.set("home", host.home.as_str())?;
        tectr.set("config_dir", folder.display().to_string())?;
        tectr.set("version", env!("CARGO_PKG_VERSION"))?;

        // The preludes wrap these, so a mistake is reported where the config made it.
        let raw = lua.create_table()?;
        (self.api.install)(lua, &raw, &self.shared)?;
        let name = self.api.name;
        raw.set(
            "print",
            lua.create_function(move |_, values: MultiValue| {
                let line: Vec<String> = values
                    .iter()
                    .map(|value| value.to_string().unwrap_or_else(|_| "?".to_owned()))
                    .collect();
                eprintln!("{name}: {}", line.join("\t"));
                Ok(())
            })?,
        )?;

        lua.set_named_registry_value(MODULE, tectr.clone())?;
        lua.set_named_registry_value(LOADED, lua.create_table()?)?;
        let modules = folder.to_owned();
        let require = lua.create_function(move |lua, name: String| {
            if name == "tectr" {
                return lua.named_registry_value::<LuaValue>(MODULE);
            }
            let loaded: Table = lua.named_registry_value(LOADED)?;
            match loaded.raw_get::<LuaValue>(name.as_str())? {
                LuaValue::Nil => {}
                LuaValue::Boolean(false) => {
                    return Err(mlua::Error::runtime(format!(
                        "\"{name}\" requires itself, through the modules it requires"
                    )));
                }
                value => return Ok(value),
            }
            let path = module_path(&modules, &name).map_err(mlua::Error::runtime)?;
            let shown = shown_name(&modules, &path);
            let text = fs::read_to_string(&path)
                .map_err(|error| mlua::Error::runtime(format!("Couldn't read {shown}: {error}")))?;
            loaded.raw_set(name.as_str(), false)?;
            let value: LuaValue = lua.load(text).set_name(format!("@{shown}")).call(())?;
            let value = if value.is_nil() {
                LuaValue::Boolean(true)
            } else {
                value
            };
            loaded.raw_set(name.as_str(), value.clone())?;
            Ok(value)
        })?;

        let events = lua.create_sequence_from(self.api.events.iter().copied())?;
        let internal: Table = lua.load(PRELUDE).set_name("@tectr").call((
            tectr.clone(),
            raw.clone(),
            events,
            require,
        ))?;
        lua.load(self.api.prelude).set_name("@tectr").call::<()>((
            tectr.clone(),
            raw,
            internal.clone(),
        ))?;
        lua.globals().set("tectr", tectr)?;
        lua.create_registry_value(internal)
    }

    fn internal(&self) -> mlua::Result<Table> {
        self.lua.registry_value(&self.internal)
    }

    /// The events the config listens to, so the app only sends those.
    pub fn events(&self) -> Vec<String> {
        let Ok(handlers) = self.internal().and_then(|t| t.get::<Table>("handlers")) else {
            return Vec::new();
        };
        self.api
            .events
            .iter()
            .filter(|event| handlers.contains_key(**event).unwrap_or(false))
            .map(|event| (*event).to_owned())
            .collect()
    }

    /// The keys `tectr.bind` took, in order. A key's position is how it's run.
    pub fn binds(&self) -> Vec<String> {
        let Ok(binds) = self.internal().and_then(|t| t.get::<Table>("binds")) else {
            return Vec::new();
        };
        binds
            .sequence_values::<Table>()
            .filter_map(|bind| bind.ok()?.get::<String>("key").ok())
            .collect()
    }

    fn run(&self, what: &str, handler: &Function, context: &LuaValue, problems: &mut Vec<String>) {
        *lock(&self.deadline) = Instant::now() + HANDLER_TIME;
        self.shared.in_handler.store(true, Ordering::Relaxed);
        let result = handler.call::<()>(context.clone());
        self.shared.in_handler.store(false, Ordering::Relaxed);
        if let Err(error) = result {
            problems.push(format!("{what} failed: {}", describe(&error)));
        }
    }

    fn finish(&self, problems: Vec<String>) -> (Effects, Vec<String>) {
        (std::mem::take(&mut *self.shared.effects()), problems)
    }

    /// Runs every handler for an event, each with its own deadline. One failing doesn't stop
    /// the rest.
    pub fn event(&self, event: &str, context: &serde_json::Value) -> (Effects, Vec<String>) {
        let mut problems = Vec::new();
        let handlers = self
            .internal()
            .and_then(|t| t.get::<Table>("handlers"))
            .and_then(|t| t.get::<Option<Table>>(event));
        let context = to_lua(&self.lua, context);
        match (handlers, context) {
            (Ok(Some(handlers)), Ok(context)) => {
                for handler in handlers.sequence_values::<Function>().flatten() {
                    self.run(
                        &format!("A handler for {event}"),
                        &handler,
                        &context,
                        &mut problems,
                    );
                }
            }
            (Ok(None), _) => {}
            (Err(error), _) | (_, Err(error)) => problems.push(describe(&error)),
        }
        self.finish(problems)
    }

    /// Runs what `tectr.bind` bound to the key at this position.
    pub fn key(&self, index: usize, context: &serde_json::Value) -> (Effects, Vec<String>) {
        let mut problems = Vec::new();
        let handler = self
            .internal()
            .and_then(|t| t.get::<Table>("binds"))
            .and_then(|t| t.get::<Option<Table>>(index + 1))
            .and_then(|bind| bind.map(|b| b.get::<Function>("run")).transpose());
        match (handler, to_lua(&self.lua, context)) {
            (Ok(Some(handler)), Ok(context)) => {
                let key = self.binds().get(index).cloned().unwrap_or_default();
                self.run(&format!("The key {key}"), &handler, &context, &mut problems);
            }
            (Ok(None), _) => {}
            (Err(error), _) | (_, Err(error)) => problems.push(describe(&error)),
        }
        self.finish(problems)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn notify(lua: &Lua, raw: &Table, shared: &Shared) -> mlua::Result<()> {
        let shared = shared.clone();
        raw.set(
            "notify",
            lua.create_function(move |_, text: String| {
                shared.effects().notices.push(text);
                Ok(())
            })?,
        )
    }

    static API: Api = Api {
        name: "test.lua",
        events: &["focus", "window"],
        prelude: "local tectr, raw = ... function tectr.notify(text) raw.notify(tostring(text)) end",
        install: notify,
    };

    fn host() -> Host {
        Host {
            os: "macos",
            hostname: "studio".to_owned(),
            home: "/Users/me".to_owned(),
        }
    }

    fn write(folder: &Path, name: &str, text: &str) -> PathBuf {
        let path = folder.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, text).unwrap();
        path
    }

    fn load(text: &str) -> Result<Loaded, String> {
        let folder = tempfile::tempdir().unwrap();
        let path = write(folder.path(), "test.lua", text);
        Script::load(&path, &host(), &API)
    }

    fn config(text: &str) -> String {
        load(text).unwrap().config.to_string()
    }

    #[test]
    fn a_returned_table_becomes_settings_in_a_stable_order() {
        assert_eq!(
            config(
                "return { vim = { enabled = true }, appearance = { text = { size = 15, line_height = 1.5 } } }"
            ),
            "{ appearance = { text = { line_height = 1.5, size = 15 } }, vim = { enabled = true } }"
        );
        assert_eq!(
            config("return { keys = { 'a', 'b' } }"),
            "{ keys = [\"a\", \"b\"] }"
        );
        assert_eq!(config("return nil"), "{}");
    }

    #[test]
    fn what_isnt_data_says_where_it_is() {
        for (text, expected) in [
            ("return { a = { b = print } }", "a.b is a function"),
            (
                "return { a = { 1, x = 2 } }",
                "a mixes a list with named entries",
            ),
            (
                "return { a = { [1] = 1, [3] = 3 } }",
                "a is a list with a gap at 2",
            ),
            ("return { a = 0/0 }", "a has to be a finite number"),
            ("return 5", "has to return a table of settings"),
            ("local t = {} t.t = t return { t = t }", "nested too deeply"),
        ] {
            let error = load(text).unwrap_err();
            assert!(error.contains(expected), "{text}: {error}");
        }
    }

    #[test]
    fn errors_say_the_file_and_line() {
        let error = load("local x = 1\nerror('boom')\n").unwrap_err();
        assert_eq!(error, "test.lua:2: boom");
        let error = load("return {\n  a = ,\n}").unwrap_err();
        assert!(error.starts_with("test.lua:2:"), "{error}");
    }

    #[test]
    fn a_loop_that_never_ends_is_stopped() {
        let started = Instant::now();
        let error = load("while true do end").unwrap_err();
        assert!(error.contains("took too long"), "{error}");
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn running_out_of_memory_is_an_error_rather_than_a_crash() {
        let error =
            load("local t = {} for i = 1, 1e9 do t[i] = ('x'):rep(1000) .. i end").unwrap_err();
        assert!(error.contains("memory"), "{error}");
    }

    #[test]
    fn nothing_reaches_outside_the_config() {
        for name in ["io", "package", "debug", "dofile", "loadfile"] {
            let loaded = load(&format!("return {{ gone = {name} == nil }}")).unwrap();
            assert_eq!(loaded.config.to_string(), "{ gone = true }", "{name}");
        }
        for name in ["execute", "exit", "remove", "rename"] {
            let loaded = load(&format!("return {{ gone = os.{name} == nil }}")).unwrap();
            assert_eq!(loaded.config.to_string(), "{ gone = true }", "os.{name}");
        }
        // Binary chunks can crash the interpreter, so load only takes text.
        let loaded = load("return { f = load(string.char(27) .. 'Lua') == nil }").unwrap();
        assert_eq!(loaded.config.to_string(), "{ f = true }");
    }

    #[test]
    fn the_module_says_where_it_runs() {
        assert_eq!(
            config("return { a = tectr.os, b = tectr.hostname, c = require('tectr') == tectr }"),
            "{ a = \"macos\", b = \"studio\", c = true }"
        );
    }

    #[test]
    fn modules_come_from_the_config_folder_only() {
        let folder = tempfile::tempdir().unwrap();
        write(folder.path(), "colors.lua", "return { accent = '#ff0000' }");
        write(folder.path(), "themes/init.lua", "return { name = 'mine' }");
        write(folder.path(), "loop.lua", "return require('loop')");
        let path = write(
            folder.path(),
            "test.lua",
            "local c = require('colors') local t = require('themes') \
             return { a = c.accent, b = t.name, same = require('colors') == c }",
        );
        let loaded = Script::load(&path, &host(), &API).unwrap();
        assert_eq!(
            loaded.config.to_string(),
            "{ a = \"#ff0000\", b = \"mine\", same = true }"
        );
        for (name, expected) in [
            ("../etc/passwd", "isn't a module name"),
            ("/etc/passwd", "isn't a module name"),
            ("missing", "there's no module \"missing\""),
            ("loop", "requires itself"),
        ] {
            let path = write(
                folder.path(),
                "test.lua",
                &format!("return require('{name}')"),
            );
            let error = Script::load(&path, &host(), &API).unwrap_err();
            assert!(error.contains(expected), "{name}: {error}");
        }
    }

    #[test]
    fn handlers_run_with_the_context_and_listen_only_to_known_events() {
        let loaded = load(
            "tectr.on('focus', function(ctx) tectr.notify('in ' .. ctx.workspace.name) end)
             tectr.on('focus', function() error('nope') end)
             return {}",
        )
        .unwrap();
        assert_eq!(loaded.script.events(), ["focus"]);
        let context = serde_json::json!({ "workspace": { "name": "tectr" } });
        let (effects, problems) = loaded.script.event("focus", &context);
        assert_eq!(effects.notices, ["in tectr"]);
        assert_eq!(problems, ["A handler for focus failed: test.lua:2: nope"]);
        let (effects, problems) = loaded.script.event("window", &serde_json::json!({}));
        assert!(effects.notices.is_empty() && problems.is_empty());

        for (text, expected) in [
            (
                "tectr.on('blur', function() end)",
                "test.lua:1: there's no event called \"blur\". There are: focus, window",
            ),
            (
                "tectr.on('focus', 5)",
                "test.lua:1: tectr.on needs a function",
            ),
        ] {
            let error = load(text).unwrap_err();
            assert!(error.starts_with(expected), "{text}: {error}");
        }
    }

    #[test]
    fn a_handler_that_never_ends_is_stopped_and_the_next_still_runs() {
        let loaded = load(
            "tectr.on('focus', function() while true do end end)
             tectr.on('focus', function() tectr.notify('after') end)",
        )
        .unwrap();
        let (effects, problems) = loaded.script.event("focus", &serde_json::json!({}));
        assert!(problems[0].contains("took too long"), "{problems:?}");
        assert_eq!(effects.notices, ["after"]);
    }

    #[test]
    fn merging_replaces_lists_and_merges_tables() {
        assert_eq!(
            config(
                "return tectr.merge({ a = { b = 1, c = 2 }, l = { 1, 2 } }, { a = { c = 3 }, l = { 9 } })"
            ),
            "{ a = { b = 1, c = 3 }, l = [9] }"
        );
    }
}
