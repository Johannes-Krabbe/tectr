// Copy mode over a terminal: its scrollback and screen as text, a row a line, except that a
// row the terminal wrapped carries on the line before it, so a long command copies as one.
// The cursor and the selection are xterm.js's own selection.

import type { IBufferLine, Terminal } from "@xterm/xterm";
import type { CopySurface, ScreenPlace, Selection } from "./copyMode";
import { lastAtMost } from "./copyText";

interface Rows {
  text: string;
  /** Where each row of the buffer starts in the text. */
  starts: number[];
}

function read(term: Terminal): Rows {
  const buffer = term.buffer.active;
  const parts: string[] = [];
  const starts: number[] = [];
  let length = 0;
  for (let row = 0; row < buffer.length; row++) {
    const line = buffer.getLine(row);
    const wraps = buffer.getLine(row + 1)?.isWrapped ?? false;
    // A wrapped row's trailing spaces are part of the line it carries on.
    const text = line?.translateToString(!wraps) ?? "";
    starts.push(length);
    parts.push(text);
    length += text.length;
    if (!wraps) {
      parts.push("\n");
      length += 1;
    }
  }
  // The empty rows under the prompt aren't anything to go to.
  const text = parts.join("").replace(/\s+$/, "");
  return { text, starts };
}

// Only text that isn't ASCII can take a column other than one per character.
const ASCII = /^[\x00-\x7f]*$/;

/** The column of each character in a row, plus where the row's text ends. */
function columns(line: IBufferLine, cols: number): number[] {
  const out: number[] = [];
  for (let column = 0; column < cols; column++) {
    const cell = line.getCell(column);
    if (!cell || cell.getWidth() === 0) continue;
    const chars = cell.getChars() || " ";
    for (let unit = 0; unit < chars.length; unit++) out.push(column);
  }
  out.push(cols);
  return out;
}

export function terminalSurface(term: Terminal, root: HTMLElement): CopySurface {
  let rows: Rows | null = null;
  const current = () => (rows ??= read(term));
  const buffer = () => term.buffer.active;

  const rowOf = (index: number) => Math.max(0, lastAtMost(current().starts.length, (row) => current().starts[row], index));

  const rowText = (row: number) => {
    const { starts, text } = current();
    const end = row + 1 < starts.length ? starts[row + 1] : text.length;
    return text.slice(starts[row], end).replace(/\n$/, "");
  };

  /** Where a character is on the grid. */
  const place = (index: number): { row: number; column: number } => {
    const row = rowOf(index);
    const within = index - current().starts[row];
    const text = rowText(row);
    const line = buffer().getLine(row);
    if (ASCII.test(text) || !line) return { row, column: Math.min(within, term.cols) };
    const map = columns(line, term.cols);
    return { row, column: within < map.length ? map[within] : term.cols };
  };

  /** The character at a place on the grid, or the end of its row's text. */
  const indexAt = (row: number, column: number): number => {
    const { starts, text } = current();
    const clamped = Math.max(0, Math.min(row, starts.length - 1));
    const start = starts[clamped] ?? 0;
    const own = rowText(clamped);
    const line = buffer().getLine(clamped);
    let within = Math.min(column, Math.max(0, own.length - 1));
    if (!ASCII.test(own) && line) {
      const map = columns(line, term.cols);
      within = Math.max(0, lastAtMost(map.length - 1, (unit) => map[unit], column));
      within = Math.min(within, Math.max(0, own.length - 1));
    }
    return Math.min(start + within, Math.max(0, text.length - 1));
  };

  const reveal = (row: number) => {
    const top = buffer().viewportY;
    if (row < top) term.scrollToLine(row);
    else if (row >= top + term.rows) term.scrollToLine(row - term.rows + 1);
  };

  return {
    root,
    text: () => current().text,
    start() {
      // Where the shell's cursor is, as in tmux, unless the view is scrolled away from it.
      const { baseY, viewportY, cursorX, cursorY } = buffer();
      if (viewportY === baseY) return indexAt(baseY + cursorY, cursorX);
      return indexAt(viewportY + term.rows - 1, 0);
    },
    show(selection: Selection, cursor: number) {
      const from = place(selection.start);
      if (selection.end <= selection.start) {
        // An empty line has no character to select, so its first cell stands for the cursor.
        term.select(from.column, from.row, 1);
      } else {
        const to = place(selection.end);
        // The end of a row's text is the start of the next row when the selection goes on.
        const length = (to.row - from.row) * term.cols + to.column - from.column;
        term.select(from.column, from.row, Math.max(1, length));
      }
      reveal(place(cursor).row);
    },
    screen(where: ScreenPlace) {
      const top = buffer().viewportY;
      const row =
        where === "top" ? top : where === "middle" ? top + Math.floor(term.rows / 2) : top + term.rows - 1;
      return indexAt(row, 0);
    },
    scroll(cursor: number, pages: number) {
      const { row, column } = place(cursor);
      const by = Math.round(term.rows * pages);
      term.scrollLines(by);
      return indexAt(row + by, column);
    },
    watch(changed: () => void) {
      let timer: ReturnType<typeof setTimeout> | undefined;
      const written = term.onWriteParsed(() => {
        rows = null;
        timer ??= setTimeout(() => {
          timer = undefined;
          changed();
        }, 100);
      });
      return () => {
        written.dispose();
        clearTimeout(timer);
      };
    },
    clear() {
      // A closed tab's terminal is already disposed, with nothing left to clear.
      if (term.element?.isConnected) term.clearSelection();
    },
  };
}
