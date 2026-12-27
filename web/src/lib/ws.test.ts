import { createRoot, flush } from "solid-js";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { ServerMessage } from "../api/gen/ServerMessage";
import { detail, facts } from "../test/fixtures";
import { FakeWebSocket, stubWebSocket } from "../test/socket";
import { createLive, createNodeView } from "./live";
import { AUTH_PROBE_AFTER, LiveSocket, REPLAY_CAP, SESSION_ENDED } from "./ws";

const tick = () => new Promise<void>((resolve) => queueMicrotask(resolve));

describe("LiveSocket", () => {
  beforeEach(() => {
    stubWebSocket();
  });
  afterEach(() => {
    vi.useRealTimers();
  });

  it("sends the topic set on open and whenever it changes", async () => {
    const socket = new LiveSocket({ url: "ws://test/api/v1/ws", schedule: (f) => f() });
    const ws = FakeWebSocket.last;
    const off = socket.subscribe("fleet", () => {});
    ws.open();
    expect(ws.sent).toEqual([{ sub: ["fleet"] }]);

    socket.subscribe("node:1", () => {});
    off();
    await tick();
    expect(ws.sent.at(-1)).toEqual({ sub: ["node:1"] });
    socket.close();
  });

  it("delivers the messages of a frame together, to their topic only", () => {
    const frames: (() => void)[] = [];
    const socket = new LiveSocket({ url: "ws://test", schedule: (f) => frames.push(f) });
    const fleet: ServerMessage[] = [];
    const node: ServerMessage[] = [];
    socket.subscribe("fleet", (m) => fleet.push(m));
    socket.subscribe("node:1", (m) => node.push(m));
    const ws = FakeWebSocket.last;
    ws.open();
    ws.receive({ type: "fleet_snapshot", topic: "fleet", nodes: [] });
    ws.receive({ type: "fleet_delta", topic: "fleet", nodes: [], removed: [2] });
    ws.receive({ type: "error", topic: null, message: "bad message" });
    expect(frames).toHaveLength(1);
    expect(fleet).toHaveLength(0);

    frames[0]?.();
    expect(fleet.map((m) => m.type)).toEqual(["fleet_snapshot", "fleet_delta"]);
    expect(node).toHaveLength(0);
    socket.close();
  });

  it("replays the cached snapshot and deltas when a second handler joins a topic", () => {
    const socket = new LiveSocket({ url: "ws://test", schedule: (f) => f() });
    const first: ServerMessage[] = [];
    const second: ServerMessage[] = [];
    socket.subscribe("node:1", (m) => first.push(m));
    const ws = FakeWebSocket.last;
    ws.open();
    ws.receive({ type: "node_snapshot", topic: "node:1", node: detail(facts(1)) });
    ws.receive({
      type: "node_delta",
      topic: "node:1",
      facts: { collected_at: 2, system: facts(2).system },
      events: [],
      roams: [],
      removed: false,
    });
    socket.subscribe("node:1", (m) => second.push(m));
    // No drop-and-readd resync: the joiner is caught up locally.
    expect(ws.sent).toEqual([{ sub: ["node:1"] }]);
    expect(second.map((m) => m.type)).toEqual(["node_snapshot", "node_delta"]);
    expect(first).toHaveLength(2);
    socket.close();
  });

  it("caps the replay by payload size and resyncs a late handler instead of keeping huge frames", () => {
    const socket = new LiveSocket({ url: "ws://test", schedule: (f) => f() });
    const ws = FakeWebSocket.last;
    ws.open();
    socket.subscribe("logs", () => {});
    const entries = Array.from({ length: 1000 }, (_, i) => ({
      id: i + 1,
      received: i,
      node: 1,
      host: null,
      via: "agent",
      pattern: null,
      seq: i,
      time: i,
      facility: 3,
      severity: "info",
      program: "netifd",
      pid: null,
      message: "x".repeat(400),
    }));
    ws.receive({ type: "log_delta", topic: "logs", entries, dropped: 0 } as never);
    const sentBefore = ws.sent.length;
    const late: ServerMessage[] = [];
    socket.subscribe("logs", (m) => late.push(m));
    expect(late).toHaveLength(0);
    // The joiner asked the hub for a fresh snapshot (a removal and re-add of the topic set).
    expect(ws.sent.slice(sentBefore)).toEqual([{ sub: [] }, { sub: ["logs"] }]);

    // A fresh snapshot resets the cache for handlers joining after it.
    ws.receive({ type: "log_snapshot", topic: "logs", entries: [] });
    const later: ServerMessage[] = [];
    socket.subscribe("logs", (m) => later.push(m));
    expect(later.map((m) => m.type)).toEqual(["log_snapshot"]);
    expect(ws.sent).toHaveLength(sentBefore + 2);
    socket.close();
  });

  it("caps the replay by message count too", () => {
    const socket = new LiveSocket({ url: "ws://test", schedule: (f) => f() });
    const ws = FakeWebSocket.last;
    ws.open();
    socket.subscribe("fleet", () => {});
    for (let i = 0; i <= REPLAY_CAP; i++) {
      ws.receive({ type: "fleet_delta", topic: "fleet", nodes: [], removed: [] });
    }
    const sentBefore = ws.sent.length;
    const late: ServerMessage[] = [];
    socket.subscribe("fleet", (m) => late.push(m));
    expect(late).toHaveLength(0);
    expect(ws.sent.slice(sentBefore)).toEqual([{ sub: [] }, { sub: ["fleet"] }]);
    socket.close();
  });

  it("sends a removal immediately so an unsubscribe and resubscribe in one tick resyncs", async () => {
    const socket = new LiveSocket({ url: "ws://test", schedule: (f) => f() });
    const off = socket.subscribe("node:1", () => {});
    const ws = FakeWebSocket.last;
    ws.open();
    ws.receive({ type: "node_snapshot", topic: "node:1", node: detail(facts(1)) });
    off();
    const got: ServerMessage[] = [];
    socket.subscribe("node:1", (m) => got.push(m));
    await tick();
    expect(ws.sent).toEqual([{ sub: ["node:1"] }, { sub: [] }, { sub: ["node:1"] }]);
    // The old cached snapshot belonged to the released topic; the hub will send a new one.
    expect(got).toHaveLength(0);
    socket.close();
  });

  it("surfaces connection and topic errors instead of dropping them", () => {
    const errors: { topic: string | null; message: string }[] = [];
    const socket = new LiveSocket({
      url: "ws://test",
      schedule: (f) => f(),
      onError: (error) => errors.push(error),
    });
    const ws = FakeWebSocket.last;
    ws.open();
    ws.receive({ type: "error", topic: null, message: "bad message" });
    flush();
    expect(socket.lastError()).toEqual({ topic: null, message: "bad message" });
    ws.receive({ type: "error", topic: "node:9", message: "no such node" });
    flush();
    expect(errors).toHaveLength(2);
    expect(socket.lastError()).toEqual({ topic: "node:9", message: "no such node" });
    socket.clearError();
    flush();
    expect(socket.lastError()).toBeNull();
    socket.close();
  });

  it("enforces the hub's 32-topic cap client-side and reports the refusal", async () => {
    const errors: { topic: string | null; message: string }[] = [];
    const socket = new LiveSocket({
      url: "ws://test",
      schedule: (f) => f(),
      onError: (error) => errors.push(error),
    });
    const ws = FakeWebSocket.last;
    ws.open();
    for (let i = 0; i < 32; i++) socket.subscribe(`topic:${i}`, () => {});
    await tick();
    expect(ws.sent.at(-1)).toEqual({ sub: Array.from({ length: 32 }, (_, i) => `topic:${i}`) });
    const off = socket.subscribe("topic:32", () => {});
    off();
    await tick();
    expect(errors).toEqual([
      { topic: "topic:32", message: "At most 32 live topics can be open at once." },
    ]);
    expect(ws.sent.at(-1)).toEqual({ sub: Array.from({ length: 32 }, (_, i) => `topic:${i}`) });
    socket.close();
  });

  it("reconnects with backoff after a drop, and stops when the session ended", () => {
    vi.useFakeTimers();
    vi.spyOn(Math, "random").mockReturnValue(1);
    const ended = vi.fn();
    const socket = new LiveSocket({ url: "ws://test", onSessionEnded: ended });
    FakeWebSocket.last.open();
    FakeWebSocket.last.drop();
    flush();
    expect(socket.state()).toBe("reconnecting");

    vi.advanceTimersByTime(999);
    expect(FakeWebSocket.instances).toHaveLength(1);
    vi.advanceTimersByTime(1);
    expect(FakeWebSocket.instances).toHaveLength(2);
    FakeWebSocket.last.drop();
    vi.advanceTimersByTime(2000);
    expect(FakeWebSocket.instances).toHaveLength(3);

    FakeWebSocket.last.open();
    flush();
    expect(socket.state()).toBe("open");
    FakeWebSocket.last.drop(SESSION_ENDED);
    expect(ended).toHaveBeenCalledOnce();
    vi.advanceTimersByTime(60_000);
    expect(FakeWebSocket.instances).toHaveLength(3);
  });

  it("probes auth after repeated handshake failures and ends the session on 401", async () => {
    vi.useFakeTimers();
    vi.spyOn(Math, "random").mockReturnValue(1);
    const fetch = vi.fn(async (url: string) =>
      url === "/api/v1/auth" ? new Response(null, { status: 401 }) : Response.json({}),
    );
    vi.stubGlobal("fetch", fetch);
    const ended = vi.fn();
    const socket = new LiveSocket({ url: "ws://test", onSessionEnded: ended });
    FakeWebSocket.last.open();
    FakeWebSocket.last.drop(1006);
    flush();

    for (let failures = 0; failures <= AUTH_PROBE_AFTER; failures++) {
      if (failures > 0) {
        vi.advanceTimersByTime(1000 * 2 ** (failures - 1));
        FakeWebSocket.last.drop(1006);
        flush();
      }
    }
    expect(fetch).toHaveBeenCalledWith(
      "/api/v1/auth",
      expect.objectContaining({ credentials: "same-origin" }),
    );
    await vi.advanceTimersByTimeAsync(0);
    expect(ended).toHaveBeenCalledOnce();
    expect(socket.state()).toBe("reconnecting");
    const count = FakeWebSocket.instances.length;
    vi.advanceTimersByTime(60_000);
    expect(FakeWebSocket.instances).toHaveLength(count);
  });

  it("does not reconnect once closed", () => {
    vi.useFakeTimers();
    const socket = new LiveSocket({ url: "ws://test" });
    socket.close();
    vi.advanceTimersByTime(60_000);
    expect(FakeWebSocket.instances).toHaveLength(1);
  });
});

describe("createNodeView", () => {
  beforeEach(() => {
    stubWebSocket();
  });

  it("follows the node's topic and applies its messages", async () => {
    const socket = new LiveSocket({ url: "ws://test", schedule: (f) => f() });
    const ws = FakeWebSocket.last;
    ws.open();
    const { view, dispose } = createRoot((dispose) => {
      const live = createLive(socket);
      return { view: createNodeView(live, () => 1), dispose };
    });
    flush();
    await tick();
    expect(ws.sent.at(-1)).toEqual({ sub: ["fleet", "alerts", "config", "node:1"] });

    ws.receive({ type: "node_snapshot", topic: "node:1", node: detail(facts(12)) });
    flush();
    expect(view.ready).toBe(true);
    expect(view.detail?.facts?.system.cpu_percent).toBe(12);

    // A patch that cannot apply asks for a fresh snapshot.
    ws.receive({ type: "node_snapshot", topic: "node:1", node: detail(null) });
    ws.receive({
      type: "node_delta",
      topic: "node:1",
      facts: { collected_at: 2, system: facts(1).system },
      events: [],
      roams: [],
      removed: false,
    });
    expect(ws.sent.slice(-2)).toEqual([
      { sub: ["fleet", "alerts", "config"] },
      { sub: ["fleet", "alerts", "config", "node:1"] },
    ]);

    dispose();
    await tick();
    expect(ws.sent.at(-1)).toEqual({ sub: ["fleet", "alerts", "config"] });
    socket.close();
  });
});
