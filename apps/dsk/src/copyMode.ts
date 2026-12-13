// Copy mode: moving a cursor through what a pane shows and selecting with Vim's keys, as in
// tmux, then copying with y. vim.ts does the moving, over the pane's text as one string, and
// anything that would edit is ignored, since what's shown can't be changed. A surface is what
// a pane offers: its text, and showing a cursor and a selection on it. domCopy.ts makes one
// for a transcript, a task's output and a diff, and terminalCopy.ts for a terminal.

import { invoke } from "@tauri-apps/api/core";
import { useSyncExternalStore } from "react";
import { clipboardText, copiedNote, findMatch } from "./copyText";
import { claim, notify } from "./keybinds";
import { inTerminal } from "./keys";
import { initialState, readOnlyKey, type Register, selectionOf, type VimMode, type VimState } from "./vim";
import { keyName, MODIFIERS, shareCopy } from "./VimBox";

export type CopyMode = Exclude<VimMode, "insert">;

export interface Selection {
  start: number;
  end: number;
  backward: boolean;
}

/** Where on screen a few motions go, rather than where in the text. */
export type ScreenPlace = "top" | "middle" | "bottom";

export interface CopySurface {
  /** What has the keyboard while copying. The keyboard going anywhere else ends it. */
  root: HTMLElement;
  text(): string;
  /** Where the cursor starts. */
  start(): number;
  /** Shows the selection, a single character for the cursor outside visual mode, and keeps
   * the cursor in view. */
  show(selection: Selection, cursor: number, mode: CopyMode): void;
  /** The start of the line at the top, middle or bottom of the view, for H, M and L. */
  screen(place: ScreenPlace): number;
  /** Scrolls by `pages` of the view, and says where the cursor lands to stay where it was on
   * screen, for Ctrl+D, Ctrl+U, Ctrl+F and Ctrl+B. */
  scroll(cursor: number, pages: number): number;
  /** Calls back when the text may have changed, until stopped. */
  watch(changed: () => void): () => void;
  clear(): void;
}

interface Copying {
  surface: CopySurface;
  vim: VimState;
  cursor: number;
  /** Typing a search, and which way it goes. */
  searching: { backward: boolean } | null;
  stopWatching: () => void;
  /** What had the keyboard before, like the message box, which gets it back after. */
  returnTo: HTMLElement | null;
}

/** What the bar shows. */
export interface CopyView {
  root: HTMLElement;
  mode: CopyMode;
  searching: { backward: boolean } | null;
}

let copying: Copying | null = null;
let view: CopyView | null = null;
let lastSearch: { query: string; backward: boolean } | null = null;
const subscribers = new Set<() => void>();

function publish() {
  view = copying && {
    root: copying.surface.root,
    mode: modeOf(copying.vim),
    searching: copying.searching,
  };
  for (const notify of subscribers) notify();
}

const modeOf = (state: VimState): CopyMode => (state.mode === "insert" ? "normal" : state.mode);

function draw() {
  if (!copying) return;
  const { surface, vim } = copying;
  const text = surface.text();
  // The text can have got shorter since, like a task's output starting over.
  copying.cursor = Math.max(0, Math.min(copying.cursor, Math.max(0, text.length - 1)));
  copying.vim = { ...vim, anchor: Math.min(vim.anchor, Math.max(0, text.length - 1)) };
  surface.show(selectionOf(copying.vim, text, copying.cursor), copying.cursor, modeOf(copying.vim));
}

export function startCopy(surface: CopySurface) {
  stopCopy();
  const before = document.activeElement;
  const returnTo =
    before instanceof HTMLElement && before !== document.body && !surface.root.contains(before) ? before : null;
  if (!surface.root.contains(document.activeElement)) surface.root.focus();
  copying = {
    surface,
    vim: initialState("normal"),
    cursor: surface.start(),
    searching: null,
    stopWatching: () => {},
    returnTo,
  };
  copying.stopWatching = surface.watch(draw);
  draw();
  publish();
}

/** Ends copy mode. Started from somewhere you were typing, like the message box or a question,
 * the keyboard goes back there, so you copy and carry on writing. */
export function stopCopy() {
  end(true);
}

function end(handBack: boolean) {
  if (!copying) return;
  const { surface, stopWatching, returnTo } = copying;
  copying = null;
  stopWatching();
  surface.clear();
  publish();
  const active = document.activeElement;
  const stillHere = !active || active === document.body || surface.root.contains(active);
  if (handBack && returnTo?.isConnected && stillHere) returnTo.focus();
}

/** Ends copying in a pane that went away, like a tab that was closed or switched from. */
function stopIfGone() {
  if (copying && !copying.surface.root.isConnected) stopCopy();
}

/** Puts the cursor somewhere a motion of copy mode's own found, which in visual mode moves
 * the selection's end. */
function moveTo(cursor: number) {
  if (!copying) return;
  copying.cursor = cursor;
  copying.vim = { ...copying.vim, pending: [], column: null };
  draw();
}

function copy(yanked: Register) {
  const text = clipboardText(yanked.text);
  shareCopy(yanked, text);
  invoke("write_clipboard", { text }).then(
    () => notify(copiedNote(text)),
    () => notify("Couldn't copy to the clipboard"),
  );
}

function search(query: string, backward: boolean) {
  if (!copying) return;
  const found = findMatch(copying.surface.text(), query, copying.cursor, backward);
  if (found) moveTo(found.at);
  else notify(`Nothing matches ${query}`);
}

/** Starts typing a search, with `/` forward and `?` back. */
function beginSearch(backward: boolean) {
  if (!copying) return;
  copying.searching = { backward };
  publish();
}

/** Ends typing a search, going to the match when there's a query. */
export function endSearch(query: string | null) {
  if (!copying?.searching) return;
  const { backward } = copying.searching;
  copying.searching = null;
  publish();
  const { root } = copying.surface;
  if (!root.contains(document.activeElement)) root.focus();
  if (!query) return;
  lastSearch = { query, backward };
  search(query, backward);
}

/** Copy mode's own keys, beyond what vim.ts moves with. */
function ownKey(key: string): boolean {
  if (!copying) return false;
  const { surface, cursor } = copying;
  const scroll = (pages: number) => moveTo(surface.scroll(cursor, pages));
  switch (key) {
    case "q":
    case "<C-c>":
      stopCopy();
      return true;
    case "/":
    case "?":
      beginSearch(key === "?");
      return true;
    case "n":
    case "N":
      if (lastSearch) search(lastSearch.query, key === "N" ? !lastSearch.backward : lastSearch.backward);
      return true;
    case "H":
      moveTo(surface.screen("top"));
      return true;
    case "M":
      moveTo(surface.screen("middle"));
      return true;
    case "L":
      moveTo(surface.screen("bottom"));
      return true;
    case "<C-d>":
      scroll(0.5);
      return true;
    case "<C-u>":
      scroll(-0.5);
      return true;
    case "<C-f>":
      scroll(1);
      return true;
    case "<C-b>":
      scroll(-1);
      return true;
  }
  return false;
}

function runKey(key: string) {
  if (!copying) return;
  const { surface, vim, cursor } = copying;
  if (vim.pending.length === 0 && ownKey(key)) return;
  const result = readOnlyKey(vim, key, surface.text(), cursor, Date.now());
  if (!result.handled) {
    // Esc with nothing to cancel.
    if (key === "<Esc>") stopCopy();
    return;
  }
  if (result.yank) {
    copy(result.yank);
    stopCopy();
    return;
  }
  const modeChanged = result.state.mode !== vim.mode;
  copying.vim = result.state;
  copying.cursor = result.cursor;
  draw();
  if (modeChanged) publish();
}

// Before everything else, so that while copying, keys reach nothing behind it: a key in a
// terminal would go to its shell, and in a transcript it would scroll. Cmd keys stay the
// app's, and so do Ctrl and Option keys copy mode doesn't use, like interrupting the agent,
// except in a terminal, where they'd reach the shell.
window.addEventListener(
  "keydown",
  (event) => {
    stopIfGone();
    if (!copying || event.isComposing || !event.isTrusted) return;
    if (event.target instanceof Element && event.target.closest(".copy-bar")) return;
    if (event.metaKey || MODIFIERS.has(event.key)) return;
    const key = event.key === "Enter" ? "<Enter>" : keyName(event);
    const used =
      key !== null &&
      (!(event.ctrlKey || event.altKey) || ["<C-c>", "<C-d>", "<C-u>", "<C-f>", "<C-b>", "<C-["].includes(key));
    if (!used && !inTerminal(event.target)) return;
    event.preventDefault();
    event.stopImmediatePropagation();
    claim(event);
    if (key === "<Enter>") {
      // As in tmux, Enter copies what's selected.
      if (copying.vim.mode !== "normal") runKey("y");
    } else if (key !== null && used) {
      runKey(key);
    }
  },
  true,
);

// Clicking, or the keyboard going elsewhere, hands things back to the mouse and the rest of
// the app. The bar is copy mode's own.
const outside = (target: EventTarget | null) =>
  !!copying &&
  target instanceof Node &&
  !copying.surface.root.contains(target) &&
  !(target instanceof Element && target.closest(".copy-bar"));

// The keyboard goes where the click or the focus says, not back to where copying started.
document.addEventListener("pointerdown", (event) => {
  if (!copying) return;
  if (event.target instanceof Element && event.target.closest(".copy-bar")) return;
  end(false);
}, true);
document.addEventListener("focusin", (event) => {
  if (outside(event.target)) end(false);
});

/** What copy mode shows now, for the bar. */
export function useCopyView(): CopyView | null {
  return useSyncExternalStore(
    (notify) => {
      subscribers.add(notify);
      return () => subscribers.delete(notify);
    },
    () => view,
  );
}

/** How the shown pane starts copy mode, for its key and the menu. Panes offer it while they're shown. */
let offered: (() => void) | null = null;

export function offerCopy(start: () => void): () => void {
  offered = start;
  // Called as the pane goes, after its page is gone.
  return () => {
    if (offered === start) offered = null;
    stopIfGone();
  };
}

/** Starts copy mode in the shown pane, or ends it, so its key goes both ways. */
export function startShownCopy() {
  if (copying) stopCopy();
  else offered?.();
}

/** The same from a menu, once the menu has closed and won't take the keyboard back. */
export function startCopyFromMenu() {
  requestAnimationFrame(startShownCopy);
}
