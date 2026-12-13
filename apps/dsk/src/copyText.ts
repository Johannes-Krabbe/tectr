// Copy mode reads what's on screen as one plain text, so vim.ts can move through it as if it
// were a text box. This puts that text together the way it reads: runs of spaces collapse
// outside code, blocks start lines, table cells are apart by tabs. Every character remembers
// where it came from, so a place in the text is a place on screen again. It's pure, so it's
// tested on its own; domCopy.ts feeds it a page and the terminal feeds it rows.

/** Where a character came from: which of the sources, and where in it. Characters the
 * layout adds, like the line break between two blocks, came from nowhere and say -1. */
export interface FlatText {
  text: string;
  source: Int32Array;
  offset: Int32Array;
}

const COLLAPSIBLE = /[ \t\n\r\f]/;

export class TextBuilder {
  private chars: string[] = [];
  private sources: number[] = [];
  private offsets: number[] = [];
  /** The last character is a space that collapsing made, which a line's end drops. */
  private softSpace = false;

  private push(char: string, source: number, offset: number) {
    this.chars.push(char);
    this.sources.push(source);
    this.offsets.push(offset);
  }

  private get atLineStart() {
    const last = this.chars[this.chars.length - 1];
    return last === undefined || last === "\n";
  }

  /** Text from a source. Outside `pre`, whitespace collapses to one space, and none starts a line. */
  text(value: string, pre: boolean, source: number) {
    for (let at = 0; at < value.length; at++) {
      const char = value[at];
      if (pre) {
        if (char === "\r") continue;
        this.push(char, source, at);
        this.softSpace = false;
      } else if (COLLAPSIBLE.test(char)) {
        const last = this.chars[this.chars.length - 1];
        if (last === undefined || last === "\n" || last === " " || last === "\t") continue;
        this.push(" ", source, at);
        this.softSpace = true;
      } else {
        this.push(char, source, at);
        this.softSpace = false;
      }
    }
  }

  private dropSoftSpace() {
    if (!this.softSpace) return;
    this.chars.pop();
    this.sources.pop();
    this.offsets.pop();
    this.softSpace = false;
  }

  /** The edge of a block: what follows starts a line, unless one has just started. */
  lineBreak() {
    this.dropSoftSpace();
    if (!this.atLineStart) this.push("\n", -1, 0);
  }

  /** A line break that's there in the text, like `<br>`, even right after another. */
  hardBreak() {
    this.dropSoftSpace();
    this.push("\n", -1, 0);
  }

  /** Between two cells of a row. */
  cell() {
    this.dropSoftSpace();
    if (!this.atLineStart) this.push("\t", -1, 0);
  }

  /** Between two things side by side, like the parts of a row laid out in a line. */
  gap() {
    if (!this.atLineStart && !this.softSpace && this.chars[this.chars.length - 1] !== " ") {
      this.push(" ", -1, 0);
      this.softSpace = true;
    }
  }

  done(): FlatText {
    this.dropSoftSpace();
    while (this.chars[this.chars.length - 1] === "\n") {
      this.chars.pop();
      this.sources.pop();
      this.offsets.pop();
    }
    return {
      text: this.chars.join(""),
      source: Int32Array.from(this.sources),
      offset: Int32Array.from(this.offsets),
    };
  }
}

/** Where the next match of `query` starts, looking forward from just after `from` or back
 * from just before it, and going round the end. Lowercase matches either case, as Vim's
 * smartcase does. */
export function findMatch(
  text: string,
  query: string,
  from: number,
  backward: boolean,
): { at: number; wrapped: boolean } | null {
  if (!query) return null;
  const folded = query === query.toLowerCase();
  const haystack = folded ? text.toLowerCase() : text;
  const needle = folded ? query.toLowerCase() : query;
  if (backward) {
    const before = from - 1 >= 0 ? haystack.lastIndexOf(needle, from - 1) : -1;
    if (before >= 0) return { at: before, wrapped: false };
    const last = haystack.lastIndexOf(needle);
    return last >= 0 ? { at: last, wrapped: true } : null;
  }
  const after = haystack.indexOf(needle, from + 1);
  if (after >= 0) return { at: after, wrapped: false };
  const first = haystack.indexOf(needle);
  return first >= 0 ? { at: first, wrapped: true } : null;
}

/** The index of the last item whose key is at most `target`, or -1, for keys that only grow. */
export function lastAtMost(count: number, key: (index: number) => number, target: number): number {
  let low = 0;
  let high = count - 1;
  let found = -1;
  while (low <= high) {
    const mid = (low + high) >> 1;
    if (key(mid) <= target) {
      found = mid;
      low = mid + 1;
    } else {
      high = mid - 1;
    }
  }
  return found;
}

/** What copying puts on the clipboard. Lines don't end in a line break, so pasting one into
 * a shell doesn't run it. */
export const clipboardText = (yanked: string) => yanked.replace(/\n$/, "");

/** A few words for what was copied. */
export function copiedNote(text: string): string {
  const lines = text.split("\n").length;
  if (lines > 1) return `Copied ${lines} lines`;
  const chars = [...text].length;
  return `Copied ${chars} ${chars === 1 ? "character" : "characters"}`;
}
