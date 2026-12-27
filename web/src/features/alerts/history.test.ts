import { createRoot } from "solid-js";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { AlertRecord } from "../../api/gen/AlertRecord";
import type { Live } from "../../lib/live";
import { LiveSocket } from "../../lib/ws";
import { FakeWebSocket, stubWebSocket } from "../../test/socket";
import { createAlertHistory, type HistoryQuery, MAX_ALERTS } from "./history";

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

  it("marks the history stale when a reconnect read fails, and retries it", async () => {
    let calls = 0;
    const fetch = vi.fn(async () => {
      calls += 1;
      if (calls === 1) return Response.json({ alerts: [alertRecord(1)], next: null });
      if (calls === 2) {
        return Response.json(
          { title: "Internal Server Error", detail: "down" },
          { status: 500, headers: { "content-type": "application/problem+json" } },
        );
      }
      return Response.json({
        alerts: [alertRecord(1, { resolved_at: NOW - 1_000, resolution: "cleared" })],
        next: null,
      });
    });
    vi.stubGlobal("fetch", fetch);
    const { history, ws, dispose, socket } = openHistory();
    await vi.waitFor(() => expect(fetch).toHaveBeenCalledTimes(1));
    await vi.waitFor(() => expect(history.alerts()).toHaveLength(1));

    ws.receive({ type: "alerts_snapshot", topic: "alerts", alerts: [alertRecord(1)] });
    ws.receive({ type: "alerts_snapshot", topic: "alerts", alerts: [alertRecord(1)] });
    await vi.waitFor(() => expect(history.stale()).toBe(true));

    history.retry();
    await vi.waitFor(() => expect(history.stale()).toBe(false));
    await vi.waitFor(() => expect(history.alerts()[0]?.resolved_at).toBe(NOW - 1_000));
    expect(fetch).toHaveBeenCalledTimes(3);
    dispose();
    socket.close();
  });

  it("bounds live alerts while the first read fails, then flushes them on retry", async () => {
    let calls = 0;
    const fetch = vi.fn(async () => {
      calls += 1;
      if (calls === 1) throw new TypeError("offline");
      return Response.json({ alerts: [alertRecord(1)], next: null });
    });
    vi.stubGlobal("fetch", fetch);
    const { history, ws, dispose, socket } = openHistory();
    await vi.waitFor(() => expect(history.status()).toBe("failed"));

    const burst = Array.from({ length: MAX_ALERTS + 10 }, (_, i) => alertRecord(i + 2));
    ws.receive({ type: "alerts_delta", topic: "alerts", alerts: burst });
    expect(history.alerts()).toHaveLength(0);
    expect(history.status()).toBe("failed");

    history.retry();
    await vi.waitFor(() => expect(history.status()).toBe("ready"));
    expect(history.alerts()).toHaveLength(MAX_ALERTS);
    expect(history.alerts()[0]?.id).toBe(MAX_ALERTS + 11);
    expect(calls).toBe(2);
    dispose();
    socket.close();
  });

  it("caps loadOlder at MAX_ALERTS and stops asking for more", async () => {
    const alerts = Array.from({ length: MAX_ALERTS }, (_, i) =>
      alertRecord(MAX_ALERTS - i, {
        started_at: NOW - 60_000 + (MAX_ALERTS - i),
        resolved_at: NOW - 1_000,
        resolution: "cleared",
      }),
    );
    const page = (offset: number) => {
      const part = alerts.slice(offset, offset + 100);
      const last = part.at(-1);
      return {
        alerts: part,
        next: last ? `${last.started_at}:${last.id}` : null,
      };
    };
    const pages = [page(0), page(100), page(200), page(300), page(400)];
    const fetch = vi.fn(async () => Response.json(pages.shift()));
    vi.stubGlobal("fetch", fetch);
    const { history, dispose, socket } = openHistory();
    await vi.waitFor(() => expect(history.alerts()).toHaveLength(100));
    for (const expected of [200, 300, 400, 500]) {
      history.loadOlder();
      await vi.waitFor(() => expect(history.alerts()).toHaveLength(expected));
    }
    expect(history.alerts()).toHaveLength(MAX_ALERTS);
    expect(fetch).toHaveBeenCalledTimes(5);
    expect(history.hasOlder()).toBe(false);
    expect(history.capped()).toBe(true);
    history.loadOlder();
    expect(fetch).toHaveBeenCalledTimes(5);
    dispose();
    socket.close();
  });

  it("keeps the older cursor when a refresh adds a newer page alongside loaded older pages", async () => {
    const urls: string[] = [];
    const resolved = (id: number) =>
      alertRecord(id, {
        started_at: NOW - 60_000 + id,
        resolved_at: NOW - 1_000,
        resolution: "cleared",
      });
    const cursor = (id: number) => {
      const a = resolved(id);
      return `${a.started_at}:${a.id}`;
    };
    const pageOf = (from: number, count: number) =>
      Array.from({ length: count }, (_, i) => resolved(from - i));
    let calls = 0;
    const fetch = vi.fn(async (url: string) => {
      urls.push(url);
      calls += 1;
      if (calls === 1) return Response.json({ alerts: pageOf(300, 100), next: cursor(201) });
      if (calls === 2) return Response.json({ alerts: pageOf(200, 100), next: cursor(101) });
      if (calls === 3) return Response.json({ alerts: pageOf(400, 100), next: cursor(301) });
      return Response.json({ alerts: [], next: null });
    });
    vi.stubGlobal("fetch", fetch);
    const { history, ws, dispose, socket } = openHistory();
    await vi.waitFor(() => expect(history.alerts()).toHaveLength(100));

    history.loadOlder();
    await vi.waitFor(() => expect(history.alerts()).toHaveLength(200));

    ws.receive({ type: "alerts_snapshot", topic: "alerts", alerts: [] });
    ws.receive({ type: "alerts_snapshot", topic: "alerts", alerts: [] });
    await vi.waitFor(() => expect(urls).toHaveLength(3));
    await vi.waitFor(() => expect(history.alerts()).toHaveLength(300));
    expect(history.alerts()[0]?.id).toBe(400);

    history.loadOlder();
    await vi.waitFor(() => expect(urls).toHaveLength(4));
    const before = new URL(urls[3] ?? "", "http://test").searchParams.get("before");
    expect(before).toBe(cursor(101));
    dispose();
    socket.close();
  });
});
