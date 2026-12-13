import assert from "node:assert/strict";
import { test } from "node:test";
import { clipboardText, copiedNote, findMatch, lastAtMost, TextBuilder } from "./copyText.ts";
import { initialState, readOnlyKey, selectionOf, type VimState } from "./vim.ts";

test("text outside code collapses its whitespace, and no line starts or ends with a space", () => {
  const builder = new TextBuilder();
  builder.text("  Hello,\n   world  ", false, 0);
  builder.lineBreak();
  builder.text("  next ", false, 1);
  assert.equal(builder.done().text, "Hello, world\nnext");
});

test("code keeps its spaces and lines", () => {
  const builder = new TextBuilder();
  builder.text("Run:", false, 0);
  builder.lineBreak();
  builder.text("  a\r\n\n  b", true, 1);
  builder.lineBreak();
  assert.equal(builder.done().text, "Run:\n  a\n\n  b");
});

test("blocks start lines once, breaks always add one, and cells are apart by tabs", () => {
  const builder = new TextBuilder();
  builder.lineBreak();
  builder.text("one", false, 0);
  builder.lineBreak();
  builder.lineBreak();
  builder.text("two", false, 1);
  builder.hardBreak();
  builder.hardBreak();
  builder.text("three", false, 2);
  builder.lineBreak();
  builder.cell();
  builder.text("a ", false, 3);
  builder.cell();
  builder.text("b", false, 4);
  assert.equal(builder.done().text, "one\ntwo\n\nthree\na\tb");
});

test("things side by side are apart by one space", () => {
  const builder = new TextBuilder();
  builder.gap();
  builder.text("Read", false, 0);
  builder.gap();
  builder.gap();
  builder.text(" file.ts", false, 1);
  builder.gap();
  assert.equal(builder.done().text, "Read file.ts");
});

test("every character knows where it came from, and what the layout added comes from nowhere", () => {
  const builder = new TextBuilder();
  builder.text(" ab  c", false, 0);
  builder.lineBreak();
  builder.text("d", false, 1);
  const flat = builder.done();
  assert.equal(flat.text, "ab c\nd");
  assert.deepEqual([...flat.source], [0, 0, 0, 0, -1, 1]);
  assert.deepEqual([...flat.offset].filter((_, at) => flat.source[at] >= 0), [1, 2, 3, 5, 0]);
});

test("search goes past the cursor, round the end, and ignores case for lowercase", () => {
  const text = "Alpha beta alpha";
  assert.deepEqual(findMatch(text, "alpha", 0, false), { at: 11, wrapped: false });
  assert.deepEqual(findMatch(text, "alpha", 11, false), { at: 0, wrapped: true });
  assert.deepEqual(findMatch(text, "Alpha", 0, false), { at: 0, wrapped: true });
  assert.deepEqual(findMatch(text, "alpha", 11, true), { at: 0, wrapped: false });
  assert.deepEqual(findMatch(text, "alpha", 0, true), { at: 11, wrapped: true });
  assert.equal(findMatch(text, "gamma", 0, false), null);
  assert.equal(findMatch(text, "", 0, false), null);
});

test("the last item at most a value is found by halves", () => {
  const keys = [0, 10, 10, 20, 30];
  assert.equal(lastAtMost(keys.length, (at) => keys[at], 15), 2);
  assert.equal(lastAtMost(keys.length, (at) => keys[at], -1), -1);
  assert.equal(lastAtMost(keys.length, (at) => keys[at], 99), 4);
  assert.equal(lastAtMost(0, () => 0, 5), -1);
});

test("lines go to the clipboard without the line break a shell would run", () => {
  assert.equal(clipboardText("ls -la\n"), "ls -la");
  assert.equal(clipboardText("a\nb"), "a\nb");
  assert.equal(copiedNote("a\nb"), "Copied 2 lines");
  assert.equal(copiedNote("x"), "Copied 1 character");
  assert.equal(copiedNote("word"), "Copied 4 characters");
});

/** Presses keys in copy mode over text with the cursor at |, and returns where the cursor
 * is, what's selected and what was copied. */
function press(start: string, keys: string) {
  const text = start.replace("|", "");
  let cursor = start.indexOf("|");
  let state: VimState = initialState("normal");
  let yanked: string | undefined;
  let left = false;
  for (const key of keys.match(/<[A-Za-z]+>|./gsu) ?? []) {
    const result = readOnlyKey(state, key, text, cursor, 0);
    if (!result.handled) {
      left = true;
      break;
    }
    state = result.state;
    cursor = result.cursor;
    if (result.yank) yanked = result.yank.text;
  }
  const { start: from, end } = selectionOf(state, text, cursor);
  return { cursor, mode: state.mode, selected: text.slice(from, end), yanked, left };
}

test("copy mode moves and selects with vim's keys", () => {
  assert.equal(press("|one two\nthree four", "wv$").selected, "two");
  assert.equal(press("|one two\nthree four", "jVk").selected, "one two\nthree four");
  assert.equal(press("one |two three", "viw").selected, "two");
  assert.equal(press("|a\nb\nc\nd", "2j").cursor, 4);
  assert.equal(press("|one two", "fwvl").selected, "wo");
});

test("y copies what's selected, and yanking with a motion works too", () => {
  assert.equal(press("one |two three", "viwy").yanked, "two");
  assert.equal(press("|one\ntwo", "Vjy").yanked, "one\ntwo\n");
  assert.equal(press("|one\ntwo", "yy").yanked, "one\n");
  assert.equal(press("one |two three", "yiw").yanked, "two");
});

test("what would edit or start typing does nothing", () => {
  for (const keys of ["x", "dd", "p", "u", "i", "a", "o", "J", "~", "vd", "vc", "rx"]) {
    const after = press("one |two", keys);
    assert.equal(after.yanked, undefined, keys);
    assert.equal(after.mode === "insert", false, keys);
  }
  assert.equal(press("one |two", "x").cursor, 4);
  assert.equal(press("one |two", "vd").mode, "visual");
});

test("Esc ends visual mode first, then copy mode", () => {
  assert.equal(press("one |two", "v<Esc>").mode, "normal");
  assert.equal(press("one |two", "v<Esc>").left, false);
  assert.equal(press("one |two", "v<Esc><Esc>").left, true);
});
