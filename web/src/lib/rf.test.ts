import { createRoot, flush } from "solid-js";
import { describe, expect, it } from "vitest";
import type { RfView } from "../api/gen/RfView";
import { openTestSocket } from "../test/providers";
import { rfView } from "../test/rf";
import { createLive } from "./live";
import { busyTone, createRfView, crowding, linkTone, relative } from "./rf";

describe("RF numbers in words", () => {
  it("rates interference, busy shares and links", () => {
    expect([0, 0.29, 0.3, 0.99, 1, 3].map(crowding)).toEqual([
      "clean",
      "clean",
      "some",
      "some",
      "crowded",
      "crowded",
    ]);
    expect([null, 10, 50, 74.9, 75].map(busyTone)).toEqual([
      "neutral",
      "ok",
      "warn",
      "warn",
      "crit",
    ]);
    expect([-50, -65, -66, -75, -76].map(linkTone)).toEqual(["ok", "ok", "warn", "warn", "crit"]);
  });

  it("tells times relative to now", () => {
    const now = 1_000_000_000;
    expect(relative(now - 30_000, now)).toBe("just now");
    expect(relative(now + 59_000, now)).toBe("just now");
    expect(relative(now - 2 * 3_600_000, now)).toMatch(/^2h.* ago$/);
    expect(relative(now + 40 * 60_000, now)).toMatch(/^in 40m/);
  });

  it("shares the rf view per session and releases the topic on last unmount", async () => {
    const { socket, ws } = openTestSocket();
    const live = createLive(socket);
    let a: (() => RfView | undefined) | undefined;
    let b: (() => RfView | undefined) | undefined;
    const stopA = createRoot((dispose) => {
      a = createRfView(live);
      return dispose;
    });
    const stopB = createRoot((dispose) => {
      b = createRfView(live);
      return dispose;
    });
    expect(b).toBe(a);
    await Promise.resolve();
    await Promise.resolve();
    expect(ws.sent.at(-1)).toEqual({
      sub: expect.arrayContaining(["fleet", "alerts", "config", "rf"]),
    });
    ws.receive({ type: "rf", topic: "rf", view: rfView() });
    flush();
    expect(a?.()).toBeDefined();
    const count = ws.sent.length;
    stopA?.();
    expect(ws.sent).toHaveLength(count);
    stopB?.();
    expect(ws.sent.at(-1)).toEqual({ sub: ["fleet", "alerts", "config"] });
    socket.close();
  });
});
