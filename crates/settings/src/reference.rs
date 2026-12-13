//! `client.d.lua`, written next to the config on launch: every setting with its default, and
//! the `tectr` module, as Lua language server annotations. Editors read it for completion
//! and checks, and people and agents read it to find out what there is. It's written from
//! the same tables the config is checked against, so it can't drift from them.

use std::collections::BTreeMap;
use std::fmt::Write;

use crate::appearance::{DefaultValue, FIELDS, Field, Kind, TOKENS, builtin_ids};
use crate::client::EVENTS;
use crate::keybinds::{
    ACTIONS, Action, DEFAULT_SEQUENCE_TIMEOUT_MS, GROUPS, MAX_HOLD_MS, SEQUENCE_TIMEOUT_KEY, find,
};

const HEADER: &str = r##"---@meta
-- What tectr's desktop config, client.lua, can set, and the tectr module it runs with. The
-- app rewrites this file on launch, so don't edit it: client.lua, next to it, is yours.
-- daemon.lua, for this machine's daemon, is described in daemon.d.lua.
--
-- client.lua returns a table with only what differs from the defaults:
--
--   ---@type tectr.ClientConfig
--   return {
--     appearance = { dark_theme = "vague", text = { size = 16 } },
--     vim = { enabled = true },
--   }
--
-- It's read again whenever it or a module it requires is saved. A file that doesn't run keeps
-- the last good config, and a bad setting keeps its default. The app lists both.
--
-- It runs in Lua 5.4 without io, package, debug or os.execute: require loads modules from
-- the same folder, as in require("themes") for themes.lua. A run that takes longer than two
-- seconds, or a handler that takes longer than a quarter of a second, is stopped.
"##;

const MODULE: &str = r##"
--- client.lua: runs `handler` whenever `event` happens in the app, with what it's about.
--- Handlers run after the config has loaded, so they can use tectr.act, tectr.notify and
--- tectr.override.
---
--- - scheme: the app changed between dark and light, and once at launch.
--- - focus: what's shown changed: another topic, tab, workspace or device. Once at launch.
--- - session: an agent's status changed, in any topic.
--- - window: the window gained or lost focus.
---@overload fun(event: "scheme", handler: fun(ctx: tectr.client.SchemeContext))
---@overload fun(event: "focus", handler: fun(ctx: tectr.client.FocusContext))
---@overload fun(event: "session", handler: fun(ctx: tectr.client.SessionContext))
---@overload fun(event: "window", handler: fun(ctx: tectr.client.WindowContext))
---@param event EVENTS
---@param handler fun(ctx: table)
function tectr.on(event, handler) end

--- client.lua: runs `run` when `key` is pressed, anywhere a global key works, in front of the app's own
--- keys. Keys are written as in keybinds, like "mod+shift+k" or "g w".
---@param key string
---@param run fun(ctx: tectr.client.FocusContext)
function tectr.bind(key, run) end

--- client.lua: runs one of the app's global actions, like "global.new_tab" or "global.next_topic". Only
--- in a handler.
---@param action tectr.client.GlobalAction
function tectr.act(action) end

--- client.lua: shows a toast.
---@param text string
function tectr.notify(text) end

--- client.lua: puts settings on top of the config under a name, and takes them away with nil. Setting a
--- name again replaces what it had. Later names go on top of earlier ones. Overrides last
--- until the config is read again.
---@param name string
---@param settings tectr.ClientConfig|nil
function tectr.override(name, settings) end

--- A color with some of it see-through: 0 is invisible and 1 as it is.
---@param color tectr.Color
---@param alpha number
---@return tectr.Color
function tectr.alpha(color, alpha) end

--- Two colors mixed: 0 is all of `from` and 1 all of `to`.
---@param from tectr.Color
---@param to tectr.Color
---@param amount number
---@return tectr.Color
function tectr.mix(from, to, amount) end

--- Where a gradient reaches a color, from 0 at its start to 1 at its end.
---@param color tectr.Color
---@param at number
---@return tectr.Stop
function tectr.stop(color, at) end

---@param layer tectr.LinearSpec
---@return tectr.Layer
function tectr.linear(layer) end

---@param layer tectr.RadialSpec
---@return tectr.Layer
function tectr.radial(layer) end

---@param layer tectr.ConicSpec
---@return tectr.Layer
function tectr.conic(layer) end

---@param color tectr.Color
---@return tectr.Layer
function tectr.solid(color) end

---@class tectr.client.SchemeContext
---@field scheme "dark"|"light"

---@alias tectr.client.Status "working"|"waiting"|"failed"|"done"|"read"|"idle"|"stale"

---@class tectr.client.Tab
---@field id string
---@field kind "agent"|"terminal"|"diff"|"task"|"new"
---@field title string
---@field status? tectr.client.Status For an agent's tab.

---@class tectr.client.FocusContext
---@field view? "topic"|"workspace"|"device"|"new_topic"|"clone" Nil while nothing is shown.
---@field device? tectr.Device
---@field workspace? tectr.Workspace
---@field topic? tectr.Topic
---@field tab? tectr.client.Tab

---@class tectr.client.Session
---@field id string
---@field title string
---@field status tectr.client.Status

---@class tectr.client.SessionContext
---@field device tectr.Device
---@field workspace tectr.Workspace
---@field topic tectr.Topic
---@field session tectr.client.Session
---@field previous tectr.client.Status

---@class tectr.client.WindowContext
---@field focused boolean
"##;

const COLORS: &str = r##"
--- A color: a theme's color by name, which follows the theme that's showing, or written out
--- as "#rrggbb" or "#rrggbbaa". tectr.alpha and tectr.mix make new ones from these.
---
--- Theme colors: TOKENS
---@alias tectr.Color string|{ color: tectr.Color, alpha: number }|{ mix: tectr.Color[], amount?: number }

--- Where a gradient reaches a color. A plain color works too, and stops without `at` spread
--- out evenly.
---@alias tectr.Stop tectr.Color|{ color: tectr.Color, at?: number }

---@class tectr.LinearSpec
---@field angle? number Degrees, clockwise from pointing up. Default: 180, top to bottom.
---@field stops tectr.Stop[] At least two, in order.

---@class tectr.RadialSpec
---@field shape? "ellipse"|"circle" Default: "ellipse".
---@field size? "farthest-corner"|"farthest-side"|"closest-corner"|"closest-side" How far it reaches. Default: "farthest-corner".
---@field x? number Its center, from 0 at the left to 1 at the right. Default: 0.5.
---@field y? number Its center, from 0 at the top to 1 at the bottom. Default: 0.5.
---@field stops tectr.Stop[] At least two, in order, from the center out.

---@class tectr.ConicSpec
---@field angle? number Where it starts, in degrees clockwise from the top. Default: 0.
---@field x? number Default: 0.5.
---@field y? number Default: 0.5.
---@field stops tectr.Stop[] At least two, in order, clockwise.

---@class tectr.Layer
---@field type "linear"|"radial"|"conic"|"solid"

--- What's painted behind the sidebar and around the panel. appearance.layout.grain still
--- goes over it, and appearance.layout.panel_opacity lets it show through the panel.
---@class tectr.Background
---@field layers? tectr.Layer[] The first is on top. Without any, it's tectr's own gradient, as strong as appearance.layout.gradient says.

--- A theme of your own, chosen by its key in appearance.themes as dark_theme or light_theme.
--- It starts from the theme it extends, or tectr's own for its mode, and the colors it sets
--- replace that one's. Colors made from others, like the tints of the accent, follow.
---
--- It can set any of these, as "#rrggbb" or "#rrggbbaa": TOKENS
---@class tectr.Theme
---@field name? string What it's called in lists. Default: its key.
---@field extends? string A theme that comes with the app.
---@field mode? "dark"|"light" Needed only when it extends nothing.
---@field [string] string
"##;

const KEYS: &str = r##"
--- A key, or several. Each is
---
---   "mod+t"                                  one key
---   "g g"                                    a sequence, with spaces between its keys
---   "G"                                      a capital on its own means Shift, like Vim
---   { key = "1", hold_ms = 500 }             has to be held for half a second
---   { key = "j", ["repeat"] = false }        doesn't repeat while held
---
--- and {} is no key at all.
---
--- Modifiers: mod (cmd on macOS, ctrl elsewhere), cmd, ctrl, alt, shift. Keys: a character,
--- up, down, left, right, home, end, pageup, pagedown, enter, escape, tab, space, backspace,
--- delete, plus, f1 to f24. Write symbols as they're typed, so "?" rather than "shift+/".
---
--- A key without cmd, ctrl or alt doesn't fire while typing in a text field, except in the
--- sections for one: composer, sheet and picker. Sequences work like Vim's: the first key
--- waits for the next until sequence_timeout_ms. A key that also starts a longer sequence
--- fires straight away, so the longer one never does. `repeat` does nothing with `hold_ms`.
---
--- An action that follows a nav key uses that until it's set itself, so changing nav.down
--- moves everything that follows it. Setting sidebar.down changes only the sidebar.
---@alias tectr.Keys string|tectr.Key|(string|tectr.Key)[]

---@class tectr.Key
---@field key string
---@field hold_ms? integer From 0 to MAX_HOLD.
---@field repeat? boolean
"##;

/// A value as Lua would write it.
fn literal(value: &DefaultValue) -> String {
    match value {
        DefaultValue::Flag(flag) => flag.to_string(),
        DefaultValue::Number(number) if number.fract() == 0.0 => format!("{number:.0}"),
        DefaultValue::Number(number) => number.to_string(),
        DefaultValue::Text(text) => format!("{text:?}"),
    }
}

fn quoted_list(items: &[&str]) -> String {
    items
        .iter()
        .map(|item| format!("{item:?}"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// A setting's type, and what to say about what it can be.
fn type_of(field: &Field) -> (String, String) {
    match field.kind {
        Kind::Choice { options } => (
            options
                .iter()
                .map(|option| format!("{:?}", option.value))
                .collect::<Vec<_>>()
                .join("|"),
            String::new(),
        ),
        Kind::Theme { scheme } => (
            "string".to_owned(),
            format!(
                " A {} theme: {}, or one of yours from appearance.themes.",
                scheme.name(),
                quoted_list(&builtin_ids(scheme))
            ),
        ),
        Kind::Font {
            bundled, system, ..
        } => (
            "string".to_owned(),
            format!(
                " One family's name, or \"\" for {bundled}, the one that comes with the app. \"{system}\" is the system's own."
            ),
        ),
        Kind::Number { min, max, unit, .. } => {
            ("number".to_owned(), format!(" From {min} to {max}{unit}."))
        }
        Kind::Toggle => ("boolean".to_owned(), String::new()),
        Kind::Text => ("string".to_owned(), String::new()),
    }
}

fn class_name(path: &str) -> String {
    if path.is_empty() {
        "tectr.ClientConfig".to_owned()
    } else {
        format!("tectr.client.{path}")
    }
}

/// What a section has besides its single settings.
fn extra_fields(path: &str) -> &'static [&'static str] {
    match path {
        "" => &["---@field keybinds? tectr.client.keybinds"],
        "appearance" => &[
            "---@field themes? table<string, tectr.Theme> Themes of your own, by the key you choose them by.",
            "---@field background? tectr.Background",
        ],
        _ => &[],
    }
}

fn settings() -> String {
    // Each section's fields, by its path, keeping the order of FIELDS.
    let mut sections: BTreeMap<String, Vec<String>> = BTreeMap::new();
    sections.entry(String::new()).or_default();
    for field in FIELDS {
        let (section, name) = field.id.rsplit_once('.').unwrap_or(("", field.id));
        let (kind, about) = type_of(field);
        sections
            .entry(section.to_owned())
            .or_default()
            .push(format!(
                "---@field {name}? {kind} {}.{about} Default: {}.",
                field.label,
                literal(&field.default)
            ));
        // Every section up the path is a field of the one above it.
        let mut path = section;
        while !path.is_empty() {
            let (parent, child) = path.rsplit_once('.').unwrap_or(("", path));
            let line = format!("---@field {child}? {}", class_name(path));
            let fields = sections.entry(parent.to_owned()).or_default();
            if !fields.contains(&line) {
                fields.push(line);
            }
            path = parent;
        }
    }
    let mut out = String::new();
    for (path, fields) in &sections {
        let _ = writeln!(out, "\n---@class {}", class_name(path));
        for line in fields
            .iter()
            .map(String::as_str)
            .chain(extra_fields(path).iter().copied())
        {
            let _ = writeln!(out, "{line}");
        }
    }
    out
}

fn default_keys(action: &Action) -> String {
    let keys = match action.inherits.and_then(find) {
        Some(nav) => return format!("follows {} ({})", nav.id, quoted_list(nav.defaults)),
        None => action.defaults,
    };
    let keys = if keys.is_empty() {
        "{}".to_owned()
    } else {
        quoted_list(keys)
    };
    if action.repeat {
        format!("{keys}, repeats while held")
    } else {
        keys
    }
}

fn keybinds() -> String {
    let mut out = format!(
        "\n---@class tectr.client.keybinds\n---@field {SEQUENCE_TIMEOUT_KEY}? integer How long a sequence waits for its next key, like Vim's timeoutlen. From 100 to {MAX_HOLD_MS}. Default: {DEFAULT_SEQUENCE_TIMEOUT_MS}.\n"
    );
    for group in GROUPS {
        let _ = writeln!(
            out,
            "---@field {}? tectr.client.keybinds.{} {}. {}",
            group.id, group.id, group.title, group.about
        );
    }
    for group in GROUPS {
        let _ = writeln!(out, "\n---@class tectr.client.keybinds.{}", group.id);
        for action in ACTIONS
            .iter()
            .filter(|action| action.id.split('.').next() == Some(group.id))
        {
            let name = action
                .id
                .split_once('.')
                .map_or(action.id, |(_, name)| name);
            let _ = writeln!(
                out,
                "---@field {name}? tectr.Keys {}. Default: {}.",
                action.label,
                default_keys(action)
            );
        }
    }
    let global: Vec<String> = ACTIONS
        .iter()
        .filter(|action| action.id.starts_with("global."))
        .map(|action| format!("{:?}", action.id))
        .collect();
    let _ = writeln!(
        out,
        "\n---@alias tectr.client.GlobalAction {}",
        global.join("|")
    );
    out
}

pub fn reference() -> String {
    let tokens = TOKENS.join(", ");
    let events = EVENTS
        .iter()
        .map(|event| format!("{event:?}"))
        .collect::<Vec<_>>()
        .join("|");
    format!(
        "{HEADER}{}{}{}{}{}{}",
        lua::MODULE_REFERENCE,
        MODULE.replace("EVENTS", &events),
        COLORS.replace("TOKENS", &tokens),
        KEYS.replace("MAX_HOLD", &MAX_HOLD_MS.to_string()),
        settings(),
        keybinds(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_setting_and_action_is_described() {
        let reference = reference();
        assert!(
            reference.contains("---@field size? number Size. From 9 to 28px. Default: 13."),
            "{reference}"
        );
        assert!(reference.contains("---@field dark_theme? string"));
        assert!(reference.contains("---@field sidebar_side? \"left\"|\"right\""));
        assert!(reference.contains("---@class tectr.client.appearance.layout"));
        assert!(reference.contains("---@field layout? tectr.client.appearance.layout"));
        assert!(reference.contains("---@field appearance? tectr.client.appearance"));
        assert!(reference.contains("---@field new_tab? tectr.Keys New tab. Default: \"mod+t\"."));
        assert!(reference.contains("follows nav.down (\"j\", \"down\")"));
        assert!(reference.contains("\"global.new_tab\""));
        assert!(!reference.contains("EVENTS") && !reference.contains("TOKENS"));
        for field in FIELDS {
            let name = field.id.rsplit_once('.').map_or(field.id, |(_, name)| name);
            assert!(
                reference.contains(&format!("---@field {name}? ")),
                "{}",
                field.id
            );
        }
    }

    #[test]
    fn it_is_plain_ascii() {
        assert!(reference().is_ascii());
    }
}
