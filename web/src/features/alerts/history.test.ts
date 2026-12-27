import { createRoot } from "solid-js";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { AlertRecord } from "../../api/gen/AlertRecord";
import type { Live } from "../../lib/live";
import { LiveSocket } from "../../lib/ws";
import { FakeWebSocket, stubWebSocket } from "../../test/socket";
import { createAlertHistory, type HistoryQuery } from "./history";

const NOW = Date.now();
const query: HistoryQuery = { min: null, node: null, range: "7d" };

function alertRecord(id: number, extra: Partial<AlertRecord> = {}): AlertRecord {
  return {
    id,
    rule: 1,
    name: "Device offline",
    level: "critical",
    subject: "node:1/offline",
    node: 1,
    client: null,
    acknowledged: null,
    cause: {
      type: "event",
      event: 1,
      kind: "node_offline",
      matches: 1,
      condition: "node:1/offline",
    },
    started_at: NOW - 60_000 + id,
    last_at: NOW - 15_000,
    resolved_at: null,
    resolution: null,
    count: 1,
    silenced: false,
    ...extra,
  };
}

afterEach(() => {
  vi.unstubAllGlobals();
});

function openHistory() {
  stubWebSocket();
  const socket = new LiveSocket({ url: "ws://test", schedule: (f) => f() });
  const ws = FakeWebSocket.last;
  ws.open();
  let history!: ReturnType<typeof createAlertHistory>;
  let dispose!: () => void;
  createRoot((stop) => {
    dispose = stop;
    history = createAlertHistory({ socket } as Live, () => query);
  });
  return { history, ws, dispose, socket };
}

describe("alert history reconciliation", () => {
  it("re-reads the newest page on reconnect so resolved alerts update", async () => {
    let calls = 0;
    const fetch = vi.fn(async () => {
      calls += 1;
      const alerts =
        calls === 1
          ? [alertRecord(1), alertRecord(2)]
          : [alertRecord(1, { resolved_at: NOW - 10_000, resolution: "cleared" }), alertRecord(2)];
      return Response.json({ alerts, next: null });
    });
    vi.stubGlobal("fetch", fetch);
    const { history, ws, dispose, socket } = openHistory();
    await vi.waitFor(() => expect(fetch).toHaveBeenCalledTimes(1));

    ws.receive({
      type: "alerts_snapshot",
      topic: "alerts",
      alerts: [alertRecord(1), alertRecord(2)],
    });
    await vi.waitFor(() => expect(history.alerts()).toHaveLength(2));
    expect(history.alerts().every((alert) => alert.resolved_at === null)).toBe(true);

    // Reconnect: alert 1 resolved while away, alert 2 is still firing. The active-only snapshot
    // names only alert 2; the re-read page brings alert 1 back resolved.
    ws.receive({ type: "alerts_snapshot", topic: "alerts", alerts: [alertRecord(2)] });
    await vi.waitFor(() =>
      expect(history.alerts().find((alert) => alert.id === 1)?.resolved_at).not.toBeNull(),
    );
    const resolved = history.alerts().find((alert) => alert.id === 1);
    expect(resolved?.resolution).toBe("cleared");
    expect(
      history
        .alerts()
        .map((alert) => alert.id)
        .sort(),
    ).toEqual([1, 2]);
    expect(fetch).toHaveBeenCalledTimes(2);
    dispose();
    socket.close();
  });

  it("keeps live deltas arrived during the reconnect read over the older page and active set", async () => {
    let release!: (response: Response) => void;
    const second = new Promise<Response>((resolve) => {
      release = resolve;
    });
    let calls = 0;
    const fetch = vi.fn(async () => {
      calls += 1;
      if (calls === 1)
        return Response.json({ alerts: [alertRecord(1), alertRecord(2)], next: null });
      return second;
    });
    vi.stubGlobal("fetch", fetch);
    const { history, ws, dispose, socket } = openHistory();
    await vi.waitFor(() => expect(fetch).toHaveBeenCalledTimes(1));
    ws.receive({
      type: "alerts_snapshot",
      topic: "alerts",
      alerts: [alertRecord(1), alertRecord(2)],
    });
    await vi.waitFor(() => expect(history.alerts()).toHaveLength(2));

    // Reconnect: alert 1 resolved while away, alert 2 is still firing. The refresh page is held
    // while a live delta resolves alert 2 and opens alert 3.
    ws.receive({ type: "alerts_snapshot", topic: "alerts", alerts: [alertRecord(2)] });
    await vi.waitFor(() => expect(fetch).toHaveBeenCalledTimes(2));
    ws.receive({
      type: "alerts_delta",
      topic: "alerts",
      alerts: [alertRecord(2, { resolved_at: NOW - 1_000, resolution: "cleared" }), alertRecord(3)],
    });
    release(
      Response.json({
        alerts: [
          alertRecord(1, { resolved_at: NOW - 10_000, resolution: "cleared" }),
          alertRecord(2),
        ],
        next: null,
      }),
    );
    await vi.waitFor(() => expect(history.alerts().length).toBe(3));
    const byId = new Map(history.alerts().map((alert) => [alert.id, alert]));
    expect(byId.get(1)?.resolved_at).toBe(NOW - 10_000);
    expect(byId.get(2)?.resolved_at).toBe(NOW - 1_000);
    expect(byId.get(3)?.resolved_at).toBeNull();
    dispose();
    socket.close();
  });

  it("does not keep an unresolved alert the reconnect snapshot and page stopped naming", async () => {
    let calls = 0;
    const fetch = vi.fn(async () => {
      calls += 1;
      const alerts = calls === 1 ? [alertRecord(1), alertRecord(2)] : [alertRecord(2)];
      return Response.json({ alerts, next: null });
    });
    vi.stubGlobal("fetch", fetch);
    const { history, ws, dispose, socket } = openHistory();
    await vi.waitFor(() => expect(fetch).toHaveBeenCalledTimes(1));

    ws.receive({
      type: "alerts_snapshot",
      topic: "alerts",
      alerts: [alertRecord(1), alertRecord(2)],
    });
    await vi.waitFor(() => expect(history.alerts()).toHaveLength(2));

    ws.receive({ type: "alerts_snapshot", topic: "alerts", alerts: [alertRecord(2)] });
    await vi.waitFor(() => expect(history.alerts().map((alert) => alert.id)).toEqual([2]));
    expect(fetch).toHaveBeenCalledTimes(2);
    dispose();
    socket.close();
  });
});
