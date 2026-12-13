//! The desktop app's config, `client.lua`. It's Lua, so it can compute what it sets, share one
//! file between machines, and run code when things happen in the app. The app never writes
//! it: people and agents edit it, and changes apply when it's saved.
//!
//! The file returns only what differs from the defaults, which live in code. `client.d.lua`
//! next to it is written on launch and describes every setting and the `tectr` module, for
//! editors and for reading. Handlers the config registers can put settings on top of it while
//! the app runs, as named overrides that last until the file is read again.

mod appearance;
mod background;
mod client;
mod keybinds;
mod reference;

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::Serialize;
use toml_edit::{InlineTable, Table, Value as TomlValue};

pub use appearance::{Appearance, Scheme, Value};
pub use background::{Background, Layer, Paint, Stop};
pub use client::EVENTS;
pub use keybinds::{Binding, GROUPS, Group, ResolvedAction};

const KEYBINDS: &str = "keybinds";
/// The reference next to the config.
pub const REFERENCE: &str = "client.d.lua";

const STARTER: &str = "\
-- tectr desktop config. Changes apply as soon as this file is saved.
--
-- Only set what differs from the defaults. Every setting, its default and the tectr module
-- are in client.d.lua, next to this file, which editors with the Lua language server read for
-- completion and checks.

---@type tectr.ClientConfig
return {
}
";

const LUARC: &str = "{\n  \"runtime.version\": \"Lua 5.4\"\n}\n";

/// The most handler problems kept at once. A handler that fails on every focus change would
/// otherwise fill the list.
const MAX_HANDLER_PROBLEMS: usize = 10;

/// What the UI needs to run with the config.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Settings {
    pub path: PathBuf,
    pub appearance: Appearance,
    pub keybinds: Vec<ResolvedAction>,
    pub sequence_timeout_ms: u32,
    /// The keys `tectr.bind` took. A key's position is what `Store::key` runs.
    pub binds: Vec<String>,
    /// The events the config has handlers for, so the app only sends those.
    pub events: Vec<String>,
    /// Written to be shown as is: what's wrong with the config, and what's done instead.
    pub problems: Vec<String>,
}

/// What a handler or a bound key did.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Outcome {
    /// The settings, when what the handler did changed them.
    pub settings: Option<Settings>,
    /// Global actions to run, in order.
    pub actions: Vec<String>,
    /// Toasts to show.
    pub notices: Vec<String>,
}

#[derive(Debug, Clone, Default)]
struct Values {
    appearance: appearance::Values,
    keybinds: HashMap<&'static str, Vec<keybinds::Binding>>,
    sequence_timeout_ms: Option<u32>,
}

fn parse_table(table: &Table, problems: &mut Vec<String>) -> Values {
    let mut values = Values::default();
    let sections = appearance::sections();
    for (name, item) in table.iter() {
        if name == KEYBINDS {
            values.keybinds = keybinds::parse(item, problems);
            values.sequence_timeout_ms = keybinds::parse_timeout(item, problems);
        } else if !sections.contains(&name) {
            problems.push(format!("{name} isn't a known setting, so it's ignored"));
        }
    }
    values.appearance = appearance::parse(table, problems);
    values
}

/// Puts `from` on top of `into`: tables merge, and anything else replaces what was there.
fn merge(into: &mut InlineTable, from: &InlineTable) {
    for (key, value) in from.iter() {
        match (into.get_mut(key), value) {
            (Some(TomlValue::InlineTable(inner)), TomlValue::InlineTable(over)) => {
                merge(inner, over);
            }
            _ => {
                into.insert(key, value.clone());
            }
        }
    }
}

/// Writes a file only when it would change, so its folder isn't touched for nothing.
fn write_if_changed(path: &Path, contents: &str) -> Result<(), String> {
    if fs::read_to_string(path).ok().as_deref() == Some(contents) {
        return Ok(());
    }
    fs::write(path, contents).map_err(|error| format!("Couldn't write {}: {error}", path.display()))
}

/// The config file, the script it ran as, and what's in effect.
#[derive(Debug)]
pub struct Store {
    path: PathBuf,
    host: lua::Host,
    /// The last version that ran. A file that doesn't run changes nothing, so a typo can't
    /// take the keyboard away or forget the handlers.
    script: Option<lua::Script>,
    base: InlineTable,
    /// Overrides from handlers, by name, the ones set first at the bottom.
    layers: Vec<(String, InlineTable)>,
    values: Values,
    /// What's wrong with the file, from the last read.
    problems: Vec<String>,
    /// Handlers that failed since the last read.
    handler_problems: Vec<String>,
    /// Problems that come from this run rather than the file.
    notices: Vec<String>,
    /// Toasts the config asked for while it loaded, until the app shows them.
    toasts: Vec<String>,
}

impl Store {
    /// Reads the config, creating it and the reference next to it if needed. Failing to
    /// create either is reported in `problems`, and the app still runs on defaults.
    pub fn open(path: PathBuf) -> Self {
        let mut store = Self {
            path,
            host: lua::Host::current(),
            script: None,
            base: InlineTable::new(),
            layers: Vec::new(),
            values: Values::default(),
            problems: Vec::new(),
            handler_problems: Vec::new(),
            notices: Vec::new(),
            toasts: Vec::new(),
        };
        if let Err(problem) = store.prepare_folder() {
            store.notices.push(problem);
        }
        store.reload();
        store
    }

    fn prepare_folder(&self) -> Result<(), String> {
        let folder = self.folder();
        fs::create_dir_all(folder)
            .map_err(|error| format!("Couldn't create {}: {error}", folder.display()))?;
        if !self.path.exists() {
            fs::write(&self.path, STARTER)
                .map_err(|error| format!("Couldn't create {}: {error}", self.path.display()))?;
        }
        write_if_changed(&folder.join(REFERENCE), &reference::reference())?;
        // Only when there's none: it's the editor's settings, which people change.
        let luarc = folder.join(".luarc.json");
        if !luarc.exists() {
            fs::write(&luarc, LUARC)
                .map_err(|error| format!("Couldn't write {}: {error}", luarc.display()))?;
        }
        Ok(())
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Where the config and the modules it requires are.
    pub fn folder(&self) -> &Path {
        self.path.parent().unwrap_or(Path::new("."))
    }

    /// Whether a change to this file can change the config: the config, or a module it may
    /// require. References are written by tectr, never read, and the daemon's config is its own.
    pub fn is_config_file(&self, path: &Path) -> bool {
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            return false;
        };
        name.ends_with(".lua") && !name.ends_with(".d.lua") && name != "daemon.lua"
    }

    /// Reports something that isn't about the file, such as changes not being watched.
    pub fn add_notice(&mut self, notice: String) {
        self.notices.push(notice);
    }

    /// Toasts the config asked for as it loaded, which are only shown once.
    pub fn take_toasts(&mut self) -> Vec<String> {
        std::mem::take(&mut self.toasts)
    }

    /// Runs the file again. Returns whether anything the UI shows has changed.
    pub fn reload(&mut self) -> bool {
        let before = self.settings();
        if !self.path.exists() {
            // Deleting the file is a fine way to go back to the defaults.
            self.script = None;
            self.base = InlineTable::new();
            self.layers.clear();
            self.problems.clear();
        } else {
            match lua::Script::load(&self.path, &self.host, &client::API) {
                Ok(loaded) => {
                    self.script = Some(loaded.script);
                    self.base = loaded.config;
                    self.layers.clear();
                    self.problems.clear();
                    self.apply_layers(loaded.effects.layers);
                    self.toasts.extend(loaded.effects.notices);
                }
                Err(problem) => {
                    let still = if self.script.is_some() {
                        "the last config that ran is still in use"
                    } else {
                        "the defaults are in use"
                    };
                    self.problems = vec![format!("{problem}. Until it runs, {still}.")];
                    self.recompute();
                    return before != self.settings();
                }
            }
        }
        self.handler_problems.clear();
        self.recompute();
        before != self.settings()
    }

    /// Works out what's in effect from the file and the overrides on top of it.
    fn recompute(&mut self) {
        let mut merged = self.base.clone();
        for (_, layer) in &self.layers {
            merge(&mut merged, layer);
        }
        // A load error is the only problem kept: everything else comes from reading again.
        self.problems
            .retain(|problem| problem.contains("Until it runs"));
        let mut problems = Vec::new();
        self.values = parse_table(&merged.into_table(), &mut problems);
        self.problems.extend(problems);
    }

    fn apply_layers(&mut self, changes: Vec<(String, Option<InlineTable>)>) -> bool {
        let changed = !changes.is_empty();
        for (name, layer) in changes {
            let at = self.layers.iter().position(|(other, _)| *other == name);
            match (at, layer) {
                (Some(at), Some(layer)) => self.layers[at].1 = layer,
                (None, Some(layer)) => self.layers.push((name, layer)),
                (Some(at), None) => {
                    self.layers.remove(at);
                }
                (None, None) => {}
            }
        }
        changed
    }

    fn finish(&mut self, (effects, problems): (lua::Effects, Vec<String>)) -> Outcome {
        let before = self.settings();
        for problem in problems {
            if !self.handler_problems.contains(&problem) {
                self.handler_problems.push(problem);
            }
        }
        let overflow = self
            .handler_problems
            .len()
            .saturating_sub(MAX_HANDLER_PROBLEMS);
        self.handler_problems.drain(..overflow);
        if self.apply_layers(effects.layers) {
            self.recompute();
        }
        let after = self.settings();
        Outcome {
            settings: (after != before).then_some(after),
            actions: effects.actions,
            notices: effects.notices,
        }
    }

    /// Runs the config's handlers for an event, with what it's about.
    pub fn event(&mut self, event: &str, context: &serde_json::Value) -> Outcome {
        let Some(script) = &self.script else {
            return Outcome::default();
        };
        let result = script.event(event, context);
        self.finish(result)
    }

    /// Runs what the config bound to the key at this position in `Settings::binds`.
    pub fn key(&mut self, index: usize, context: &serde_json::Value) -> Outcome {
        let Some(script) = &self.script else {
            return Outcome::default();
        };
        let result = script.key(index, context);
        self.finish(result)
    }

    pub fn settings(&self) -> Settings {
        let keybinds = keybinds::resolve(&self.values.keybinds);
        let binds = self
            .script
            .as_ref()
            .map(lua::Script::binds)
            .unwrap_or_default();
        let mut problems = self.notices.clone();
        problems.extend(self.problems.iter().cloned());
        problems.extend(self.handler_problems.iter().cloned());
        problems.extend(keybinds::warnings(&keybinds));
        problems.extend(keybinds::bind_warnings(&keybinds, &binds));
        Settings {
            path: self.path.clone(),
            appearance: self.values.appearance.resolve(),
            keybinds,
            sequence_timeout_ms: self
                .values
                .sequence_timeout_ms
                .unwrap_or(keybinds::DEFAULT_SEQUENCE_TIMEOUT_MS),
            binds,
            events: self
                .script
                .as_ref()
                .map(lua::Script::events)
                .unwrap_or_default(),
            problems,
        }
    }

    /// The command that opens the config, or empty for the system's way.
    pub fn editor(&self) -> String {
        self.values
            .appearance
            .text("general.editor")
            .trim()
            .to_owned()
    }

    /// The mode in effect, or None when it follows the system.
    pub fn forced_scheme(&self) -> Option<Scheme> {
        self.values.appearance.forced_scheme()
    }

    /// The color behind the window in this scheme, as red, green and blue.
    pub fn window_color(&self, scheme: Scheme) -> [u8; 3] {
        self.values.appearance.window_color(scheme)
    }

    /// A theme's scheme and the color behind the window with it, if there's such a theme.
    pub fn theme_window(&self, id: &str) -> Option<(Scheme, [u8; 3])> {
        self.values.appearance.theme_window(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn store_with(contents: &str) -> (tempfile::TempDir, Store) {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("nested").join("client.lua");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, contents).unwrap();
        let store = Store::open(path);
        (folder, store)
    }

    fn action(store: &Store, id: &str) -> ResolvedAction {
        store
            .settings()
            .keybinds
            .into_iter()
            .find(|action| action.id == id)
            .unwrap()
    }

    fn keys(store: &Store, id: &str) -> Vec<String> {
        action(store, id)
            .bindings
            .into_iter()
            .map(|binding| binding.key)
            .collect()
    }

    fn value(store: &Store, id: &str) -> Value {
        store
            .settings()
            .appearance
            .fields
            .into_iter()
            .find(|field| field.id == id)
            .unwrap()
            .value
    }

    #[test]
    fn creates_the_file_and_a_reference_next_to_it() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("tectr").join("client.lua");
        let store = Store::open(path.clone());
        assert_eq!(store.settings().problems, Vec::<String>::new());
        assert_eq!(fs::read_to_string(&path).unwrap(), STARTER);
        let reference = fs::read_to_string(path.with_file_name(REFERENCE)).unwrap();
        assert!(reference.starts_with("---@meta"));
        assert_eq!(
            fs::read_to_string(path.with_file_name(".luarc.json")).unwrap(),
            LUARC
        );
        // The editor's settings are left alone once they're there.
        fs::write(path.with_file_name(".luarc.json"), "{}").unwrap();
        Store::open(path.clone());
        assert_eq!(
            fs::read_to_string(path.with_file_name(".luarc.json")).unwrap(),
            "{}"
        );
    }

    #[test]
    fn changing_nav_moves_everything_that_follows_it() {
        let (_folder, store) = store_with("return { keybinds = { nav = { down = 'n' } } }");
        for id in ["sidebar.down", "pane.down", "rows.down"] {
            assert_eq!(keys(&store, id), ["n"], "{id}");
        }
        // Typing searches lists, so they follow their own default instead.
        assert!(!keys(&store, "picker.down").contains(&"n".to_owned()));
    }

    #[test]
    fn lists_you_type_in_follow_their_own_nav_keys() {
        let (_folder, store) = store_with("");
        assert!(keys(&store, "picker.down").contains(&"down".to_owned()));
        assert_eq!(
            keys(&store, "picker.up").contains(&"ctrl+k".to_owned()),
            cfg!(target_os = "macos")
        );
        assert!(action(&store, "picker.down").bindings[0].repeat);

        let (_folder, store) =
            store_with("return { keybinds = { nav = { input_down = 'alt+j' } } }");
        assert_eq!(keys(&store, "picker.down"), ["alt+j"]);
        assert_eq!(keys(&store, "sheet.down"), ["alt+j"]);
        assert_ne!(keys(&store, "sidebar.down"), ["alt+j"]);

        let (_folder, store) = store_with(
            "return { keybinds = { nav = { input_down = 'alt+j' }, picker = { down = 'alt+p' } } }",
        );
        assert_eq!(keys(&store, "picker.down"), ["alt+p"]);
    }

    #[test]
    fn pickers_leave_every_letter_for_their_search() {
        let (_folder, store) = store_with("");
        for id in ["picker.up", "picker.down"] {
            let keys = keys(&store, id);
            assert!(
                keys.iter().all(|key| key.contains('+') || key.len() > 1),
                "{id}: {keys:?}"
            );
        }
    }

    #[test]
    fn sequences_are_read_like_any_other_key() {
        let (_folder, store) =
            store_with("return { keybinds = { nav = { first = 'g  g', last = 'G' } } }");
        assert_eq!(keys(&store, "sidebar.first"), ["g g"]);
        assert_eq!(keys(&store, "pane.last"), ["shift+g"]);
        assert_eq!(store.settings().problems, Vec::<String>::new());
    }

    #[test]
    fn the_sequence_timeout_can_be_set() {
        let (_folder, store) = store_with("");
        assert_eq!(store.settings().sequence_timeout_ms, 1000);
        let (_folder, store) = store_with("return { keybinds = { sequence_timeout_ms = 400 } }");
        assert_eq!(store.settings().sequence_timeout_ms, 400);
        assert_eq!(store.settings().problems, Vec::<String>::new());
        let (_folder, store) = store_with("return { keybinds = { sequence_timeout_ms = 5 } }");
        assert_eq!(store.settings().sequence_timeout_ms, 1000);
        assert!(store.settings().problems[0].contains("sequence_timeout_ms"));
    }

    #[test]
    fn a_key_that_starts_a_sequence_is_flagged() {
        let (_folder, store) = store_with("return { keybinds = { pane = { up = 'g' } } }");
        let problems = store.settings().problems.join("\n");
        assert!(
            problems.contains("g on pane.up starts g g on pane.first"),
            "{problems}"
        );
    }

    #[test]
    fn a_typing_sequence_in_a_text_box_is_flagged() {
        let (_folder, store) = store_with(
            "return { keybinds = { composer = { blur = 'j k', send = 'ctrl+x ctrl+s' } } }",
        );
        let problems = store.settings().problems.join("\n");
        assert!(
            problems.contains("j k on composer.blur never fires"),
            "{problems}"
        );
        assert!(!problems.contains("composer.send"), "{problems}");
    }

    #[test]
    fn one_function_can_leave_nav_alone() {
        let (_folder, store) = store_with(
            "return { keybinds = { nav = { down = 'n' }, sidebar = { down = { 's', 'down' } } } }",
        );
        assert_eq!(keys(&store, "sidebar.down"), ["s", "down"]);
        assert_eq!(keys(&store, "pane.down"), ["n"]);
    }

    #[test]
    fn inherited_keys_repeat_like_nav_and_a_key_can_say_otherwise() {
        let (_folder, store) = store_with(
            "return { keybinds = {
               permission = { option_1 = { key = 'y', hold_ms = 500 } },
               pane = { down = { key = 'j', ['repeat'] = false } },
             } }",
        );
        assert!(action(&store, "sidebar.down").bindings[0].repeat);
        assert_eq!(
            action(&store, "permission.option_1").bindings,
            [Binding {
                key: "y".to_owned(),
                hold_ms: 500,
                repeat: false
            }]
        );
        assert!(!action(&store, "pane.down").bindings[0].repeat);
    }

    #[test]
    fn an_empty_table_unbinds() {
        let (_folder, store) =
            store_with("return { keybinds = { permission = { option_2 = {} } } }");
        assert!(keys(&store, "permission.option_2").is_empty());
        assert_eq!(store.settings().problems, Vec::<String>::new());
    }

    #[test]
    fn a_bad_entry_falls_back_and_says_so() {
        let (_folder, store) = store_with(
            "return {
               keybinds = {
                 global = { new_tab = 'hyper+k', close_tab = 'mod+y',
                            interrupt = { key = 'x', hold_ms = 99999 }, missing = 'x' },
                 nope = { x = 'y' },
               },
               other = { x = 1 },
             }",
        );
        assert_eq!(keys(&store, "global.new_tab"), ["mod+t"]);
        assert_eq!(keys(&store, "global.close_tab"), ["mod+y"]);
        let interrupt = keys(&store, "global.interrupt");
        assert!(
            !interrupt.is_empty() && !interrupt.contains(&"x".to_owned()),
            "{interrupt:?}"
        );
        let problems = store.settings().problems.join("\n");
        for expected in [
            "hyper",
            "hold_ms",
            "global.missing",
            "keybinds.nope",
            "other",
        ] {
            assert!(problems.contains(expected), "{expected} in:\n{problems}");
        }
    }

    #[test]
    fn a_file_that_does_not_run_keeps_the_last_good_config_and_its_handlers() {
        let (_folder, mut store) = store_with(
            "tectr.on('focus', function() tectr.notify('still here') end)
             return { keybinds = { global = { new_tab = 'mod+y' } } }",
        );
        fs::write(store.path(), "return { keybinds = ").unwrap();
        assert!(store.reload());
        assert_eq!(keys(&store, "global.new_tab"), ["mod+y"]);
        let problems = store.settings().problems;
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(
            problems[0].starts_with("client.lua:1:")
                && problems[0].contains("last config that ran"),
            "{problems:?}"
        );
        assert_eq!(store.event("focus", &json!({})).notices, ["still here"]);

        // Fixing it clears the problem.
        fs::write(store.path(), "return {}").unwrap();
        assert!(store.reload());
        assert_eq!(store.settings().problems, Vec::<String>::new());
        assert_eq!(keys(&store, "global.new_tab"), ["mod+t"]);
    }

    #[test]
    fn a_first_file_that_does_not_run_uses_the_defaults() {
        let (_folder, store) = store_with("error('first')");
        assert_eq!(keys(&store, "global.new_tab"), ["mod+t"]);
        assert!(store.settings().problems[0].contains("the defaults are in use"));
    }

    #[test]
    fn deleting_the_file_goes_back_to_the_defaults() {
        let (_folder, mut store) =
            store_with("return { keybinds = { global = { new_tab = 'mod+y' } } }");
        fs::remove_file(store.path()).unwrap();
        assert!(store.reload());
        assert_eq!(keys(&store, "global.new_tab"), ["mod+t"]);
        assert!(!store.reload());
    }

    #[test]
    fn conflicts_are_reported_only_where_the_keys_are_live_together() {
        let (_folder, store) = store_with(
            "return { keybinds = { global = { new_tab = 'mod+y', close_tab = 'mod+y' }, pane = { up = '1' } } }",
        );
        let problems = store.settings().problems.join("\n");
        assert!(
            problems.contains("global.new_tab and global.close_tab"),
            "{problems}"
        );
        // pane.up shares 1 with permission.option_1, and both are live at once.
        assert!(problems.contains("permission.option_1"), "{problems}");
        // new_tab.agent and sidebar.add share A by default, but they're never live at once.
        assert!(!problems.contains("new_tab.agent"), "{problems}");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn keys_the_macos_menu_takes_are_flagged() {
        let (_folder, store) =
            store_with("return { keybinds = { global = { new_tab = 'cmd+q' } } }");
        let problems = store.settings().problems.join("\n");
        assert!(problems.contains("cmd+q on global.new_tab"), "{problems}");
    }

    #[test]
    fn appearance_reads_from_the_returned_table() {
        let (_folder, store) = store_with(
            "local size = tectr.hostname ~= '' and 14 or 20
             return {
               appearance = {
                 mode = 'dark', dark_theme = 'nord',
                 text = { size = size },
                 code = { line_height = 1.6, ligatures = false, family = 'JetBrains Mono' },
               },
               vim = { enabled = true },
               conversation = { images = { transcript = false } },
             }",
        );
        assert_eq!(store.settings().problems, Vec::<String>::new());
        assert_eq!(value(&store, "appearance.text.size"), Value::Number(14.0));
        assert_eq!(
            value(&store, "appearance.code.line_height"),
            Value::Number(1.6)
        );
        assert_eq!(
            value(&store, "appearance.code.ligatures"),
            Value::Flag(false)
        );
        assert_eq!(value(&store, "vim.enabled"), Value::Flag(true));
        assert_eq!(store.forced_scheme(), Some(Scheme::Dark));
        assert_eq!(store.window_color(Scheme::Dark), [0x27, 0x2c, 0x36]);
    }

    #[test]
    fn a_theme_of_your_own_can_be_chosen() {
        let (_folder, store) = store_with(
            "return { appearance = {
               dark_theme = 'mine',
               themes = { mine = { extends = 'nord', ['surface.base'] = '#000000' } },
             } }",
        );
        assert_eq!(store.settings().problems, Vec::<String>::new());
        assert_eq!(store.window_color(Scheme::Dark), [0, 0, 0]);
    }

    #[test]
    fn handlers_put_overrides_on_top_and_take_them_away() {
        let (_folder, mut store) = store_with(
            "tectr.on('focus', function(ctx)
               if ctx.workspace and ctx.workspace.name == 'work' then
                 tectr.override('workspace', { appearance = { dark_theme = 'nord', layout = { sidebar_side = 'right' } } })
               else
                 tectr.override('workspace', nil)
               end
             end)
             tectr.on('scheme', function(ctx)
               tectr.override('scheme', { appearance = { layout = { sidebar_side = ctx.scheme == 'dark' and 'left' or 'right' } } })
             end)
             return { appearance = { mode = 'dark' } }",
        );
        assert_eq!(store.settings().events, ["scheme", "focus"]);

        let outcome = store.event("focus", &json!({ "workspace": { "name": "work" } }));
        let settings = outcome.settings.expect("the theme changed");
        assert_eq!(settings.problems, Vec::<String>::new());
        assert_eq!(store.window_color(Scheme::Dark), [0x27, 0x2c, 0x36]);
        assert_eq!(
            value(&store, "appearance.layout.sidebar_side"),
            Value::Text("right".to_owned())
        );

        // The same again changes nothing, so nothing is sent.
        let outcome = store.event("focus", &json!({ "workspace": { "name": "work" } }));
        assert_eq!(outcome.settings, None);

        // A later override goes on top of an earlier one, merging into it.
        store.event("scheme", &json!({ "scheme": "dark" }));
        assert_eq!(
            value(&store, "appearance.layout.sidebar_side"),
            Value::Text("left".to_owned())
        );
        assert_eq!(store.window_color(Scheme::Dark), [0x27, 0x2c, 0x36]);

        store.event("focus", &json!({ "workspace": { "name": "home" } }));
        assert_ne!(store.window_color(Scheme::Dark), [0x27, 0x2c, 0x36]);

        // Reading the file again starts from what it says.
        store.event("focus", &json!({ "workspace": { "name": "work" } }));
        store.reload();
        assert_ne!(store.window_color(Scheme::Dark), [0x27, 0x2c, 0x36]);
    }

    #[test]
    fn a_bad_override_is_reported_like_a_bad_file() {
        let (_folder, mut store) = store_with(
            "tectr.on('window', function() tectr.override('x', { appearance = { mode = 'dusk' } }) end)",
        );
        let outcome = store.event("window", &json!({ "focused": true }));
        let problems = outcome.settings.unwrap().problems.join("\n");
        assert!(
            problems.contains("appearance.mode has to be one of"),
            "{problems}"
        );
    }

    #[test]
    fn a_failing_handler_is_listed_once_until_the_file_is_read_again() {
        let (_folder, mut store) = store_with("tectr.on('window', function() error('broken') end)");
        let first = store.event("window", &json!({}));
        assert_eq!(
            first.settings.unwrap().problems,
            ["A handler for window failed: client.lua:1: broken"]
        );
        assert_eq!(store.event("window", &json!({})).settings, None);
        store.reload();
        assert_eq!(store.settings().problems, Vec::<String>::new());
    }

    #[test]
    fn bound_keys_run_and_ask_for_actions() {
        let (_folder, mut store) = store_with(
            "tectr.bind('mod+shift+n', function() tectr.act('global.new_tab') tectr.notify('new') end)",
        );
        assert_eq!(store.settings().binds, ["mod+shift+n"]);
        let outcome = store.key(0, &json!({}));
        assert_eq!(outcome.actions, ["global.new_tab"]);
        assert_eq!(outcome.notices, ["new"]);
        assert_eq!(outcome.settings, None);
    }

    #[test]
    fn a_bound_key_that_takes_an_actions_key_is_flagged() {
        let (_folder, store) = store_with("tectr.bind('mod+t', function() end)");
        let problems = store.settings().problems.join("\n");
        assert!(
            problems.contains("mod+t from tectr.bind is also on global.new_tab"),
            "{problems}"
        );
    }

    #[test]
    fn toasts_from_loading_are_shown_once() {
        let (_folder, mut store) = store_with("tectr.notify('hello') return {}");
        assert_eq!(store.take_toasts(), ["hello"]);
        assert!(store.take_toasts().is_empty());
    }

    #[test]
    fn modules_next_to_the_config_are_config_files() {
        let (_folder, store) = store_with("");
        let folder = store.folder().to_owned();
        assert!(store.is_config_file(&folder.join("client.lua")));
        assert!(store.is_config_file(&folder.join("themes").join("dark.lua")));
        assert!(!store.is_config_file(&folder.join(REFERENCE)));
        assert!(!store.is_config_file(&folder.join("dsk.toml")));
        assert!(!store.is_config_file(&folder.join("daemon.lua")));
        assert!(!store.is_config_file(&folder.join("daemon.d.lua")));
    }

    #[test]
    fn the_readme_examples_run_without_problems() {
        let readme = include_str!("../../../README.md");
        let blocks: Vec<&str> = readme
            .split("```lua\n")
            .skip(1)
            .filter_map(|block| block.split("\n```").next())
            .collect();
        // The client's config and its handlers come first, then the daemon's.
        let [config, handlers, _daemon] = blocks.as_slice() else {
            panic!(
                "the README has client.lua, its handlers and daemon.lua, in that order: {blocks:?}"
            );
        };
        let (_folder, mut store) = store_with(&format!("{handlers}\n{config}"));
        assert_eq!(store.settings().problems, Vec::<String>::new());
        assert_eq!(store.settings().events, ["focus", "session"]);
        assert_eq!(store.settings().appearance.background.layers.len(), 2);
        let outcome = store.event("focus", &json!({ "workspace": { "name": "client" } }));
        assert_eq!(outcome.settings.unwrap().problems, Vec::<String>::new());
        assert_eq!(store.key(0, &json!({})).actions, ["global.new_tab"]);
    }

    #[test]
    fn requires_and_conditions_make_one_config_serve_several_machines() {
        let (_folder, store) = store_with("");
        fs::write(
            store.folder().join("shared.lua"),
            "return { vim = { enabled = true } }",
        )
        .unwrap();
        fs::write(
            store.path(),
            "local shared = require('shared')
             return tectr.merge(shared, tectr.os == 'nothing' and { vim = { enabled = false } } or {})",
        )
        .unwrap();
        let mut store = store;
        store.reload();
        assert_eq!(value(&store, "vim.enabled"), Value::Flag(true));
    }
}
