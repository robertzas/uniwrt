import type { Point } from "../../viz/topology/layout/tree";

export type Pins = Readonly<Record<string, Point>>;

/**
 * A failed pin rolls back only its own vertex, and only while it still shows the attempted
 * point: another vertex pinned meanwhile stays, and a newer edit to this one is not clobbered.
 */
export function revertPin(now: Pins, id: string, at: Point): Pins {
  const current = now[id];
  if (!current || current.x !== at.x || current.y !== at.y) return now;
  const { [id]: _, ...rest } = now;
  return rest;
}

/** A failed unpin restores its own vertex, unless it was pinned again meanwhile. */
export function revertUnpin(now: Pins, id: string, previous: Point): Pins {
  return now[id] === undefined ? { ...now, [id]: previous } : now;
}

/** A failed unpin-all restores the pins it removed, keeping any changed since. */
export function revertUnpinAll(now: Pins, before: Pins): Pins {
  let next: Record<string, Point> | undefined;
  for (const [id, at] of Object.entries(before)) {
    if (now[id] !== undefined) continue;
    next ??= { ...now };
    next[id] = at;
  }
  return next ?? now;
}
