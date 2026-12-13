// The order of the sidebar: devices in the order this app keeps for them, and each device's
// workspaces and topics in the daemon's order, with moves the daemon hasn't confirmed yet.

import type { Device } from "./engine";

/** `ids` with `id` taken out and put back at `index`, counted without it, as the daemon does. */
export function moved<T>(ids: readonly T[], id: T, index: number): T[] {
  const rest = ids.filter((other) => other !== id);
  if (rest.length === ids.length) return [...ids];
  const at = Math.max(0, Math.min(index, rest.length));
  return [...rest.slice(0, at), id, ...rest.slice(at)];
}

/** `items` in the order `ids` names them, with any it doesn't name after those, as they came. */
export function inOrder<T>(items: readonly T[], ids: readonly string[], key: (item: T) => string): T[] {
  const rank = new Map(ids.map((id, index) => [id, index]));
  const last = ids.length;
  return items
    .map((item, index) => ({ item, index, rank: rank.get(key(item)) ?? last }))
    .sort((a, b) => a.rank - b.rank || a.index - b.index)
    .map(({ item }) => item);
}

/** Whether two lists name the same items, in any order. */
function sameItems(a: readonly string[], b: readonly string[]): boolean {
  if (a.length !== b.length) return false;
  const set = new Set(a);
  return b.every((id) => set.has(id));
}

export const workspacesKey = (machineId: string) => `workspaces/${machineId}`;
export const topicsKey = (workspaceId: string) => `topics/${workspaceId}`;

/** Moves sent to a daemon and not back yet, each a list's key and the order it's going to have. */
export type Pending = ReadonlyMap<string, readonly string[]>;

/** The devices in `deviceOrder`, with every pending move shown as if it were done. */
export function arrange(devices: readonly Device[], deviceOrder: readonly string[], pending: Pending): Device[] {
  const ordered = inOrder(devices, deviceOrder, (device) => device.url);
  if (pending.size === 0) return ordered;
  const byId = <T extends { id: string }>(items: T[], key: string): T[] => {
    const order = pending.get(key);
    return order ? inOrder(items, order, (item) => item.id) : items;
  };
  return ordered.map((device) => {
    const { state } = device;
    if (!state) return device;
    const workspaces = byId(state.workspaces, workspacesKey(state.machine.id)).map((workspace) => ({
      ...workspace,
      topics: byId(workspace.topics, topicsKey(workspace.id)),
    }));
    return { ...device, state: { ...state, workspaces } };
  });
}

/** The pending moves still worth showing: the daemon hasn't caught up with them, and the list
 * still holds the same items, since one added or gone means the move can't be told apart. */
export function stillPending(devices: readonly Device[], pending: Pending): Pending {
  if (pending.size === 0) return pending;
  const actual = new Map<string, string[]>();
  for (const device of devices) {
    const { state } = device;
    if (!state) continue;
    actual.set(
      workspacesKey(state.machine.id),
      state.workspaces.map((workspace) => workspace.id),
    );
    for (const workspace of state.workspaces) {
      actual.set(
        topicsKey(workspace.id),
        workspace.topics.map((topic) => topic.id),
      );
    }
  }
  const kept = new Map<string, readonly string[]>();
  for (const [key, order] of pending) {
    const now = actual.get(key);
    const caughtUp = now && now.every((id, index) => order[index] === id);
    if (now && !caughtUp && sameItems(now, order)) kept.set(key, order);
  }
  return kept.size === pending.size ? pending : kept;
}

/** Where an item being dragged goes among the others: past every one whose middle it's below.
 * `middles` are every item's, its own included at `from`. */
export function dropIndex(middles: readonly number[], from: number, middle: number): number {
  return middles.filter((other, index) => index !== from && other < middle).length;
}

/** How far each item moves aside while the one at `from` is dragged to `index`, by the room
 * it takes up, `slot`. */
export function shifts(count: number, from: number, index: number, slot: number): number[] {
  return Array.from({ length: count }, (_, i) => {
    if (i < from && i >= index) return slot;
    if (i > from && i - 1 < index) return -slot;
    return 0;
  });
}

const STORAGE_KEY = "tectr.device-order";

/** Devices are this app's own list, so their order is kept here rather than by a daemon. */
export function loadDeviceOrder(): string[] {
  try {
    const kept: unknown = JSON.parse(localStorage.getItem(STORAGE_KEY) ?? "[]");
    return Array.isArray(kept) ? kept.filter((url): url is string => typeof url === "string") : [];
  } catch {
    return [];
  }
}

export function saveDeviceOrder(urls: readonly string[]) {
  localStorage.setItem(STORAGE_KEY, JSON.stringify(urls));
}
