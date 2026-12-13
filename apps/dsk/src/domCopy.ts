// Copy mode over a pane drawn as a page: a transcript, a task's output or a diff. Its text is
// read off what's rendered, so it's what you see: folded steps and closed details aren't in
// it, nor is anything you couldn't select with the mouse, like a diff's line numbers. The
// selection is the page's own, so it looks like selecting with the mouse and copies the same.

import type { CopyMode, CopySurface, ScreenPlace, Selection } from "./copyMode";
import { type FlatText, lastAtMost, TextBuilder } from "./copyText";

/** Things that hold no text to copy, or whose text isn't what's shown. */
const SKIPPED = new Set([
  "BUTTON",
  "INPUT",
  "TEXTAREA",
  "SELECT",
  "SCRIPT",
  "STYLE",
  "TEMPLATE",
  "NOSCRIPT",
  "IMG",
  "VIDEO",
  "CANVAS",
  "svg",
]);

interface Page {
  flat: FlatText;
  nodes: Text[];
}

const preserves = (style: CSSStyleDeclaration) =>
  style.whiteSpace.startsWith("pre") || style.whiteSpace === "break-spaces";

/** Children of these sit side by side, so they're apart by a space rather than lines. */
function sideBySide(style: CSSStyleDeclaration): boolean {
  const { display } = style;
  if (display === "grid" || display === "inline-grid") return true;
  return (display === "flex" || display === "inline-flex") && style.flexDirection.startsWith("row");
}

function read(root: HTMLElement): Page {
  const builder = new TextBuilder();
  const nodes: Text[] = [];
  const walk = (parent: Element, pre: boolean, row: boolean) => {
    // A closed details shows only its summary.
    const closed = parent instanceof HTMLDetailsElement && !parent.open;
    for (const child of parent.childNodes) {
      if (child instanceof Text) {
        if (!child.data || closed) continue;
        nodes.push(child);
        builder.text(child.data, pre, nodes.length - 1);
        continue;
      }
      if (!(child instanceof Element)) continue;
      if (closed && child.tagName !== "SUMMARY") continue;
      if (SKIPPED.has(child.tagName) || child.getAttribute("aria-hidden") === "true") continue;
      if (child.tagName === "BR") {
        builder.hardBreak();
        continue;
      }
      const style = getComputedStyle(child);
      const { display } = style;
      if (display === "none" || style.visibility === "hidden") continue;
      if (style.userSelect === "none" || style.webkitUserSelect === "none") continue;
      const inside = (): void => walk(child, preserves(style), sideBySide(style));
      if (display === "contents") {
        walk(child, pre, row);
      } else if (row) {
        builder.gap();
        inside();
        builder.gap();
      } else if (display === "table-cell") {
        builder.cell();
        inside();
      } else if (display.startsWith("inline") || display.startsWith("ruby")) {
        inside();
      } else {
        builder.lineBreak();
        inside();
        builder.lineBreak();
      }
    }
  };
  const style = getComputedStyle(root);
  walk(root, preserves(style), sideBySide(style));
  return { flat: builder.done(), nodes };
}

type Point = [Node, number];

export function domSurface(root: HTMLElement): CopySurface {
  let page: Page | null = null;
  const current = () => (page ??= read(root));

  const realBefore = (index: number): number => {
    const { source } = current().flat;
    for (let at = Math.min(index, source.length - 1); at >= 0; at--) if (source[at] >= 0) return at;
    return -1;
  };
  const realFrom = (index: number): number => {
    const { source } = current().flat;
    for (let at = Math.max(index, 0); at < source.length; at++) if (source[at] >= 0) return at;
    return -1;
  };
  const pointOf = (at: number, after: boolean): Point => {
    const { flat, nodes } = current();
    return [nodes[flat.source[at]], flat.offset[at] + (after ? 1 : 0)];
  };

  /** The place just before a character. */
  const before = (index: number): Point => {
    const { flat } = current();
    if (index < flat.text.length && flat.source[index] >= 0) return pointOf(index, false);
    const back = realBefore(index - 1);
    if (back >= 0) return pointOf(back, true);
    const ahead = realFrom(index);
    return ahead >= 0 ? pointOf(ahead, false) : [root, 0];
  };
  /** The place just after a character. */
  const after = (index: number): Point => {
    const { flat } = current();
    return flat.source[index] >= 0 ? pointOf(index, true) : before(index);
  };

  /** Where a character is drawn. One the layout added, like a line break, is drawn as a
   * sliver at the end of what's before it. */
  const rectOf = (index: number): DOMRect | null => {
    const { flat } = current();
    if (flat.text.length === 0) return null;
    const range = document.createRange();
    if (flat.source[index] >= 0) {
      const node = current().nodes[flat.source[index]];
      const offset = flat.offset[index];
      range.setStart(node, offset);
      range.setEnd(node, Math.min(offset + 1, node.length));
      const rects = [...range.getClientRects()].filter((rect) => rect.height > 0);
      // A character a line wraps after can have a second, empty rect on the next line.
      if (rects.length > 0) return rects[0];
    }
    const back = realBefore(index - 1);
    if (back < 0) {
      const ahead = realFrom(index);
      return ahead >= 0 && ahead !== index ? rectOf(ahead) : null;
    }
    const rect = rectOf(back);
    return rect && new DOMRect(rect.right, rect.top, 0, rect.height);
  };

  /** The part of the pane that's in view, less what floats over its bottom, like the
   * message box over a transcript. */
  const viewport = () => {
    const box = root.getBoundingClientRect();
    const covered = Number.parseFloat(root.style.getPropertyValue("--dock-height")) || 0;
    return { top: box.top, bottom: Math.max(box.top + 1, box.bottom - covered), left: box.left };
  };

  const count = () => current().flat.text.length;
  /** The last character whose top is at or above `y`. */
  const lastAtOrAbove = (y: number) =>
    lastAtMost(count(), (index) => rectOf(index)?.top ?? Number.NEGATIVE_INFINITY, y);

  const sameLine = (a: DOMRect, b: DOMRect) => Math.abs(a.top - b.top) < Math.min(a.height, b.height) / 2;

  /** The first character on the line drawn where `index` is. */
  const lineStartOf = (index: number): number => {
    const rect = rectOf(index);
    if (!rect) return index;
    let at = index;
    while (at > 0) {
      const prev = rectOf(at - 1);
      if (!prev || !sameLine(prev, rect) || current().flat.text[at - 1] === "\n") break;
      at--;
    }
    return at;
  };

  /** The character on the line drawn at `y` that's closest to `x`. */
  const at = (x: number, y: number): number => {
    const found = Math.max(0, lastAtOrAbove(y));
    const line = rectOf(found);
    if (!line) return found;
    let best = lineStartOf(found);
    let distance = Number.POSITIVE_INFINITY;
    const { text } = current().flat;
    for (let index = best; index < text.length; index++) {
      const rect = rectOf(index);
      if (!rect || !sameLine(rect, line)) break;
      const gap = Math.abs(rect.left + rect.width / 2 - x);
      if (gap < distance) {
        distance = gap;
        best = index;
      }
      if (text[index] === "\n") break;
    }
    return best;
  };

  /** Scrolls just enough to have a character in view, with a line to spare. */
  const reveal = (index: number) => {
    const rect = rectOf(index);
    if (!rect) return;
    const { top, bottom } = viewport();
    const spare = rect.height;
    if (rect.top < top + spare) root.scrollTop -= top + spare - rect.top;
    else if (rect.bottom > bottom - spare) root.scrollTop += rect.bottom - (bottom - spare);
  };

  // The cursor on an empty line has no character to select, so it's drawn instead.
  let caret: HTMLDivElement | null = null;
  let caretAt: number | null = null;
  const placeCaret = () => {
    if (caretAt === null) {
      caret?.remove();
      caret = null;
      return;
    }
    const rect = rectOf(caretAt);
    const { top, bottom } = viewport();
    if (!rect || rect.bottom < top || rect.top > bottom) {
      if (caret) caret.hidden = true;
      return;
    }
    caret ??= document.body.appendChild(Object.assign(document.createElement("div"), { className: "copy-caret" }));
    caret.hidden = false;
    caret.style.left = `${rect.left}px`;
    caret.style.top = `${rect.top}px`;
    caret.style.height = `${rect.height}px`;
  };
  root.addEventListener("scroll", placeCaret);

  return {
    root,
    text: () => current().flat.text,
    start() {
      // The start of the last line in full view, where tmux starts too.
      const { bottom } = viewport();
      const last = lastAtMost(count(), (index) => rectOf(index)?.bottom ?? Number.NEGATIVE_INFINITY, bottom);
      return last < 0 ? 0 : lineStartOf(last);
    },
    show(selection: Selection, cursor: number, mode: CopyMode) {
      root.dataset.copy = mode;
      const empty = selection.end <= selection.start;
      const start = before(selection.start);
      const end = empty ? start : after(selection.end - 1);
      const [base, extent] = selection.backward ? [end, start] : [start, end];
      const chosen = document.getSelection();
      if (empty) chosen?.removeAllRanges();
      else chosen?.setBaseAndExtent(base[0], base[1], extent[0], extent[1]);
      reveal(cursor);
      caretAt = empty ? cursor : null;
      placeCaret();
    },
    screen(place: ScreenPlace) {
      const { top, bottom, left } = viewport();
      if (place === "top") return lineStartOf(Math.min(count() - 1, lastAtOrAbove(top - 1) + 1));
      if (place === "middle") return lineStartOf(at(left, (top + bottom) / 2));
      const last = lastAtMost(count(), (index) => rectOf(index)?.bottom ?? Number.NEGATIVE_INFINITY, bottom);
      return lineStartOf(Math.max(0, last));
    },
    scroll(cursor: number, pages: number) {
      const rect = rectOf(cursor);
      if (!rect) return cursor;
      const { top, bottom } = viewport();
      const by = Math.round((bottom - top) * pages);
      const was = root.scrollTop;
      root.scrollTop += by;
      const scrolled = root.scrollTop - was;
      // The cursor goes as far as asked, and the view as far as it can, so near an end the
      // cursor moves on alone.
      const y = rect.top + rect.height / 2 + by - scrolled;
      return at(rect.left, Math.max(top + 1, Math.min(bottom - 1, y)));
    },
    watch(changed: () => void) {
      let timer: ReturnType<typeof setTimeout> | undefined;
      const observer = new MutationObserver(() => {
        page = null;
        // A message typing out changes every frame, and reading the page that often isn't needed.
        timer ??= setTimeout(() => {
          timer = undefined;
          changed();
        }, 100);
      });
      observer.observe(root, { subtree: true, childList: true, characterData: true });
      // Folding and unfolding change what's shown without changing the page's nodes.
      const toggled = () => {
        page = null;
        changed();
      };
      root.addEventListener("toggle", toggled, true);
      return () => {
        observer.disconnect();
        clearTimeout(timer);
        root.removeEventListener("toggle", toggled, true);
      };
    },
    clear() {
      delete root.dataset.copy;
      document.getSelection()?.removeAllRanges();
      caret?.remove();
      caret = null;
      root.removeEventListener("scroll", placeCaret);
    },
  };
}
