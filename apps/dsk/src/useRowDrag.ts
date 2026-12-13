import { type PointerEvent as ReactPointerEvent, useEffect, useRef } from "react";
import { flushSync } from "react-dom";
import { dropIndex, shifts } from "./order";

/** What a drag puts where: the item marked `data-drag` and the index it goes to among its
 * siblings, counted without it. */
export interface Drop {
  kind: string;
  id: string;
  index: number;
}

/** How far the pointer goes before a press becomes a drag, so a click with a shaky hand is
 * still a click. */
const THRESHOLD_PX = 4;
/** How close to the list's top or bottom edge a drag scrolls it, and how fast at the edge. */
const EDGE_PX = 32;
const SCROLL_PX_PER_FRAME = 12;

interface Drag {
  pointerId: number;
  startY: number;
  startScroll: number;
  /** Where the pointer is now, which scrolling the list moves under it. */
  clientY: number;
  started: boolean;
  cancelled: boolean;
  list: HTMLElement;
  item: HTMLElement;
  siblings: HTMLElement[];
  from: number;
  /** Each sibling's top and middle, in the list's scrolled content. */
  tops: number[];
  middles: number[];
  heights: number[];
  /** How much room the dragged item takes, which the others move by to make it. */
  slot: number;
  index: number;
  frame: number;
  /** Stops listening for Escape, with the listener this drag added, since every render makes
   * a new one. */
  stopKeys: () => void;
}

/** Lets items be dragged into a new order among their siblings. An item is an element marked
 * `data-drag` with its kind and `data-drag-id`. A press picks it up on an element inside it,
 * or itself, marked `data-drag-handle` with the same kind. Its siblings are the elements of
 * that kind under the same parent. The others move aside while it's dragged, Escape puts it
 * back, and the click a drag ends with is swallowed. `list` is the element that scrolls. */
export function useRowDrag(list: () => HTMLElement | null, onDrop: (drop: Drop) => void) {
  const drag = useRef<Drag | null>(null);
  const dropTo = useRef(onDrop);
  dropTo.current = onDrop;

  const layout = (state: Drag) => {
    const dy = state.clientY + state.list.scrollTop - (state.startY + state.startScroll);
    const { tops, heights, from } = state;
    const last = tops.length - 1;
    // It stays within its siblings, since it can't leave them.
    const lowest = tops[0] - tops[from];
    const highest = tops[last] + heights[last] - (tops[from] + heights[from]);
    const moved = Math.max(lowest, Math.min(highest, dy));
    state.index = dropIndex(state.middles, from, state.middles[from] + moved);
    const aside = shifts(state.siblings.length, from, state.index, state.slot);
    state.siblings.forEach((sibling, i) => {
      const y = i === from ? moved : aside[i];
      sibling.style.transform = y ? `translateY(${y}px)` : "";
    });
  };

  /** Puts every row back where React has it, without sliding there, since the transition goes
   * first. */
  const settle = (state: Drag) => {
    cancelAnimationFrame(state.frame);
    state.stopKeys();
    state.list.classList.remove("drag-active");
    state.item.classList.remove("dragging");
    for (const sibling of state.siblings) sibling.style.transform = "";
  };

  const end = (dropped: boolean) => {
    const state = drag.current;
    if (!state) return;
    drag.current = null;
    if (!state.started) return;
    settle(state);
    // The click a drag ends with isn't one, wherever it lands.
    const swallow = (event: MouseEvent) => {
      event.stopPropagation();
      event.preventDefault();
    };
    window.addEventListener("click", swallow, { capture: true, once: true });
    setTimeout(() => window.removeEventListener("click", swallow, true));
    const { drag: kind, dragId: id } = state.item.dataset;
    if (dropped && !state.cancelled && kind && id && state.index !== state.from) {
      // The new order renders before the next paint, so nothing flickers back.
      flushSync(() => dropTo.current({ kind, id, index: state.index }));
    }
  };

  /** Escape puts it back, and letting go afterwards does nothing. */
  const onKey = (event: KeyboardEvent) => {
    const state = drag.current;
    if (event.key !== "Escape" || !state) return;
    event.preventDefault();
    event.stopPropagation();
    state.cancelled = true;
    settle(state);
  };

  // A list near its edge scrolls while the pointer is held there.
  const scroll = () => {
    const state = drag.current;
    if (!state?.started || state.cancelled) return;
    const box = state.list.getBoundingClientRect();
    const speed =
      state.clientY < box.top + EDGE_PX
        ? -SCROLL_PX_PER_FRAME
        : state.clientY > box.bottom - EDGE_PX
          ? SCROLL_PX_PER_FRAME
          : 0;
    if (speed) {
      state.list.scrollTop += speed;
      layout(state);
    }
    state.frame = requestAnimationFrame(scroll);
  };

  useEffect(() => () => end(false), []);

  const onPointerDown = (event: ReactPointerEvent<HTMLElement>) => {
    if (event.button !== 0 || drag.current || !(event.target instanceof Element)) return;
    // Its buttons, like +, are pressed rather than dragged.
    if (event.target.closest("button:not([data-drag-handle])")) return;
    const handle = event.target.closest<HTMLElement>("[data-drag-handle]");
    const kind = handle?.dataset.dragHandle;
    const item = handle && kind ? handle.closest<HTMLElement>(`[data-drag="${kind}"]`) : null;
    const parent = item?.parentElement;
    const scroller = list();
    if (!item || !parent || !scroller) return;
    const siblings = [...parent.children].filter(
      (child): child is HTMLElement =>
        child instanceof HTMLElement && child.dataset.drag === item.dataset.drag,
    );
    if (siblings.length < 2) return;
    const from = siblings.indexOf(item);
    const scrollTop = scroller.scrollTop;
    const boxes = siblings.map((sibling) => sibling.getBoundingClientRect());
    const tops = boxes.map((box) => box.top + scrollTop);
    const heights = boxes.map((box) => box.height);
    const next = boxes[from + 1] ?? null;
    const previous = boxes[from - 1] ?? null;
    const box = boxes[from];
    const gap = next ? next.top - box.bottom : previous ? box.top - previous.bottom : 0;
    drag.current = {
      pointerId: event.pointerId,
      startY: event.clientY,
      startScroll: scrollTop,
      clientY: event.clientY,
      started: false,
      cancelled: false,
      list: scroller,
      item,
      siblings,
      from,
      tops,
      heights,
      middles: tops.map((top, i) => top + heights[i] / 2),
      slot: box.height + gap,
      index: from,
      frame: 0,
      stopKeys: () => {},
    };
  };

  const onPointerMove = (event: ReactPointerEvent<HTMLElement>) => {
    const state = drag.current;
    if (!state || state.cancelled || event.pointerId !== state.pointerId) return;
    state.clientY = event.clientY;
    if (!state.started) {
      if (Math.abs(event.clientY - state.startY) < THRESHOLD_PX) return;
      state.started = true;
      state.list.setPointerCapture(event.pointerId);
      state.list.classList.add("drag-active");
      state.item.classList.add("dragging");
      window.addEventListener("keydown", onKey, true);
      state.stopKeys = () => window.removeEventListener("keydown", onKey, true);
      state.frame = requestAnimationFrame(scroll);
    }
    event.preventDefault();
    layout(state);
  };

  const onPointerUp = (event: ReactPointerEvent<HTMLElement>) => {
    if (drag.current?.pointerId === event.pointerId) end(true);
  };

  const onPointerCancel = (event: ReactPointerEvent<HTMLElement>) => {
    if (drag.current?.pointerId === event.pointerId) end(false);
  };

  return { onPointerDown, onPointerMove, onPointerUp, onPointerCancel };
}
