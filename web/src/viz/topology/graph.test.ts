import { createRoot, flush } from "solid-js";
import { describe, expect, it } from "vitest";
import { createLive } from "../../lib/live";
import { openTestSocket } from "../../test/providers";
import { house } from "../../test/topology";
import { createLiveGraph, type Graph } from "./graph";

describe("the live topology graph view", () => {
  it("shares the graph per session and releases the topology on last unmount", async () => {
    const { socket, ws } = openTestSocket();
    const live = createLive(socket);
    let a: (() => Graph | undefined) | undefined;
    let b: (() => Graph | undefined) | undefined;
    const stopA = createRoot((dispose) => {
      a = createLiveGraph(live);
      return dispose;
    });
    const stopB = createRoot((dispose) => {
      b = createLiveGraph(live);
      return dispose;
    });
    expect(b).toBe(a);
    await Promise.resolve();
    await Promise.resolve();
    expect(ws.sent.at(-1)).toEqual({
      sub: expect.arrayContaining(["fleet", "alerts", "config", "topology"]),
    });

    ws.receive({ type: "topology_snapshot", topic: "topology", topology: house() });
    flush();
    expect(a?.()?.nodes.size).toBe(7);

    const count = ws.sent.length;
    stopA?.();
    expect(ws.sent).toHaveLength(count);
    stopB?.();
    expect(ws.sent.at(-1)).toEqual({ sub: ["fleet", "alerts", "config"] });
    socket.close();
  });
});
