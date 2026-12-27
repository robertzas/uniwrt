import { createRoot, createStore, flush } from "solid-js";
import { describe, expect, it } from "vitest";
import type { ClientSummary } from "../api/gen/ClientSummary";
import { openTestSocket } from "../test/providers";
import {
  applyClientSummaries,
  type ClientSummariesState,
  createClientSummariesView,
} from "./clientSummaries";
import { createLive } from "./live";

function summary(mac: string, extra: Partial<ClientSummary> = {}): ClientSummary {
  return {
    mac,
    alias: null,
    hostname: "Annas-iPhone",
    ips: ["192.168.1.40"],
    online: true,
    connection: null,
    ...extra,
  };
}

describe("the client summaries list", () => {
  it("sorts snapshots and applies deltas in place, keeping identity", () => {
    const [state, setState] = createRoot(() =>
      createStore<ClientSummariesState>({ clients: [], ready: false }),
    );
    const apply = (message: Parameters<typeof applyClientSummaries>[1]) => {
      setState((draft) => applyClientSummaries(draft, message));
      flush();
    };
    const off = summary("f0:18:98:00:00:02", { hostname: "Living-Room-TV", online: false });
    const online = summary("f0:18:98:00:00:01");
    apply({ type: "client_summaries_snapshot", topic: "client-summaries", clients: [off, online] });
    expect(state.ready).toBe(true);
    expect(state.clients.map((c) => c.mac)).toEqual([online.mac, off.mac]);
    const kept = state.clients[0];

    apply({
      type: "client_summaries_delta",
      topic: "client-summaries",
      clients: [
        { ...off, online: true, hostname: "Attic-TV" },
        summary("f0:18:98:00:00:03", { alias: "Pixel" }),
      ],
      removed: [],
    });
    expect(state.clients[0]).toBe(kept);
    expect(state.clients.map((c) => c.alias ?? c.hostname)).toEqual([
      "Annas-iPhone",
      "Attic-TV",
      "Pixel",
    ]);

    apply({
      type: "client_summaries_delta",
      topic: "client-summaries",
      clients: [],
      removed: [online.mac],
    });
    expect(state.clients.map((c) => c.mac)).toEqual([off.mac, "f0:18:98:00:00:03"]);
  });

  it("shares one store per session and releases client-summaries on last unmount", async () => {
    const { socket, ws } = openTestSocket();
    const live = createLive(socket);
    let a: ClientSummariesState | undefined;
    let b: ClientSummariesState | undefined;
    const stopA = createRoot((dispose) => {
      a = createClientSummariesView(live);
      return dispose;
    });
    const stopB = createRoot((dispose) => {
      b = createClientSummariesView(live);
      return dispose;
    });
    expect(b).toBe(a);
    await Promise.resolve();
    await Promise.resolve();
    expect(ws.sent.at(-1)).toEqual({
      sub: expect.arrayContaining(["fleet", "alerts", "config", "client-summaries"]),
    });
    ws.receive({
      type: "client_summaries_snapshot",
      topic: "client-summaries",
      clients: [summary("f0:18:98:00:00:01")],
    });
    flush();
    expect(a?.ready && a.clients).toHaveLength(1);
    const sent = ws.sent.length;
    stopA();
    expect(ws.sent).toHaveLength(sent);
    stopB();
    expect(ws.sent.at(-1)).toEqual({ sub: ["fleet", "alerts", "config"] });
    socket.close();
  });
});
