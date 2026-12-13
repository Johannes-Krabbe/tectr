import assert from "node:assert/strict";
import { test } from "node:test";
import type { DaemonState, Device, Topic } from "./engine.ts";
import { arrange, dropIndex, inOrder, moved, shifts, stillPending, topicsKey, workspacesKey } from "./order.ts";

test("moving puts an item at an index counted without it, like the daemon does", () => {
  assert.deepEqual(moved(["a", "b", "c"], "a", 2), ["b", "c", "a"]);
  assert.deepEqual(moved(["a", "b", "c"], "c", 0), ["c", "a", "b"]);
  assert.deepEqual(moved(["a", "b", "c"], "b", 9), ["a", "c", "b"]);
  assert.deepEqual(moved(["a", "b"], "z", 0), ["a", "b"]);
});

test("items the order doesn't name come after those it does, as they were", () => {
  const items = ["d", "a", "b", "c"];
  assert.deepEqual(
    inOrder(items, ["c", "gone", "a"], (id) => id),
    ["c", "a", "d", "b"],
  );
});

test("a dragged item goes past every other whose middle it's below", () => {
  const middles = [10, 30, 50, 70];
  assert.equal(dropIndex(middles, 0, 10), 0);
  assert.equal(dropIndex(middles, 0, 55), 2);
  assert.equal(dropIndex(middles, 3, 5), 0);
  assert.equal(dropIndex(middles, 1, 40), 1);
});

test("the others move aside by the dragged item's room", () => {
  // Dragged from 1 to the end, the two after it move up.
  assert.deepEqual(shifts(4, 1, 3, 20), [0, 0, -20, -20]);
  // Dragged from 3 to 1, the two before it move down.
  assert.deepEqual(shifts(4, 3, 1, 20), [0, 20, 20, 0]);
  assert.deepEqual(shifts(4, 2, 2, 20), [0, 0, 0, 0]);
});

const topic = (id: string): Topic => ({ id, name: id, worktree_id: "", worktrees: [], sessions: [] });

function device(url: string, machine: string, workspaces: [string, string[]][]): Device {
  const state: DaemonState = {
    machine: { id: machine, name: machine },
    workspaces: workspaces.map(([id, topics]) => ({ id, name: id, path: `/${id}`, topics: topics.map(topic) })),
    approvals: [],
  };
  return { url, net: null, connection: { state: "online", stalled: false }, state, last_seen_ms: null };
}

const names = (devices: Device[]) =>
  devices.map((d) => [
    d.url,
    (d.state?.workspaces ?? []).map((w) => [w.id, w.topics.map((t) => t.id).join()].join(":")),
  ]);

test("the sidebar shows devices in this app's order and moves on their way as done", () => {
  const devices = [device("ws://a", "A", [["w1", ["t1", "t2"]], ["w2", []]]), device("ws://b", "B", [])];
  const pending = new Map([
    [workspacesKey("A"), ["w2", "w1"]],
    [topicsKey("w1"), ["t2", "t1"]],
  ]);
  assert.deepEqual(names(arrange(devices, ["ws://b"], pending)), [
    ["ws://b", []],
    ["ws://a", ["w2:", "w1:t2,t1"]],
  ]);
  // Nothing to arrange leaves the devices as they are.
  assert.equal(arrange(devices, [], new Map())[0], devices[0]);
});

test("a move stops showing once the daemon has it, or once its list changed", () => {
  const devices = [device("ws://a", "A", [["w1", ["t1", "t2"]], ["w2", ["t3"]]])];
  const pending = new Map([
    // Not there yet.
    [workspacesKey("A"), ["w2", "w1"]],
    // There.
    [topicsKey("w1"), ["t1", "t2"]],
    // A topic arrived meanwhile.
    [topicsKey("w2"), ["t4", "t3"]],
    // Its workspace is gone.
    [topicsKey("w9"), ["t9"]],
  ]);
  assert.deepEqual([...stillPending(devices, pending).keys()], [workspacesKey("A")]);
  const settled = new Map([[workspacesKey("A"), ["w2", "w1"]]]);
  assert.equal(stillPending(devices, settled), settled);
});
