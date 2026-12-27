import { createRoot } from "solid-js";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { EventRecord } from "../../api/gen/EventRecord";
import type { Live } from "../../lib/live";
import { LiveSocket } from "../../lib/ws";
import { FakeWebSocket, stubWebSocket } from "../../test/socket";
import { createEventFeed } from "./feed";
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
});
