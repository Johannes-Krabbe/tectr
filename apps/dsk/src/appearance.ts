// Turns the appearance in the config into what's on screen. The values, themes and the
// background come from crates/settings, already checked. They end up as CSS variables and
// data attributes on <html>, and everything else follows from those through design/tokens
// and the stylesheets.

export type AppearanceValue = boolean | number | string;
export type Scheme = "dark" | "light";

export interface AppearanceField {
  id: string;
  value: AppearanceValue;
}

export interface Theme {
  id: string;
  name: string;
  scheme: Scheme;
  custom: boolean;
  colors: Record<string, string>;
}

/** A color, which a theme's color resolves against the theme that's showing. */
export type Paint =
  | { kind: "hex"; hex: string }
  | { kind: "token"; token: string }
  | { kind: "alpha"; color: Paint; alpha: number }
  | { kind: "mix"; from: Paint; to: Paint; amount: number };

export interface Stop {
  color: Paint;
  at: number | null;
}

export type Layer =
  | { type: "linear"; angle: number; stops: Stop[] }
  | { type: "radial"; shape: string; size: string; x: number; y: number; stops: Stop[] }
  | { type: "conic"; angle: number; x: number; y: number; stops: Stop[] }
  | { type: "solid"; color: Paint };

export interface Appearance {
  fields: AppearanceField[];
  themes: Theme[];
  background: { layers: Layer[] };
}

// A setting's ID is where it is in the config. These three decide which theme shows.
const MODE = "appearance.mode";
const DARK_THEME = "appearance.dark_theme";
const LIGHT_THEME = "appearance.light_theme";

/** Values changed from a menu, like folding tool calls, which last until the app quits or the
 * config changes. The config is code, so the app never writes it. */
const toggled = new Map<string, AppearanceValue>();

function reader(appearance: Appearance) {
  return (id: string): AppearanceValue | undefined =>
    toggled.get(id) ?? appearance.fields.find((field) => field.id === id)?.value;
}

/** Which theme is showing. */
export function schemeOf(appearance: Appearance, systemIsDark: boolean): Scheme {
  const mode = reader(appearance)(MODE);
  if (mode === "dark" || mode === "light") return mode;
  return systemIsDark ? "dark" : "light";
}

// CSS's own names for fonts, which stop meaning that in quotes.
const GENERIC_FAMILIES = new Set([
  "system-ui",
  "ui-monospace",
  "ui-sans-serif",
  "ui-serif",
  "ui-rounded",
  "sans-serif",
  "serif",
  "monospace",
  "cursive",
  "fantasy",
]);

/** The chosen font in front of the bundled ones, for what it doesn't have or if it's gone. */
export function fontStack(family: string, stack: string): string {
  if (!family) return `var(${stack})`;
  const name = GENERIC_FAMILIES.has(family) ? family : `"${family}"`;
  return `${name}, var(${stack})`;
}

const percent = (fraction: number) => `${Math.round(fraction * 1000) / 10}%`;

/** A color as CSS. Theme colors are the variables the theme sets, so a background follows
 * whichever theme is showing without being worked out again. */
export function paintCss(paint: Paint): string {
  switch (paint.kind) {
    case "hex":
      return paint.hex;
    case "token":
      return `var(--color-${paint.token.replaceAll(".", "-")})`;
    case "alpha":
      return `color-mix(in oklab, ${paintCss(paint.color)} ${percent(paint.alpha)}, transparent)`;
    case "mix":
      return `color-mix(in oklab, ${paintCss(paint.from)} ${percent(1 - paint.amount)}, ${paintCss(paint.to)})`;
  }
}

const stopsCss = (stops: Stop[]) =>
  stops
    .map((stop) => (stop.at === null ? paintCss(stop.color) : `${paintCss(stop.color)} ${percent(stop.at)}`))
    .join(", ");

const at = (x: number, y: number) => `at ${percent(x)} ${percent(y)}`;

export function layerCss(layer: Layer): string {
  switch (layer.type) {
    case "linear":
      return `linear-gradient(${layer.angle}deg, ${stopsCss(layer.stops)})`;
    case "radial":
      return `radial-gradient(${layer.shape} ${layer.size} ${at(layer.x, layer.y)}, ${stopsCss(layer.stops)})`;
    case "conic":
      return `conic-gradient(from ${layer.angle}deg ${at(layer.x, layer.y)}, ${stopsCss(layer.stops)})`;
    case "solid": {
      // A gradient of one color, so it can be a layer among the others.
      const color = paintCss(layer.color);
      return `linear-gradient(${color}, ${color})`;
    }
  }
}

/** Every CSS variable the config controls. Nothing here is a value of its own. An empty
 * value takes the variable away, so the stylesheet's own applies. */
export function cssVariables(appearance: Appearance, scheme: Scheme): Record<string, string> {
  const read = reader(appearance);
  const themeId = read(scheme === "dark" ? DARK_THEME : LIGHT_THEME);
  const theme = appearance.themes.find((candidate) => candidate.id === themeId);
  const gradient = Number(read("appearance.layout.gradient")) / 100;
  const light = scheme === "light";
  const layers = appearance.background.layers;
  const variables: Record<string, string> = {
    "--font-ui": fontStack(String(read("appearance.text.family") ?? ""), "--font-ui-stack"),
    "--font-code": fontStack(String(read("appearance.code.family") ?? ""), "--font-code-stack"),
    "--font-ui-size": `${read("appearance.text.size")}px`,
    "--font-code-size": `${read("appearance.code.size")}px`,
    "--font-reading-line-height": String(read("appearance.text.line_height")),
    "--font-code-line-height": String(read("appearance.code.line_height")),
    "--font-code-ligatures": read("appearance.code.ligatures") ? "normal" : "none",
    "--font-smoothing": String(read("appearance.text.smoothing")),
    "--density": String(Number(read("appearance.layout.density")) / 100),
    "--corners": String(Number(read("appearance.layout.corners")) / 100),
    "--layout-sidebar-width": `${read("appearance.layout.sidebar_width")}px`,
    "--layout-content-width": `${read("appearance.layout.content_width")}px`,
    "--panel-opacity": `${read("appearance.layout.panel_opacity")}%`,
    "--grain": String(Number(read("appearance.layout.grain")) / 100),
    // How far the top lifts from surface.base and how much accent tints it, and how far the
    // bottom shades toward the text color. Light themes keep base and panel close together,
    // so they lift twice as far and shade below base to leave a gradient to see. Worked out
    // here because color-mix wants plain percentages.
    "--gradient-lift": percent(Math.min(1, gradient * (light ? 2 : 1))),
    "--gradient-tint": percent(gradient * 0.12),
    "--gradient-shade": percent(light ? gradient * 0.12 : 0),
    "--background-layers": layers.map(layerCss).join(", "),
  };
  for (const [token, color] of Object.entries(theme?.colors ?? {})) {
    variables[`--color-${token.replaceAll(".", "-")}`] = color;
  }
  return variables;
}

const STORAGE_KEY = "tectr.appearance";

let shown: Appearance | null = null;
let paintedScheme: Scheme | null = null;
const schemeListeners = new Set<(scheme: Scheme) => void>();

export const systemIsDark = () => window.matchMedia("(prefers-color-scheme: dark)").matches;

/** The scheme that's showing. */
export const shownScheme = (): Scheme =>
  shown ? schemeOf(shown, systemIsDark()) : systemIsDark() ? "dark" : "light";

/** Calls `listener` whenever what's painted goes from dark to light or back. */
export function onSchemeChange(listener: (scheme: Scheme) => void): () => void {
  schemeListeners.add(listener);
  return () => schemeListeners.delete(listener);
}

function paint() {
  if (!shown) return;
  const scheme = schemeOf(shown, systemIsDark());
  if (scheme !== paintedScheme) {
    paintedScheme = scheme;
    for (const listener of schemeListeners) listener(scheme);
  }
  const read = reader(shown);
  const root = document.documentElement;
  root.dataset.theme = scheme;
  // Reduce Motion is handled in CSS, so it applies even before the settings arrive.
  root.dataset.statusMotion = read("appearance.motion.status_icons") === false ? "off" : "on";
  root.dataset.scrollbars = read("appearance.layout.scrollbars") === "system" ? "system" : "auto";
  root.dataset.sidebarSide = read("appearance.layout.sidebar_side") === "right" ? "right" : "left";
  for (const [name, value] of Object.entries(cssVariables(shown, scheme))) {
    root.style.setProperty(name, value);
  }
}

/** Puts the settings on screen, and remembers them for the next launch. */
export function showAppearance(appearance: Appearance) {
  shown = appearance;
  paint();
  localStorage.setItem(STORAGE_KEY, JSON.stringify(appearance));
}

/** A setting as it stands, which until the real ones arrive is what the last launch had. */
export const shownValue = (id: string): AppearanceValue | undefined =>
  shown ? reader(shown)(id) : toggled.get(id);

/** Changes a value until the app quits or the config changes. */
export function toggleValue(id: string, value: AppearanceValue) {
  toggled.set(id, value);
  paint();
}

/** The config changed, which is what decides from now on. */
export function clearToggles() {
  toggled.clear();
}

/** Whether things should move: the setting, and the system's Reduce Motion. */
export const motionAllowed = () =>
  shownValue("appearance.motion.transcript") !== false &&
  !window.matchMedia("(prefers-reduced-motion: reduce)").matches;

/** Paints what the last launch had while the real settings are on their way, and follows the
 * system from then on. Anything wrong with what was remembered just means the defaults. */
export function restoreAppearance() {
  window
    .matchMedia("(prefers-color-scheme: dark)")
    .addEventListener("change", () => paint());
  try {
    const remembered = localStorage.getItem(STORAGE_KEY);
    if (remembered) {
      const last = JSON.parse(remembered) as Appearance;
      // One from before the config was Lua has no background, which makes it as good as none.
      if (last.fields.some((field) => field.id === MODE) && Array.isArray(last.background?.layers)) {
        shown = last;
        paint();
      }
    }
  } catch {
    shown = null;
  }
}
