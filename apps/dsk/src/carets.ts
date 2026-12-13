/** Where the caret was in a text box, so it can be put back there. */
export type Caret = { start: number; end: number; direction: "forward" | "backward" | "none" };

/** The part of a text box this needs, so it can be tested without a page. */
type Box = {
  value: string;
  selectionStart: number;
  selectionEnd: number;
  selectionDirection: string | null;
  setSelectionRange(start: number, end: number, direction?: "forward" | "backward" | "none"): void;
};

// A tab's pane is made again each time it's shown, and with it a new box that starts at the
// front. The caret is this window's own view of a draft, so it's kept here, not by the daemon.
const carets = new Map<string, Caret>();

export function rememberCaret(key: string, box: Box) {
  const direction = box.selectionDirection;
  carets.set(key, {
    start: box.selectionStart,
    end: box.selectionEnd,
    direction: direction === "forward" || direction === "backward" ? direction : "none",
  });
}

/** Puts the caret back where it was. The text may have changed meanwhile, on another device,
 * so it stays inside what's there now. */
export function restoreCaret(key: string, box: Box) {
  const caret = carets.get(key);
  if (!caret) return;
  const length = box.value.length;
  box.setSelectionRange(Math.min(caret.start, length), Math.min(caret.end, length), caret.direction);
}
