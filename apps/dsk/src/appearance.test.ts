import assert from "node:assert/strict";
import { test } from "node:test";
import {
  type Appearance,
  type AppearanceField,
  clearToggles,
  cssVariables,
  fontStack,
  type Layer,
  layerCss,
  type Paint,
  paintCss,
  schemeOf,
  type Theme,
  toggleValue,
} from "./appearance.ts";

const theme = (id: string, scheme: "dark" | "light", base: string): Theme => ({
  id,
  name: id,
  scheme,
  custom: false,
  colors: { "surface.base": base, "text.on-accent": base },
});

const appearance = (mode: string, overrides: AppearanceField[] = [], layers: Layer[] = []): Appearance => {
  const fields: AppearanceField[] = [
    { id: "appearance.mode", value: mode },
    { id: "appearance.dark_theme", value: "night" },
    { id: "appearance.light_theme", value: "day" },
    { id: "appearance.text.family", value: "" },
    { id: "appearance.text.size", value: 13 },
    { id: "appearance.text.line_height", value: 1.55 },
    { id: "appearance.text.smoothing", value: "antialiased" },
    { id: "appearance.code.family", value: "" },
    { id: "appearance.code.size", value: 12.5 },
    { id: "appearance.code.line_height", value: 1.55 },
    { id: "appearance.code.ligatures", value: true },
    { id: "appearance.layout.density", value: 100 },
    { id: "appearance.layout.corners", value: 100 },
    { id: "appearance.layout.sidebar_width", value: 256 },
    { id: "appearance.layout.content_width", value: 800 },
    { id: "appearance.layout.panel_opacity", value: 100 },
    { id: "appearance.layout.gradient", value: 50 },
    { id: "appearance.layout.grain", value: 50 },
  ];
  return {
    fields: fields.map((field) => overrides.find((o) => o.id === field.id) ?? field),
    themes: [theme("night", "dark", "dark-base"), theme("day", "light", "light-base")],
    background: { layers },
  };
};

test("the mode decides the scheme, and system follows the system", () => {
  assert.equal(schemeOf(appearance("dark"), false), "dark");
  assert.equal(schemeOf(appearance("light"), true), "light");
  assert.equal(schemeOf(appearance("system"), true), "dark");
  assert.equal(schemeOf(appearance("system"), false), "light");
});

test("colors come from the theme for the scheme, under the names the tokens use", () => {
  const dark = cssVariables(appearance("system"), "dark");
  assert.equal(dark["--color-surface-base"], "dark-base");
  assert.equal(dark["--color-text-on-accent"], "dark-base");
  assert.equal(cssVariables(appearance("system"), "light")["--color-surface-base"], "light-base");
});

test("sizes and layout become CSS values", () => {
  const variables = cssVariables(
    appearance("dark", [
      { id: "appearance.text.size", value: 15 },
      { id: "appearance.layout.density", value: 85 },
      { id: "appearance.code.ligatures", value: false },
      { id: "appearance.layout.panel_opacity", value: 60 },
    ]),
    "dark",
  );
  assert.equal(variables["--font-ui-size"], "15px");
  assert.equal(variables["--density"], "0.85");
  assert.equal(variables["--corners"], "1");
  assert.equal(variables["--layout-sidebar-width"], "256px");
  assert.equal(variables["--panel-opacity"], "60%");
  assert.equal(variables["--grain"], "0.5");
  assert.equal(variables["--gradient-lift"], "50%");
  assert.equal(variables["--gradient-tint"], "6%");
  assert.equal(variables["--gradient-shade"], "0%");
  assert.equal(variables["--font-code-ligatures"], "none");
});

test("light themes stretch the gradient, since their surfaces sit close together", () => {
  const variables = cssVariables(appearance("light", []), "light");
  assert.equal(variables["--gradient-lift"], "100%");
  assert.equal(variables["--gradient-tint"], "6%");
  assert.equal(variables["--gradient-shade"], "6%");
});

test("a font goes in front of the bundled ones, and CSS's own names stay unquoted", () => {
  assert.equal(fontStack("", "--s"), "var(--s)");
  assert.equal(fontStack("JetBrains Mono", "--s"), '"JetBrains Mono", var(--s)');
  assert.equal(fontStack("ui-monospace", "--s"), "ui-monospace, var(--s)");
});

test("theme colors become the variables the theme sets, so they follow the theme", () => {
  assert.equal(paintCss({ kind: "token", token: "accent.solid" }), "var(--color-accent-solid)");
  assert.equal(paintCss({ kind: "hex", hex: "some-hex" }), "some-hex");
  assert.equal(
    paintCss({ kind: "alpha", color: { kind: "token", token: "accent.solid" }, alpha: 0.12 }),
    "color-mix(in oklab, var(--color-accent-solid) 12%, transparent)",
  );
  assert.equal(
    paintCss({
      kind: "mix",
      from: { kind: "token", token: "surface.base" },
      to: { kind: "hex", hex: "other-hex" },
      amount: 0.25,
    }),
    "color-mix(in oklab, var(--color-surface-base) 75%, other-hex)",
  );
});

test("every kind of layer becomes a CSS gradient, with its stops where the config put them", () => {
  const accent: Paint = { kind: "token", token: "accent.solid" };
  const base: Paint = { kind: "token", token: "surface.base" };
  assert.equal(
    layerCss({ type: "linear", angle: 160, stops: [{ color: accent, at: 0 }, { color: base, at: 0.4 }] }),
    "linear-gradient(160deg, var(--color-accent-solid) 0%, var(--color-surface-base) 40%)",
  );
  assert.equal(
    layerCss({
      type: "radial",
      shape: "circle",
      size: "closest-side",
      x: 0.2,
      y: 0,
      stops: [{ color: accent, at: null }, { color: base, at: null }],
    }),
    "radial-gradient(circle closest-side at 20% 0%, var(--color-accent-solid), var(--color-surface-base))",
  );
  assert.equal(
    layerCss({ type: "conic", angle: 90, x: 0.5, y: 0.5, stops: [{ color: accent, at: null }, { color: base, at: 1 }] }),
    "conic-gradient(from 90deg at 50% 50%, var(--color-accent-solid), var(--color-surface-base) 100%)",
  );
  assert.equal(layerCss({ type: "solid", color: base }), "linear-gradient(var(--color-surface-base), var(--color-surface-base))");
});

test("layers stack in order, and none leaves tectr's own gradient", () => {
  const base: Paint = { kind: "token", token: "surface.base" };
  assert.equal(cssVariables(appearance("dark"), "dark")["--background-layers"], "");
  const variables = cssVariables(
    appearance("dark", [], [{ type: "solid", color: base }, { type: "solid", color: { kind: "hex", hex: "other-hex" } }]),
    "dark",
  );
  assert.equal(
    variables["--background-layers"],
    "linear-gradient(var(--color-surface-base), var(--color-surface-base)), linear-gradient(other-hex, other-hex)",
  );
});

test("a menu's toggle wins over the config until the config changes", () => {
  toggleValue("appearance.mode", "light");
  assert.equal(schemeOf(appearance("dark"), true), "light");
  clearToggles();
  assert.equal(schemeOf(appearance("dark"), true), "dark");
});
