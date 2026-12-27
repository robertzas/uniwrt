import { createRoot, flush } from "solid-js";
import { describe, expect, it } from "vitest";
import type { DashboardSummary } from "../../api/gen/DashboardSummary";
import { createLive } from "../../lib/live";
import { openTestSocket } from "../../test/providers";
import { createDashboardView, type DashboardState } from "./live";

const summary: DashboardSummary = {
  clients: { online: 1, wifi: 1, weak: 1, wired: 0 },
  top_clients: [
    {
      mac: "aa:00:00:00:00:01",
      alias: null,
      hostname: "Phone",
      kind: "phone",
      connection: {
        node: 1,
        upstream_name: null,
        traffic: { at: 1, down_bytes: 0, up_bytes: 0, down_bps: 10, up_bps: 2 },
      },
    },
  ],
  experience: {
    score: 45,
    spread: { ok: 0, warn: 0, crit: 1 },
    worst_node: { node: 1, score: 45, count: 1 },
  },
};

describe("the dashboard view", () => {
  it("shares one store and one dashboard subscription per session, then applies deltas", async () => {
    const { socket, ws } = openTestSocket();
    let a: DashboardState | undefined;
    const dispose = createRoot((dispose) => {
      const live = createLive(socket);
      a = createDashboardView(live);
      expect(createDashboardView(live)).toBe(a);
      return dispose;
    });
    await Promise.resolve();
    expect(ws.sent).toEqual([{ sub: [] }, { sub: ["fleet", "alerts", "config", "dashboard"] }]);
    ws.receive({
      type: "dashboard_snapshot",
      topic: "dashboard",
      summary,
      names: [{ mac: "aa:00:00:00:00:01", name: "Phone" }],
    });
    flush();
    expect(a?.ready).toBe(true);
    expect(a?.summary?.top_clients[0]?.mac).toBe("aa:00:00:00:00:01");
    ws.receive({
      type: "dashboard_delta",
      topic: "dashboard",
      names: [{ mac: "aa:00:00:00:00:01", name: "Annas phone" }],
    });
    flush();
    expect(a?.names[0]?.name).toBe("Annas phone");
    expect(a?.summary?.clients.online).toBe(1);
    dispose();
    expect(ws.sent.at(-1)).toEqual({ sub: ["fleet", "alerts", "config"] });
    socket.close();
  });

  it("keeps the dashboard topic while a consumer lives and releases it on the last unmount", async () => {
    const { socket, ws } = openTestSocket();
    const live = createLive(socket);
    let a: DashboardState | undefined;
    let b: DashboardState | undefined;
    const stopA = createRoot((dispose) => {
      a = createDashboardView(live);
      return dispose;
    });
    const stopB = createRoot((dispose) => {
      b = createDashboardView(live);
      return dispose;
    });
    expect(b).toBe(a);
    await Promise.resolve();
    await Promise.resolve();
    expect(ws.sent.at(-1)).toEqual({
      sub: expect.arrayContaining(["fleet", "alerts", "config", "dashboard"]),
    });
    const count = ws.sent.length;
    stopA();
    expect(ws.sent).toHaveLength(count);
    stopB();
    expect(ws.sent.at(-1)).toEqual({ sub: ["fleet", "alerts", "config"] });
    socket.close();
  });
});
