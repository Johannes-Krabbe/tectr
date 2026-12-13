//! What `client.lua` can do on top of every config: listen to the app, bind keys, run the
//! app's global actions, show toasts, put overrides on top of the file, and build colors and
//! background layers. The runtime itself is the `lua` crate's.

use lua::{Api, Shared, to_toml};
use mlua::{Lua, Table, Value as LuaValue};
use toml_edit::Value;

/// What `tectr.on` can listen to in `client.lua`.
pub const EVENTS: &[&str] = &["scheme", "focus", "session", "window"];

pub static API: Api = Api {
    name: "client.lua",
    events: EVENTS,
    prelude: include_str!("prelude.lua"),
    install,
};

fn install(lua: &Lua, raw: &Table, shared: &Shared) -> mlua::Result<()> {
    let act = shared.clone();
    raw.set(
        "act",
        lua.create_function(move |_, id: String| {
            if !act.in_handler() {
                return Ok(Some(
                    "tectr.act only works in a handler, from tectr.on or tectr.bind".to_owned(),
                ));
            }
            if !id.starts_with("global.") || crate::keybinds::find(&id).is_none() {
                return Ok(Some(format!(
                    "\"{id}\" isn't an action tectr.act can run. It runs the global ones, like \"global.new_tab\""
                )));
            }
            act.effects().actions.push(id);
            Ok(None)
        })?,
    )?;
    let notify = shared.clone();
    raw.set(
        "notify",
        lua.create_function(move |_, text: String| {
            notify.effects().notices.push(text);
            Ok(())
        })?,
    )?;
    let layers = shared.clone();
    raw.set(
        "override",
        lua.create_function(move |_, (name, value): (String, LuaValue)| {
            let layer = match &value {
                LuaValue::Nil => None,
                LuaValue::Table(_) => match to_toml(&value, "") {
                    Ok(Value::InlineTable(table)) => Some(table),
                    Ok(_) => {
                        return Ok(Some(
                            "an override is a table of settings, not a list".to_owned(),
                        ));
                    }
                    Err(problem) => return Ok(Some(problem)),
                },
                _ => {
                    return Ok(Some(
                        "an override is a table of settings, or nil to take it away".to_owned(),
                    ));
                }
            };
            layers.effects().layers.push((name, layer));
            Ok(None)
        })?,
    )?;
    raw.set(
        "canonical_key",
        lua.create_function(|_, key: String| {
            Ok(match crate::keybinds::canonical_key(&key) {
                Ok(key) => (Some(key), None),
                Err(problem) => (None, Some(problem)),
            })
        })?,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use lua::{Host, Loaded, Script};
    use std::fs;

    fn load(text: &str) -> Result<Loaded, String> {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("client.lua");
        fs::write(&path, text).unwrap();
        let host = Host {
            os: "macos",
            hostname: "studio".to_owned(),
            home: "/Users/me".to_owned(),
        };
        Script::load(&path, &host, &API)
    }

    fn config(text: &str) -> String {
        load(text).unwrap().config.to_string()
    }

    #[test]
    fn handlers_run_with_the_context_and_ask_for_effects() {
        let loaded = load(
            "tectr.on('focus', function(ctx)
               tectr.override('workspace', { appearance = { dark_theme = ctx.workspace.theme } })
               tectr.notify('in ' .. ctx.workspace.name)
               tectr.act('global.new_tab')
             end)
             tectr.on('scheme', function() error('nope') end)
             return {}",
        )
        .unwrap();
        assert_eq!(loaded.script.events(), ["scheme", "focus"]);
        let context = serde_json::json!({ "workspace": { "name": "tectr", "theme": "nord" } });
        let (effects, problems) = loaded.script.event("focus", &context);
        assert_eq!(problems, Vec::<String>::new());
        assert_eq!(effects.actions, ["global.new_tab"]);
        assert_eq!(effects.notices, ["in tectr"]);
        let (name, layer) = &effects.layers[0];
        assert_eq!(name, "workspace");
        assert_eq!(
            layer.as_ref().unwrap().to_string(),
            "{ appearance = { dark_theme = \"nord\" } }"
        );
        let (_, problems) = loaded.script.event("scheme", &serde_json::json!({}));
        assert_eq!(
            problems,
            ["A handler for scheme failed: client.lua:6: nope"]
        );
        // Nothing listens, so nothing happens.
        let (effects, problems) = loaded.script.event("window", &serde_json::json!({}));
        assert!(effects.notices.is_empty() && effects.layers.is_empty() && problems.is_empty());
    }
    #[test]
    fn mistakes_in_the_module_point_at_the_config() {
        for (text, expected) in [
            (
                "tectr.on('blur', function() end)",
                "client.lua:1: there's no event called \"blur\"",
            ),
            (
                "tectr.on('focus', 5)",
                "client.lua:1: tectr.on needs a function",
            ),
            ("tectr.bind('mod+nope', function() end)", "client.lua:1:"),
            (
                "tectr.act('global.new_tab')",
                "client.lua:1: tectr.act only works in a handler",
            ),
            (
                "tectr.override('x', 5)",
                "client.lua:1: an override is a table",
            ),
        ] {
            let error = load(text).unwrap_err();
            assert!(error.starts_with(expected), "{text}: {error}");
        }
        let loaded = load("tectr.on('focus', function() tectr.act('pane.back') end)").unwrap();
        let (effects, problems) = loaded.script.event("focus", &serde_json::json!({}));
        assert!(effects.actions.is_empty());
        assert!(
            problems[0].contains("isn't an action tectr.act can run"),
            "{problems:?}"
        );
    }
    #[test]
    fn binds_are_kept_in_order_and_run_by_position() {
        let loaded = load(
            "tectr.bind('Mod+Shift+K', function(ctx) tectr.notify(ctx.view) end)
             tectr.bind('g w', function() tectr.act('global.next_workspace') end)",
        )
        .unwrap();
        assert_eq!(loaded.script.binds(), ["mod+shift+k", "g w"]);
        let (effects, _) = loaded
            .script
            .key(0, &serde_json::json!({ "view": "topic" }));
        assert_eq!(effects.notices, ["topic"]);
        let (effects, _) = loaded.script.key(1, &serde_json::json!({}));
        assert_eq!(effects.actions, ["global.next_workspace"]);
        let (effects, problems) = loaded.script.key(7, &serde_json::json!({}));
        assert!(effects.actions.is_empty() && problems.is_empty());
    }
    #[test]
    fn overrides_can_start_while_loading_and_be_taken_away() {
        let loaded = load(
            "tectr.override('base', { vim = { enabled = true } }) tectr.override('base', nil)",
        )
        .unwrap();
        assert_eq!(loaded.effects.layers.len(), 2);
        assert!(loaded.effects.layers[1].1.is_none());
    }
    #[test]
    fn helpers_build_plain_data() {
        assert_eq!(
            config(
                "return { l = tectr.linear { angle = 90, stops = { tectr.stop('accent.solid', 0), tectr.stop(tectr.alpha('#000000', 0.5), 1) } },
                          m = tectr.mix('surface.base', 'accent.solid', 0.25),
                          merged = tectr.merge({ a = { b = 1, c = 2 } }, { a = { c = 3 } }) }"
            ),
            "{ l = { angle = 90, stops = [{ at = 0, color = \"accent.solid\" }, { at = 1, color = { alpha = 0.5, color = \"#000000\" } }], type = \"linear\" }, \
             m = { amount = 0.25, mix = [\"surface.base\", \"accent.solid\"] }, merged = { a = { b = 1, c = 3 } } }"
        );
    }
}
