import assert from "node:assert/strict";
import { test } from "node:test";
import { rememberCaret, restoreCaret } from "./carets.ts";

function box(value: string, start = 0, end = start, direction: string | null = "none") {
  return {
    value,
    selectionStart: start,
    selectionEnd: end,
    selectionDirection: direction,
    setSelectionRange(from: number, to: number, way?: string) {
      this.selectionStart = from;
      this.selectionEnd = to;
      this.selectionDirection = way ?? "none";
    },
  };
}

test("a new box for the same draft gets the caret back", () => {
  rememberCaret("a", box("hello world", 5));
  const next = box("hello world");
  restoreCaret("a", next);
  assert.equal(next.selectionStart, 5);
  assert.equal(next.selectionEnd, 5);
});

test("a selection comes back with its direction", () => {
  rememberCaret("b", box("hello world", 2, 7, "backward"));
  const next = box("hello world");
  restoreCaret("b", next);
  assert.deepEqual([next.selectionStart, next.selectionEnd, next.selectionDirection], [2, 7, "backward"]);
});

test("a draft that got shorter keeps the caret inside it", () => {
  rememberCaret("c", box("hello world", 11));
  const next = box("hi");
  restoreCaret("c", next);
  assert.equal(next.selectionStart, 2);
});

test("each draft has its own caret, and one never seen is left alone", () => {
  rememberCaret("d", box("one", 1));
  rememberCaret("e", box("two", 3));
  const d = box("one");
  restoreCaret("d", d);
  assert.equal(d.selectionStart, 1);
  const unseen = box("three", 4);
  restoreCaret("never", unseen);
  assert.equal(unseen.selectionStart, 4);
});
