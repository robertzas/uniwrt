import { createRoot } from "solid-js";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { EventRecord } from "../../api/gen/EventRecord";
import type { Live } from "../../lib/live";
import { LiveSocket } from "../../lib/ws";
import { FakeWebSocket, stubWebSocket } from "../../test/socket";
import { createEventFeed, MAX_EVENTS } from "./feed";
import { EMPTY_FILTER, type EventQuery } from "./query";

const NOW = Date.now();
const query: EventQuery = { filter: EMPTY_FILTER, range: { preset: "24h" } };

function event(id: number, at: number): EventRecord {
  return {
    id,
    at,
    last_at: at,
    count: 1,
    level: "notice",
    category: "system",
    node: 1,
    client: null,
    condition: null,
    what: { kind: "node_adopted" },
  };
}

afterEach(() => {
  vi.unstubAllGlobals();
});

function openFeed() {
  stubWebSocket();
  const socket = new LiveSocket({ url: "ws://test", schedule: (f) => f() });
  const ws = FakeWebSocket.last;
  ws.open();
  let feed!: ReturnType<typeof createEventFeed>;
  let dispose!: () => void;
  createRoot((stop) => {
    dispose = stop;
    feed = createEventFeed({ socket } as Live, () => query);
  });
  return { feed, ws, dispose, socket };
}

describe("the events feed reconnect gap", () => {
  it("replaces the shown events when a reconnect page does not overlap them", async () => {
    const pages = [
      { events: [event(1, NOW - 10_000)], next: "cursor-1" },
      { events: [event(3, NOW - 1_000)], next: "cursor-3" },
    ];
    const fetch = vi.fn(async () => Response.json(pages.shift()));
    vi.stubGlobal("fetch", fetch);
    const { feed, ws, dispose, socket } = openFeed();
    await vi.waitFor(() => expect(fetch).toHaveBeenCalledTimes(1));

    ws.receive({ type: "events_snapshot", topic: "events", events: [] });
    await vi.waitFor(() => expect(feed.status()).toBe("ready"));
    expect(feed.events().map((e) => e.id)).toEqual([1]);

    // Reconnect: the snapshot carries only the newest events; read again finds no overlap and
    // replaces the list instead of leaving the >100 missed events out.
    ws.receive({ type: "events_snapshot", topic: "events", events: [event(3, NOW - 1_000)] });
    await vi.waitFor(() => expect(feed.events().map((e) => e.id)).toEqual([3]));
    expect(fetch).toHaveBeenCalledTimes(2);
    dispose();
    socket.close();
  });

  it("merges the reconnect page when it overlaps what is shown", async () => {
    const pages = [
      { events: [event(1, NOW - 10_000)], next: "cursor-1" },
      { events: [event(2, NOW - 5_000), event(1, NOW - 10_000)], next: "cursor-1" },
    ];
    const fetch = vi.fn(async () => Response.json(pages.shift()));
    vi.stubGlobal("fetch", fetch);
    const { feed, ws, dispose, socket } = openFeed();
    await vi.waitFor(() => expect(fetch).toHaveBeenCalledTimes(1));
    await vi.waitFor(() => expect(feed.events().map((e) => e.id)).toEqual([1]));

    ws.receive({ type: "events_snapshot", topic: "events", events: [event(2, NOW - 5_000)] });
    await vi.waitFor(() => expect(feed.events().map((e) => e.id)).toEqual([2, 1]));
    dispose();
    socket.close();
  });

  it("buffers live deltas during the reconnect read and reapplies them after the page", async () => {
    let release!: (response: Response) => void;
    const second = new Promise<Response>((resolve) => {
      release = resolve;
    });
    let calls = 0;
    const fetch = vi.fn(async () => {
      calls += 1;
      if (calls === 1) return Response.json({ events: [event(1, NOW - 10_000)], next: "c1" });
      return second;
    });
    vi.stubGlobal("fetch", fetch);
    const { feed, ws, dispose, socket } = openFeed();
    await vi.waitFor(() => expect(fetch).toHaveBeenCalledTimes(1));
    await vi.waitFor(() => expect(feed.events().map((e) => e.id)).toEqual([1]));
    ws.receive({ type: "events_snapshot", topic: "events", events: [] });

    // Reconnect: the snapshot has event 6, the page will be older (the gap case), and a live
    // delta with event 7 arrives before the page resolves. Neither may be overwritten or dropped.
    ws.receive({
      type: "events_snapshot",
      topic: "events",
      events: [event(6, NOW - 2_000)],
    });
    await vi.waitFor(() => expect(fetch).toHaveBeenCalledTimes(2));
    ws.receive({
      type: "events_delta",
      topic: "events",
      events: [event(7, NOW - 1_000)],
    });
    expect(feed.events().map((e) => e.id)).toEqual([1]);
    release(Response.json({ events: [event(5, NOW - 3_000)], next: "c5" }));
    await vi.waitFor(() => expect(feed.events().map((e) => e.id)).toEqual([7, 6, 5]));
    dispose();
    socket.close();
  });

  it("replays a fold delta over the older reconnect page record", async () => {
    let release!: (response: Response) => void;
    const second = new Promise<Response>((resolve) => {
      release = resolve;
    });
    let calls = 0;
    const fetch = vi.fn(async () => {
      calls += 1;
      if (calls === 1) return Response.json({ events: [event(1, NOW - 10_000)], next: "c1" });
      return second;
    });
    vi.stubGlobal("fetch", fetch);
    const { feed, ws, dispose, socket } = openFeed();
    await vi.waitFor(() => expect(fetch).toHaveBeenCalledTimes(1));
    await vi.waitFor(() => expect(feed.events().map((e) => e.id)).toEqual([1]));
    ws.receive({ type: "events_snapshot", topic: "events", events: [] });

    ws.receive({ type: "events_snapshot", topic: "events", events: [event(1, NOW - 10_000)] });
    await vi.waitFor(() => expect(fetch).toHaveBeenCalledTimes(2));
    const folded = { ...event(1, NOW - 10_000), count: 4, last_at: NOW - 500 };
    ws.receive({ type: "events_delta", topic: "events", events: [folded] });
    release(Response.json({ events: [event(1, NOW - 10_000)], next: null }));
    await vi.waitFor(() => expect(feed.events()[0]?.count).toBe(4));
    dispose();
    socket.close();
  });

  it("marks the list stale when a reconnect read fails, and retries it", async () => {
    let calls = 0;
    const fetch = vi.fn(async () => {
      calls += 1;
      if (calls === 1) return Response.json({ events: [event(1, NOW - 10_000)], next: "c1" });
      if (calls === 2) {
        return Response.json(
          { title: "Internal Server Error", detail: "down" },
          { status: 500, headers: { "content-type": "application/problem+json" } },
        );
      }
      return Response.json({ events: [event(2, NOW - 2_000)], next: null });
    });
    vi.stubGlobal("fetch", fetch);
    const { feed, ws, dispose, socket } = openFeed();
    await vi.waitFor(() => expect(fetch).toHaveBeenCalledTimes(1));
    await vi.waitFor(() => expect(feed.events().map((e) => e.id)).toEqual([1]));

    ws.receive({ type: "events_snapshot", topic: "events", events: [] });
    ws.receive({ type: "events_snapshot", topic: "events", events: [] });
    await vi.waitFor(() => expect(feed.stale()).toBe(true));
    expect(feed.events().map((e) => e.id)).toEqual([1]);

    feed.retry();
    await vi.waitFor(() => expect(feed.stale()).toBe(false));
    await vi.waitFor(() => expect(feed.events().map((e) => e.id)).toContain(2));
    expect(fetch).toHaveBeenCalledTimes(3);
    dispose();
    socket.close();
  });

  it("bounds live arrivals while the first read fails, then flushes them on retry", async () => {
    let calls = 0;
    const fetch = vi.fn(async () => {
      calls += 1;
      if (calls === 1) throw new TypeError("offline");
      return Response.json({ events: [event(1, NOW - 60_000)], next: null });
    });
    vi.stubGlobal("fetch", fetch);
    const { feed, ws, dispose, socket } = openFeed();
    await vi.waitFor(() => expect(feed.status()).toBe("failed"));

    const burst = Array.from({ length: MAX_EVENTS + 10 }, (_, i) => event(i + 2, NOW - 30_000 + i));
    ws.receive({ type: "events_delta", topic: "events", events: burst });
    expect(feed.events()).toHaveLength(0);
    expect(feed.status()).toBe("failed");

    feed.retry();
    await vi.waitFor(() => expect(feed.status()).toBe("ready"));
    expect(feed.events()).toHaveLength(MAX_EVENTS);
    expect(feed.events()[0]?.id).toBe(MAX_EVENTS + 11);
    expect(calls).toBe(2);
    dispose();
    socket.close();
  });
});
