import { describe, expect, it } from "vitest";
import { revertPin, revertUnpin, revertUnpinAll } from "./pins";

describe("topology pin rollbacks", () => {
  it("removes only the failed pin, keeping another pinned meanwhile", () => {
    const attempted = { x: 1, y: 2 };
    const after = { a: attempted, b: { x: 30, y: 40 } };
    expect(revertPin(after, "a", attempted)).toEqual({ b: { x: 30, y: 40 } });
  });

  it("keeps a newer pin at the failed vertex and a changed point", () => {
    const attempted = { x: 1, y: 2 };
    const newer = { a: { x: 5, y: 6 } };
    expect(revertPin(newer, "a", attempted)).toBe(newer);
    const moved = { ...newer, b: { x: 30, y: 40 } };
    expect(revertPin(moved, "a", attempted)).toBe(moved);
  });

  it("restores only the failed unpin unless the vertex is pinned again", () => {
    const previous = { x: 1, y: 2 };
    const after = { b: { x: 30, y: 40 } };
    expect(revertUnpin(after, "a", previous)).toEqual({ ...after, a: previous });
    const repinned = { ...after, a: { x: 9, y: 9 } };
    expect(revertUnpin(repinned, "a", previous)).toBe(repinned);
  });

  it("restores an unpin-all without overwriting pins changed since", () => {
    const before = { a: { x: 1, y: 2 }, b: { x: 3, y: 4 } };
    const now = { b: { x: 30, y: 40 }, c: { x: 5, y: 6 } };
    expect(revertUnpinAll(now, before)).toEqual({
      a: { x: 1, y: 2 },
      b: { x: 30, y: 40 },
      c: { x: 5, y: 6 },
    });
  });
});
