// Every key the app responds to goes through here, so it can be changed in
// ~/.config/tectr/client.lua. The config and its defaults belong to crates/settings, which also
// runs what the config does when things happen: `tectr.on` handlers and `tectr.bind` keys.

import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import type { KeyboardEvent as ReactKeyboardEvent } from "react";
import { useSyncExternalStore } from "react";
import { inTerminal } from "./keys";
import { showToast, TOAST_SECONDS } from "./toast";
import {
  type Appearance,
  clearToggles,
  showAppearance,
  shownValue,
  toggleValue,
} from "./appearance";
import {
  type Binding,
  chordMatches,
  chordOf,
  formatBinding,
  isBareChord,
  isSequence,
  type KeyPress,
  sequenceState,
  typesText,
  usesCommand,
} from "./keymatch";

export type { Binding };

// Mirrors `ACTIONS` in crates/settings/src/keybinds.rs, and a test there checks it.
export type ActionId =
  | "nav.up"
  | "nav.down"
  | "nav.input_up"
  | "nav.input_down"
  | "nav.left"
  | "nav.right"
  | "nav.input_first"
  | "nav.input_last"
  | "nav.first"
  | "nav.last"
  | "nav.half_up"
  | "nav.half_down"
  | "nav.page_up"
  | "nav.page_down"
  | "nav.center"
  | "nav.confirm"
  | "nav.back"
  | "global.new_tab"
  | "global.next_request"
  | "global.interrupt"
  | "global.close_tab"
  | "global.toggle_sidebar"
  | "global.tab_1"
  | "global.tab_2"
  | "global.tab_3"
  | "global.tab_4"
  | "global.tab_5"
  | "global.tab_6"
  | "global.tab_7"
  | "global.tab_8"
  | "global.tab_9"
  | "global.prev_tab"
  | "global.next_tab"
  | "global.prev_topic"
  | "global.next_topic"
  | "global.prev_workspace"
  | "global.next_workspace"
  | "sidebar.up"
  | "sidebar.down"
  | "sidebar.first"
  | "sidebar.last"
  | "sidebar.half_up"
  | "sidebar.half_down"
  | "sidebar.center"
  | "sidebar.parent"
  | "sidebar.open"
  | "sidebar.confirm"
  | "sidebar.add"
  | "sidebar.rename"
  | "sidebar.archive"
  | "sidebar.toggle_unread"
  | "pane.up"
  | "pane.down"
  | "pane.first"
  | "pane.last"
  | "pane.half_up"
  | "pane.half_down"
  | "pane.page_up"
  | "pane.page_down"
  | "pane.compose"
  | "pane.back"
  | "composer.send"
  | "composer.newline"
  | "composer.blur"
  | "image.prev"
  | "image.next"
  | "image.close"
  | "composer.command_up"
  | "composer.command_down"
  | "composer.complete_command"
  | "composer.cycle_mode"
  | "question.up"
  | "question.down"
  | "question.prev"
  | "question.next"
  | "question.choose"
  | "question.leave"
  | "permission.option_1"
  | "permission.option_2"
  | "permission.option_3"
  | "permission.option_4"
  | "permission.option_5"
  | "permission.option_6"
  | "permission.option_7"
  | "permission.option_8"
  | "permission.option_9"
  | "new_tab.up"
  | "new_tab.down"
  | "new_tab.confirm"
  | "new_tab.agent"
  | "new_tab.terminal"
  | "new_tab.diff"
  | "diff.up"
  | "diff.down"
  | "diff.first"
  | "diff.last"
  | "diff.half_up"
  | "diff.half_down"
  | "diff.page_up"
  | "diff.page_down"
  | "diff.next_file"
  | "diff.prev_file"
  | "diff.next_hunk"
  | "diff.prev_hunk"
  | "diff.jump_file"
  | "diff.toggle_file"
  | "diff.viewed"
  | "diff.search"
  | "diff.next_match"
  | "diff.prev_match"
  | "diff_search.confirm"
  | "diff_search.cancel"
  | "diff.stage_hunk"
  | "diff.stage_file"
  | "diff.commit"
  | "commit.send"
  | "commit.cancel"
  | "new_topic.cancel"
  | "sheet.submit"
  | "sheet.cancel"
  | "sheet.up"
  | "sheet.down"
  | "sheet.complete"
  | "picker.up"
  | "picker.down"
  | "picker.first"
  | "picker.last"
  | "picker.confirm"
  | "picker.cancel"
  | "mcp_form.save"
  | "rows.up"
  | "rows.down"
  | "rows.first"
  | "rows.last"
  | "rows.decrease"
  | "rows.increase"
  | "rows.edit";

/** A key the config bound with `tectr.bind`, by its position. */
export type BindId = `bind.${number}`;

/** What the config can listen to with `tectr.on`. */
export type ConfigEvent = "scheme" | "focus" | "session" | "window";

export interface KeyAction {
  id: ActionId;
  bindings: Binding[];
}

export interface Settings {
  path: string;
  appearance: Appearance;
  keybinds: KeyAction[];
  sequence_timeout_ms: number;
  /** Keys from `tectr.bind`, in order. */
  binds: string[];
  /** What the config has handlers for. */
  events: ConfigEvent[];
  problems: string[];
}

/** What a handler or a bound key did. */
export interface Outcome {
  settings: Settings | null;
  actions: string[];
  notices: string[];
}

export const MAC = /mac/i.test(navigator.platform);

let current: Settings | null = null;
let actions = new Map<ActionId | BindId, Pick<KeyAction, "bindings">>();
const subscribers = new Set<() => void>();

function apply(next: Settings) {
  current = next;
  actions = new Map<ActionId | BindId, Pick<KeyAction, "bindings">>(
    next.keybinds.map((action) => [action.id, action]),
  );
  next.binds.forEach((key, index) => {
    actions.set(`bind.${index}`, { bindings: [{ key, hold_ms: 0, repeat: false }] });
  });
  showAppearance(next.appearance);
  for (const notify of subscribers) notify();
}

/** Something about the config changed that the settings themselves don't show. */
function changed() {
  if (current) current = { ...current };
  for (const notify of subscribers) notify();
}

/** Runs whenever the config was read again, after it applies. */
const reloadListeners = new Set<() => void>();

export function onConfigReload(listener: () => void): () => void {
  reloadListeners.add(listener);
  return () => reloadListeners.delete(listener);
}

/** Reads the settings, and follows the config from then on. It listens before reading, so
 * no change is missed. */
export async function startSettings() {
  await listen<Settings>("settings-changed", (event) => {
    // The config decides again, over anything a menu changed meanwhile.
    clearToggles();
    apply(event.payload);
    for (const listener of reloadListeners) listener();
  });
  await listen<string[]>("config-toasts", (event) => {
    for (const text of event.payload) notify(text);
  });
  apply(await invoke<Settings>("settings"));
  for (const text of await invoke<string[]>("config_toasts")) notify(text);
}

/** Whether the config listens to an event, so nothing is sent that nobody hears. */
export const handles = (event: ConfigEvent) => current?.events.includes(event) ?? false;

/** Applies what a handler did: its settings, and its toasts. Its actions are the caller's
 * to run, since only the app knows how. */
function applyOutcome(outcome: Outcome): string[] {
  if (outcome.settings) apply(outcome.settings);
  for (const text of outcome.notices) notify(text);
  return outcome.actions;
}

/** Tells the config something happened. Returns the global actions it asked for. */
export async function sendEvent(event: ConfigEvent, context: unknown): Promise<string[]> {
  if (!handles(event)) return [];
  return applyOutcome(await invoke<Outcome>("config_event", { event, context }));
}

/** Runs what the config bound to a key. Returns the global actions it asked for. */
export async function runBind(index: number, context: unknown): Promise<string[]> {
  return applyOutcome(await invoke<Outcome>("config_key", { index, context }));
}

/** How many keys the config bound. */
export const bindCount = () => current?.binds.length ?? 0;

/** Rejects with a message written to be shown as is. */
export const openConfig = () => invoke<void>("open_config");

/** Rejects with a message written to be shown as is. */
export const revealConfig = () => invoke<void>("reveal_config");

/** The settings, kept current. Null only until the first read comes back. */
export function useSettings(): Settings | null {
  return useSyncExternalStore(
    (notify) => {
      subscribers.add(notify);
      return () => subscribers.delete(notify);
    },
    () => current,
  );
}

function toggle(id: string, value: boolean | string) {
  toggleValue(id, value);
  changed();
}

export const showsSteps = () => shownValue("conversation.steps") === "shown";

export const toggleSteps = () => toggle("conversation.steps", showsSteps() ? "folded" : "shown");

export const diffWraps = () => shownValue("diff.wrap") === true;

export const toggleDiffWrap = () => toggle("diff.wrap", !diffWraps());

export const diffShowsFiles = () => shownValue("diff.file_list") !== false;

export const toggleDiffFiles = () => toggle("diff.file_list", !diffShowsFiles());

/** What a new diff compares. */
export const diffDefaultScope = (): "uncommitted" | "branch" =>
  shownValue("diff.default_scope") === "branch" ? "branch" : "uncommitted";

/** Says what just happened, for as long as the settings keep a toast up. */
export const notify = (text: string) =>
  showToast(text, Number(shownValue("general.toast_duration") ?? TOAST_SECONDS));

export const vimOn = () => shownValue("vim.enabled") === true;

/** How an action's first key is shown, or undefined when it has none. */
export function keysLabel(id: ActionId): string | undefined {
  const binding = actions.get(id)?.bindings[0];
  return binding && bindingLabel(binding);
}

export function bindingLabel(binding: Binding): string {
  return formatBinding(binding, MAC);
}

/** A tooltip that names the key, when there is one. */
export function titled(text: string, id: ActionId): string {
  const keys = keysLabel(id);
  return keys ? `${text} (${keys})` : text;
}

// The contexts whose actions run while typing in a text field. Anywhere else, a key
// without a modifier in a text field is just typing.
const TEXT_CONTEXTS = new Set([
  "composer",
  "sheet",
  // Lists you search by typing, like importing a conversation, move from their search box.
  "picker",
  "mcp_form",
  "diff_search",
  "commit",
]);

interface KeyEventLike extends KeyPress {
  repeat: boolean;
  isTrusted: boolean;
  defaultPrevented: boolean;
  target: EventTarget | null;
  preventDefault(): void;
}

export const isTextField = (target: EventTarget | null) =>
  target instanceof HTMLInputElement || target instanceof HTMLTextAreaElement;

/** The keys pressed so far that a sequence could still use, the latest last. */
let pressed: KeyPress[] = [];
let pressedOn: EventTarget | null = null;
let pressedTimer: ReturnType<typeof setTimeout> | undefined;

function forgetPressed() {
  clearTimeout(pressedTimer);
  pressed = [];
}

function remember(event: KeyboardEvent) {
  // A sequence is pressed in one place. "g" in a text box, then moving out of it, isn't half of one.
  if (event.target !== pressedOn) forgetPressed();
  pressedOn = event.target;
  clearTimeout(pressedTimer);
  pressed = [...pressed.slice(-7), event];
  pressedTimer = setTimeout(forgetPressed, sequenceTimeout());
}

export function sequenceTimeout(): number {
  return current?.sequence_timeout_ms ?? 1000;
}

type Match = { binding: Binding; state: "full" | "prefix" };

const stateOf = (key: string, event: KeyPress) =>
  isSequence(key) ? sequenceState(key, pressed, MAC) : chordMatches(key, event, MAC) ? "full" : null;

/** Whether a key can fire from a text field at all. A key that types only does in the
 * contexts made for it, and never as part of a sequence, because the first key would have
 * to be held back from the text box to find out. */
function worksWhileTyping(key: string, id: ActionId | BindId): boolean {
  if (!key.split(" ").some(isBareChord)) return true;
  return !isSequence(key) && TEXT_CONTEXTS.has(id.split(".")[0]);
}

/** How a text box in a list takes the list's keys: all of them, or, while it's typing, only
 * those that don't type, like the arrows. */
type InBox = { typing: boolean };

function bindingFor(event: KeyEventLike, id: ActionId | BindId, inBox?: InBox): Match | undefined {
  // A focused button already answers to these, and that has to keep working for
  // people moving through buttons with the keyboard.
  const onButton =
    event.target instanceof HTMLButtonElement &&
    (event.key === "Enter" || event.key === " ") &&
    !event.metaKey &&
    !event.ctrlKey &&
    !event.altKey;
  if (onButton) return undefined;
  const typing = isTextField(event.target);
  const terminal = inTerminal(event.target);
  let waiting: Match | undefined;
  for (const binding of actions.get(id)?.bindings ?? []) {
    if (inBox) {
      if (inBox.typing && typesText(binding.key)) continue;
    } else if (typing && !worksWhileTyping(binding.key, id)) continue;
    // Shells and editors use every other key, Ctrl and Esc included.
    if (terminal && !usesCommand(binding.key)) continue;
    const state = stateOf(binding.key, event);
    if (state === "full") return { binding, state };
    if (state === "prefix") waiting ??= { binding, state };
  }
  return waiting;
}

let holdTimer: ReturnType<typeof setTimeout> | undefined;

function cancelHold() {
  clearTimeout(holdTimer);
  holdTimer = undefined;
}

// macOS doesn't report a key coming up while Command is down, so a held Command shortcut
// is only cancelled early by letting go of Command.
window.addEventListener("keyup", cancelHold, true);
window.addEventListener("blur", () => {
  cancelHold();
  forgetPressed();
});
// This runs before every other listener, so a press is remembered by the time they ask.
window.addEventListener(
  "keydown",
  (event) => {
    // WebKit hands any key the page didn't prevent back to AppKit, where Esc ends full screen.
    // Dialogs and lists still close on it: neither they nor Base UI check defaultPrevented for Esc.
    if (event.key === "Escape") event.preventDefault();
    if (event.repeat || !event.isTrusted) return;
    cancelHold();
    if (chordOf(event, MAC)) remember(event);
  },
  true,
);

/** The press that has run an action. Each press runs one, which is how a global key wins
 * over a local one, and how pointing at a sidebar row takes A from a permission request. */
let claimed: Event | null = null;

const nativeOf = (event: KeyEventLike) =>
  ("nativeEvent" in event ? event.nativeEvent : event) as Event;

/** Runs the action if this press completes one of its keys, and says whether it ran. A key
 * that only starts a sequence is held back and returns false, so that other actions still
 * get to see it: the second G of gg also starts gt, and has to reach gg regardless.
 * Keys sent by `remapNative` aren't people pressing them, so they pass straight through. */
export function act(
  event: KeyEventLike,
  id: ActionId | BindId,
  run: () => void,
  inBox?: InBox,
): boolean {
  if (!event.isTrusted || claimed === nativeOf(event)) return false;
  const match = bindingFor(event, id, inBox);
  if (!match) return false;
  event.preventDefault();
  if (match.state === "prefix") return false;
  claimed = nativeOf(event);
  forgetPressed();
  const { binding } = match;
  if (binding.hold_ms > 0) {
    if (!event.repeat) holdTimer = setTimeout(run, binding.hold_ms);
  } else if (!event.repeat || binding.repeat) {
    run();
  }
  return true;
}

/** Whether an action has already run for this press. */
export const isClaimed = (event: KeyEventLike) => claimed === nativeOf(event);

/** Takes a press for something that isn't an action, like vim in a text box, so no action
 * runs for it after. */
export function claim(event: KeyEventLike) {
  claimed = nativeOf(event);
  forgetPressed();
}

/** Puts a Base UI list or dialog under the settings. It understands only its own keys, so
 * a bound key is sent on as the one it expects, and its own key does nothing if it's no
 * longer bound. Use it while capturing, so nothing inside sees the original press. */
export function remapNative(event: ReactKeyboardEvent, map: [ActionId, string][]) {
  if (!event.isTrusted) return;
  const plain = !event.metaKey && !event.ctrlKey && !event.altKey && !event.shiftKey;
  const target = event.target;
  for (const [id, native] of map) {
    const match = bindingFor(event, id);
    if (!match) continue;
    const already = match.state === "full" && plain && event.key === native;
    const { hold_ms, repeat } = match.binding;
    if (already && hold_ms === 0 && (repeat || !event.repeat)) return;
    event.stopPropagation();
    act(event, id, () => {
      target.dispatchEvent(new KeyboardEvent("keydown", { key: native, bubbles: true, cancelable: true }));
    });
    return;
  }
  if (plain && map.some(([, native]) => event.key === native)) {
    event.preventDefault();
    event.stopPropagation();
  }
}

/** The keys of a text box where Enter would otherwise add a line. */
export function textBoxKey(
  event: ReactKeyboardEvent,
  send: [ActionId, () => void],
  newline: ActionId,
  back: [ActionId, () => void],
) {
  // Enter also confirms an IME composition, which must not send.
  if (event.nativeEvent.isComposing) return;
  if (act(event, send[0], send[1])) return;
  // This goes through the editing commands so that undo still works.
  if (act(event, newline, () => document.execCommand("insertText", false, "\n"))) return;
  if (act(event, back[0], back[1])) return;
  if (event.key === "Enter") event.preventDefault();
}
