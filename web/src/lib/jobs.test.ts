import { createRoot, createStore, flush } from "solid-js";
import { describe, expect, it } from "vitest";
import type { Job } from "../api/gen/Job";
import { adoptJob } from "../test/fixtures";
import { openTestSocket } from "../test/providers";
import { type ClientsState, createClientsView } from "./clientList";
import { addJobs, adoptionOf, applyJobs, createJobsView, type JobsState, sshTarget } from "./jobs";
import { createLive } from "./live";

describe("jobs", () => {
  it("keeps the snapshot, then merges deltas into the same objects", () => {
    const [state, setState, dispose] = createRoot(
      (dispose) => [...createStore<JobsState>({ byId: {}, ready: false }), dispose] as const,
    );
    setState((draft) =>
      applyJobs(draft, {
        type: "jobs_snapshot",
        topic: "jobs",
        jobs: [adoptJob(1, "10.0.0.2", 2)],
      }),
    );
    flush();
    expect(state.ready).toBe(true);
    const first = state.byId[1];
    setState((draft) =>
      applyJobs(draft, { type: "jobs_delta", topic: "jobs", jobs: [adoptJob(1, "10.0.0.2", 3)] }),
    );
    flush();
    expect(state.byId[1]).toBe(first);
    expect(state.byId[1]?.steps[3]?.state).toBe("running");
    dispose();
  });

  it("replaces the snapshot, forgetting jobs that fell out of it", () => {
    const [state, setState, dispose] = createRoot(
      (dispose) => [...createStore<JobsState>({ byId: {}, ready: false }), dispose] as const,
    );
    const apply = (jobs: Parameters<typeof applyJobs>[1]) => {
      setState((draft) => applyJobs(draft, jobs));
      flush();
    };
    apply({
      type: "jobs_snapshot",
      topic: "jobs",
      jobs: [adoptJob(1, "10.0.0.2", 2), adoptJob(2, "10.0.0.3", 2)],
    });
    expect(Object.keys(state.byId)).toEqual(["1", "2"]);
    apply({
      type: "jobs_snapshot",
      topic: "jobs",
      jobs: [adoptJob(2, "10.0.0.3", 8, "done", { state: "succeeded" })],
    });
    expect(state.byId[1]).toBeUndefined();
    expect(state.byId[2]?.state).toBe("succeeded");
    dispose();
  });

  it("adds a started job only if the topic has not reported it", () => {
    const state: JobsState = { byId: {}, ready: true };
    applyJobs(state, { type: "jobs_delta", topic: "jobs", jobs: [adoptJob(1, "10.0.0.2", 4)] });
    addJobs(state, [adoptJob(1, "10.0.0.2", 0), adoptJob(2, "10.0.0.3", 0)]);
    expect(state.byId[1]?.steps[4]?.state).toBe("running");
    expect(state.byId[2]).toBeDefined();
  });

  it("shares stores per session and releases the topics when the last consumer unmounts", async () => {
    const { socket, ws } = openTestSocket();
    const live = createLive(socket);
    let a!: JobsState;
    let addA!: (jobs: readonly Job[]) => void;
    let b!: JobsState;
    let clientsA!: ClientsState;
    let clientsB!: ClientsState;
    const stopA = createRoot((dispose) => {
      [a, addA] = createJobsView(live);
      clientsA = createClientsView(live);
      return dispose;
    });
    const stopB = createRoot((dispose) => {
      [b] = createJobsView(live);
      clientsB = createClientsView(live);
      return dispose;
    });
    expect(b).toBe(a);
    expect(clientsB).toBe(clientsA);
    ws.receive({ type: "jobs_snapshot", topic: "jobs", jobs: [adoptJob(1, "10.0.0.2", 2)] });
    ws.receive({ type: "clients_snapshot", topic: "clients", clients: [] });
    flush();
    expect(a.ready && clientsA.ready).toBe(true);
    addA([adoptJob(2, "10.0.0.3", 0)]);
    flush();
    expect(b.byId[2]).toBeDefined();
    // Both views share one subscription: each topic was asked for once, with no resync.
    await Promise.resolve();
    await Promise.resolve();
    expect(ws.sent).toEqual([
      { sub: [] },
      { sub: expect.arrayContaining(["fleet", "alerts", "config", "jobs", "clients"]) },
    ]);
    // Unmounting one consumer keeps the shared topics; unmounting the last releases both.
    stopA();
    expect(ws.sent).toHaveLength(2);
    stopB();
    expect(ws.sent.at(-1)).toEqual({ sub: ["fleet", "alerts", "config"] });
    socket.close();
  });

  it("finds a running adoption by its target", () => {
    const state: JobsState = { byId: {}, ready: true };
    addJobs(state, [
      adoptJob(1, "10.0.0.2", 1),
      adoptJob(2, "10.0.0.3", 8, "done", { state: "succeeded" }),
    ]);
    expect(adoptionOf(state, "10.0.0.2")?.id).toBe(1);
    expect(adoptionOf(state, "10.0.0.3")).toBeUndefined();
    expect(sshTarget("2001:db8::1", 2222)).toBe("root@[2001:db8::1]:2222");
  });
});
