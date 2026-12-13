//! `appearance.background`: what's painted behind the sidebar and around the panel, as layers
//! of gradients and colors. Colors name a theme's colors or are written out, so a background
//! made of the theme's colors follows whichever theme is showing. Everything is checked here,
//! so the webview only turns numbers and known names into CSS.

use serde::Serialize;
use toml_edit::{Item, TableLike, Value};

use crate::appearance::{TOKENS, channels};

/// Where the background is in the config.
pub const PATH: &str = "appearance.background";

/// A color, as the webview resolves it against the theme that's showing.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Paint {
    Hex {
        hex: String,
    },
    /// One of the theme's colors, like `accent.solid`.
    Token {
        token: String,
    },
    /// From 0, invisible, to 1, as it is.
    Alpha {
        color: Box<Paint>,
        alpha: f64,
    },
    /// From 0, all of `from`, to 1, all of `to`.
    Mix {
        from: Box<Paint>,
        to: Box<Paint>,
        amount: f64,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Stop {
    pub color: Paint,
    /// From 0 at the gradient's start to 1 at its end. Without one, stops spread out evenly.
    pub at: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Layer {
    Linear {
        /// Degrees, clockwise from pointing up, as in CSS.
        angle: f64,
        stops: Vec<Stop>,
    },
    Radial {
        shape: &'static str,
        size: &'static str,
        /// Its center, from 0 to 1 across and down the window.
        x: f64,
        y: f64,
        stops: Vec<Stop>,
    },
    Conic {
        angle: f64,
        x: f64,
        y: f64,
        stops: Vec<Stop>,
    },
    Solid {
        color: Paint,
    },
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Background {
    /// The first is on top, as in CSS. Empty means the built-in gradient.
    pub layers: Vec<Layer>,
}

const SHAPES: &[&str] = &["ellipse", "circle"];
const SIZES: &[&str] = &[
    "farthest-corner",
    "farthest-side",
    "closest-corner",
    "closest-side",
];

fn number(table: &dyn TableLike, key: &str, place: &str) -> Result<Option<f64>, String> {
    let Some(item) = table.get(key) else {
        return Ok(None);
    };
    let value = item.as_value();
    #[allow(clippy::cast_precision_loss)]
    let number = value
        .and_then(Value::as_float)
        .or_else(|| value.and_then(Value::as_integer).map(|n| n as f64))
        .ok_or_else(|| format!("{place}.{key} has to be a number"))?;
    Ok(Some(number))
}

fn fraction(table: &dyn TableLike, key: &str, place: &str) -> Result<Option<f64>, String> {
    match number(table, key, place)? {
        Some(n) if !(0.0..=1.0).contains(&n) => Err(format!("{place}.{key} has to be from 0 to 1")),
        other => Ok(other),
    }
}

fn choice(
    table: &dyn TableLike,
    key: &str,
    options: &'static [&'static str],
    place: &str,
) -> Result<&'static str, String> {
    let Some(item) = table.get(key) else {
        return Ok(options[0]);
    };
    let text = item.as_str().unwrap_or_default();
    options
        .iter()
        .find(|option| **option == text)
        .copied()
        .ok_or_else(|| format!("{place}.{key} has to be one of {}", options.join(", ")))
}

fn check_keys(table: &dyn TableLike, allowed: &[&str], place: &str) -> Result<(), String> {
    for (key, _) in table.iter() {
        if !allowed.contains(&key) {
            return Err(format!("{place}.{key} isn't something it has"));
        }
    }
    Ok(())
}

fn paint_of_value(value: &Value, place: &str) -> Result<Paint, String> {
    if let Some(text) = value.as_str() {
        if text.starts_with('#') {
            return channels(text)
                .map(|_| Paint::Hex {
                    hex: text.to_ascii_lowercase(),
                })
                .ok_or_else(|| {
                    format!("{place} has to be a color like \"#rrggbb\" or \"#rrggbbaa\"")
                });
        }
        if TOKENS.contains(&text) {
            return Ok(Paint::Token {
                token: text.to_owned(),
            });
        }
        return Err(format!(
            "{place}: \"{text}\" isn't a theme color like \"accent.solid\", or a color like \"#rrggbb\""
        ));
    }
    let table = value
        .as_inline_table()
        .ok_or_else(|| format!("{place} has to be a color"))?;
    paint_of_table(table, place)
}

fn paint_of_table(table: &dyn TableLike, place: &str) -> Result<Paint, String> {
    if table.contains_key("mix") {
        check_keys(table, &["mix", "amount"], place)?;
        let pair = table
            .get("mix")
            .and_then(Item::as_array)
            .filter(|pair| pair.len() == 2)
            .ok_or_else(|| format!("{place}.mix has to be two colors"))?;
        let from = paint_of_value(
            &pair.get(0).cloned().unwrap_or_else(|| Value::from("")),
            &format!("{place}.mix[1]"),
        )?;
        let to = paint_of_value(
            &pair.get(1).cloned().unwrap_or_else(|| Value::from("")),
            &format!("{place}.mix[2]"),
        )?;
        let amount = fraction(table, "amount", place)?.unwrap_or(0.5);
        return Ok(Paint::Mix {
            from: Box::new(from),
            to: Box::new(to),
            amount,
        });
    }
    check_keys(table, &["color", "alpha"], place)?;
    let color = table
        .get("color")
        .and_then(Item::as_value)
        .ok_or_else(|| format!("{place} needs a color"))?;
    let color = paint_of_value(color, &format!("{place}.color"))?;
    match fraction(table, "alpha", place)? {
        Some(alpha) => Ok(Paint::Alpha {
            color: Box::new(color),
            alpha,
        }),
        None => Ok(color),
    }
}

/// A stop is a color, or `{ color = ..., at = ... }`. A table with `alpha` or `mix` is a color.
fn stop_of(value: &Value, place: &str) -> Result<Stop, String> {
    let Some(table) = value
        .as_inline_table()
        .filter(|t| !t.contains_key("alpha") && !t.contains_key("mix"))
    else {
        return Ok(Stop {
            color: paint_of_value(value, place)?,
            at: None,
        });
    };
    check_keys(table, &["color", "at"], place)?;
    let color = table
        .get("color")
        .ok_or_else(|| format!("{place} needs a color"))?;
    Ok(Stop {
        color: paint_of_value(color, &format!("{place}.color"))?,
        at: fraction(table, "at", place)?,
    })
}

fn stops_of(table: &dyn TableLike, place: &str) -> Result<Vec<Stop>, String> {
    let array = table
        .get("stops")
        .and_then(Item::as_array)
        .ok_or_else(|| format!("{place}.stops has to be a list of colors"))?;
    if array.len() < 2 {
        return Err(format!("{place}.stops needs at least two colors"));
    }
    let stops = array
        .iter()
        .enumerate()
        .map(|(index, value)| stop_of(value, &format!("{place}.stops[{}]", index + 1)))
        .collect::<Result<Vec<_>, _>>()?;
    // Out of order, CSS quietly moves the later ones up, which is never what was meant.
    let mut last = 0.0;
    for (index, stop) in stops.iter().enumerate() {
        if let Some(at) = stop.at {
            if at < last {
                return Err(format!(
                    "{place}.stops[{}] is at {at}, before the stop ahead of it",
                    index + 1
                ));
            }
            last = at;
        }
    }
    Ok(stops)
}

fn layer_of(value: &Value, place: &str) -> Result<Layer, String> {
    let table = value
        .as_inline_table()
        .ok_or_else(|| format!("{place} has to be a table with a type"))?;
    let kind = table
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_default();
    match kind {
        "linear" => {
            check_keys(table, &["type", "angle", "stops"], place)?;
            Ok(Layer::Linear {
                angle: number(table, "angle", place)?.unwrap_or(180.0),
                stops: stops_of(table, place)?,
            })
        }
        "radial" => {
            check_keys(table, &["type", "shape", "size", "x", "y", "stops"], place)?;
            Ok(Layer::Radial {
                shape: choice(table, "shape", SHAPES, place)?,
                size: choice(table, "size", SIZES, place)?,
                x: fraction(table, "x", place)?.unwrap_or(0.5),
                y: fraction(table, "y", place)?.unwrap_or(0.5),
                stops: stops_of(table, place)?,
            })
        }
        "conic" => {
            check_keys(table, &["type", "angle", "x", "y", "stops"], place)?;
            Ok(Layer::Conic {
                angle: number(table, "angle", place)?.unwrap_or(0.0),
                x: fraction(table, "x", place)?.unwrap_or(0.5),
                y: fraction(table, "y", place)?.unwrap_or(0.5),
                stops: stops_of(table, place)?,
            })
        }
        "solid" => {
            check_keys(table, &["type", "color"], place)?;
            let color = table
                .get("color")
                .ok_or_else(|| format!("{place} needs a color"))?;
            Ok(Layer::Solid {
                color: paint_of_value(color, &format!("{place}.color"))?,
            })
        }
        _ => Err(format!(
            "{place}.type has to be linear, radial, conic or solid"
        )),
    }
}

/// Reads the background. A bad layer is reported and left out, and the rest still show.
pub fn parse(item: &Item, problems: &mut Vec<String>) -> Background {
    let Some(table) = item.as_table_like() else {
        problems.push(format!("{PATH} has to be a table"));
        return Background::default();
    };
    let mut background = Background::default();
    for (key, item) in table.iter() {
        if key != "layers" {
            problems.push(format!("{PATH}.{key} isn't a setting, so it's ignored"));
            continue;
        }
        // An empty table comes through as one, rather than as a list.
        if item.as_table_like().is_some_and(TableLike::is_empty) {
            continue;
        }
        let Some(layers) = item.as_array() else {
            problems.push(format!("{PATH}.layers has to be a list of layers"));
            continue;
        };
        for (index, value) in layers.iter().enumerate() {
            match layer_of(value, &format!("{PATH}.layers[{}]", index + 1)) {
                Ok(layer) => background.layers.push(layer),
                Err(problem) => problems.push(format!("{problem}, so that layer is left out")),
            }
        }
    }
    background
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(text: &str) -> (Background, Vec<String>) {
        let document = format!("background = {text}")
            .parse::<toml_edit::DocumentMut>()
            .unwrap();
        let mut problems = Vec::new();
        let background = parse(document.get("background").unwrap(), &mut problems);
        (background, problems)
    }

    #[test]
    fn layers_of_every_kind_read_with_their_defaults() {
        let (background, problems) = parsed(
            r##"{ layers = [
                { type = "linear", angle = 160, stops = [{ color = "accent.solid", at = 0 }, { color = "#000000", at = 0.4 }, "surface.base"] },
                { type = "radial", x = 0.2, y = 0, stops = [{ color = "accent.solid", alpha = 0.2 }, "#00000000"] },
                { type = "conic", stops = ["accent.solid", { mix = ["surface.base", "accent.solid"], amount = 0.3 }] },
                { type = "solid", color = "surface.base" },
            ] }"##,
        );
        assert_eq!(problems, Vec::<String>::new());
        assert_eq!(background.layers.len(), 4);
        let Layer::Linear { angle, stops } = &background.layers[0] else {
            panic!("{:?}", background.layers[0]);
        };
        assert_eq!(*angle, 160.0);
        assert_eq!(stops[1].at, Some(0.4));
        assert_eq!(stops[2].at, None);
        let Layer::Radial {
            shape,
            size,
            x,
            y,
            stops,
        } = &background.layers[1]
        else {
            panic!();
        };
        assert_eq!(
            (*shape, *size, *x, *y),
            ("ellipse", "farthest-corner", 0.2, 0.0)
        );
        assert!(matches!(stops[0].color, Paint::Alpha { alpha, .. } if alpha == 0.2));
        let Layer::Conic { stops, .. } = &background.layers[2] else {
            panic!();
        };
        assert!(matches!(stops[1].color, Paint::Mix { amount, .. } if amount == 0.3));
    }

    #[test]
    fn a_bad_layer_is_left_out_and_says_why() {
        let (background, problems) = parsed(
            r##"{ layers = [
                { type = "linear", stops = ["accent.solid"] },
                { type = "linear", stops = [{ color = "accent.solid", at = 0.6 }, { color = "#000", at = 0.4 }] },
                { type = "linear", stops = [{ color = "accent.solid", at = 0.6 }, { color = "surface.base", at = 0.4 }] },
                { type = "radial", shape = "star", stops = ["accent.solid", "surface.base"] },
                { type = "linear", stops = ["nope", "surface.base"] },
                { type = "wave" },
                { type = "solid", color = "surface.base", blur = 3 },
                { type = "solid", color = "surface.base" },
            ], fade = 1 }"##,
        );
        assert_eq!(background.layers.len(), 1);
        let problems = problems.join("\n");
        for expected in [
            "layers[1].stops needs at least two colors",
            "layers[2].stops[2].color has to be a color like \"#rrggbb\"",
            "layers[3].stops[2] is at 0.4, before the stop ahead of it",
            "layers[4].shape has to be one of ellipse, circle",
            "\"nope\" isn't a theme color",
            "layers[6].type has to be linear, radial, conic or solid",
            "layers[7].blur isn't something it has",
            "appearance.background.fade isn't a setting",
        ] {
            assert!(problems.contains(expected), "{expected} in:\n{problems}");
        }
    }
}
