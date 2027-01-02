import { createRoot } from "solid-js";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { LogRecord } from "../../api/gen/LogRecord";
import type { Live } from "../../lib/live";
import { LiveSocket } from "../../lib/ws";
import { FakeWebSocket, stubWebSocket } from "../../test/socket";
import { EMPTY_FILTER, type LogQuery } from "./query";
import { createLogTail, MAX_RECORDS } from "./tail";

const NOW = Date.now();
const query: LogQuery = { filter: EMPTY_FILTER, range: { preset: "24h" } };

function record(id: number): LogRecord {
  return {
    id,
    received: NOW - 1_000_000 + id * 1_000,
    node: 1,
    host: null,
    via: "agent",
    pattern: null,
    seq: id,
    time: NOW - 1_000_000 + id * 1_000,
    facility: 3,
    severity: "info",
    program: "netifd",
    pid: 1,
    message: `entry ${id}`,
  };
}

afterEach(() => {
  vi.unstubAllGlobals();
});

function openTail() {
  stubWebSocket();
  const socket = new LiveSocket({ url: "ws://test", schedule: (f) => f() });
  const ws = FakeWebSocket.last;
  ws.open();
  let tail!: ReturnType<typeof createLogTail>;
  let dispose!: () => void;
  createRoot((stop) => {
    dispose = stop;
    tail = createLogTail({ socket } as Live, () => query);
  });
  return { tail, ws, dispose, socket };
}

const page2 = Array.from({ length: 200 }, (_, i) => record(501 - i));
const newestPage2 = { records: page2, next: "cursor-302" };

describe("the logs tail reconnect gap", () => {
  it("replaces the shown entries when more than a snapshot page was missed", async () => {
    const pages = [{ records: [record(1)], next: "cursor-1" }, newestPage2];
    const fetch = vi.fn(async () => Response.json(pages.shift()));
    vi.stubGlobal("fetch", fetch);
    const { tail, ws, dispose, socket } = openTail();
    await vi.waitFor(() => expect(fetch).toHaveBeenCalledTimes(1));
    await vi.waitFor(() => expect(tail.records().map((r) => r.id)).toEqual([1]));
    expect(tail.status()).toBe("ready");
    ws.receive({ type: "log_snapshot", topic: "logs", entries: [record(1)] });

    // The reconnected snapshot carries only the newest 200 entries (ids 501..302); the 200
    // entries between it and the shown id 1 were missed. The page read must detect the gap from
    // the newest entry before the snapshot merged, and replace the list rather than keeping id 1.
    ws.receive({ type: "log_snapshot", topic: "logs", entries: page2 });
    await vi.waitFor(() => expect(fetch).toHaveBeenCalledTimes(2));
    await vi.waitFor(() => expect(tail.records().map((r) => r.id)).toEqual(page2.map((r) => r.id)));
    expect(tail.records()).toHaveLength(200);
    expect(tail.records().some((r) => r.id === 1)).toBe(false);
    dispose();
    socket.close();
  });

  it("buffers live entries during the reconnect read and keeps them after the page", async () => {
    let release!: (response: Response) => void;
    const second = new Promise<Response>((resolve) => {
      release = resolve;
    });
    let calls = 0;
    const fetch = vi.fn(async () => {
      calls += 1;
      if (calls === 1) return Response.json({ records: [record(1)], next: "cursor-1" });
      return second;
    });
    vi.stubGlobal("fetch", fetch);
    const { tail, ws, dispose, socket } = openTail();
    await vi.waitFor(() => expect(fetch).toHaveBeenCalledTimes(1));
    await vi.waitFor(() => expect(tail.records().map((r) => r.id)).toEqual([1]));
    ws.receive({ type: "log_snapshot", topic: "logs", entries: [record(1)] });

    ws.receive({ type: "log_snapshot", topic: "logs", entries: page2 });
    await vi.waitFor(() => expect(fetch).toHaveBeenCalledTimes(2));
    // A live entry newer than the page arrives while the reconnect read is in flight.
    const live = record(502);
    ws.receive({ type: "log_delta", topic: "logs", entries: [live], dropped: 0 });
    expect(tail.records().map((r) => r.id)).toEqual([1]);
    release(Response.json(newestPage2));
    await vi.waitFor(() => expect(tail.records().length).toBeGreaterThan(1));
    expect(tail.records()[0]?.id).toBe(502);
    expect(tail.records().map((r) => r.id)).toContain(501);
    expect(tail.records().map((r) => r.id)).toContain(302);
    expect(tail.records().some((r) => r.id === 1)).toBe(false);
    dispose();
    socket.close();
  });

  it("marks the tail stale when a reconnect read fails, and retries it", async () => {
    let calls = 0;
    const fetch = vi.fn(async () => {
      calls += 1;
      if (calls === 1) return Response.json({ records: [record(1)], next: "c1" });
      if (calls === 2) {
        return Response.json(
          { title: "Internal Server Error", detail: "down" },
          { status: 500, headers: { "content-type": "application/problem+json" } },
        );
      }
      return Response.json({ records: [record(2)], next: null });
    });
    vi.stubGlobal("fetch", fetch);
    const { tail, ws, dispose, socket } = openTail();
    await vi.waitFor(() => expect(fetch).toHaveBeenCalledTimes(1));
    await vi.waitFor(() => expect(tail.records().map((r) => r.id)).toEqual([1]));

    ws.receive({ type: "log_snapshot", topic: "logs", entries: [] });
    ws.receive({ type: "log_snapshot", topic: "logs", entries: [] });
    await vi.waitFor(() => expect(tail.stale()).toBe(true));
    expect(tail.records().map((r) => r.id)).toEqual([1]);

    tail.retry();
    await vi.waitFor(() => expect(tail.stale()).toBe(false));
    await vi.waitFor(() => expect(tail.records().map((r) => r.id)).toContain(2));
    expect(fetch).toHaveBeenCalledTimes(3);
    dispose();
    socket.close();
  });

  it("bounds live entries while the first read fails, then flushes them on retry", async () => {
    let calls = 0;
    const fetch = vi.fn(async () => {
      calls += 1;
      if (calls === 1) throw new TypeError("offline");
      return Response.json({ records: [record(1)], next: null });
    });
    vi.stubGlobal("fetch", fetch);
    const { tail, ws, dispose, socket } = openTail();
    await vi.waitFor(() => expect(tail.status()).toBe("failed"));

    const burst = Array.from({ length: MAX_RECORDS + 10 }, (_, i) => ({
      ...record(i + 2),
      time: NOW - 100_000 + i,
    }));
    ws.receive({ type: "log_delta", topic: "logs", entries: burst, dropped: 0 });
    expect(tail.records()).toHaveLength(0);
    expect(tail.status()).toBe("failed");

    tail.retry();
    await vi.waitFor(() => expect(tail.status()).toBe("ready"));
    expect(tail.records()).toHaveLength(MAX_RECORDS);
    expect(tail.records()[0]?.id).toBe(MAX_RECORDS + 11);
    expect(calls).toBe(2);
    dispose();
    socket.close();
  });
});
