import { createStore, onCleanup, reconcile } from "solid-js";
import type { Job } from "../api/gen/Job";
import type { JobId } from "../api/gen/JobId";
import type { ServerMessage } from "../api/gen/ServerMessage";
import type { Live } from "./live";

/** The jobs the `jobs` topic reports: the latest ones at subscription, then every change. */
export interface JobsState {
  byId: Record<JobId, Job>;
  /** The first snapshot arrived. */
  ready: boolean;
}

/** Applies a `jobs` message to the state (a store draft or a plain object). */
export function applyJobs(state: JobsState, message: ServerMessage) {
  if (message.type !== "jobs_snapshot" && message.type !== "jobs_delta") return;
  if (message.type === "jobs_snapshot") {
    // A snapshot is the complete latest set: forget jobs that fell out of it, or they stay stale
    // (a running job that ended long ago would say so forever).
    const ids = new Set<JobId>(message.jobs.map((job) => job.id));
    for (const key of Object.keys(state.byId)) {
      const id = Number(key);
      if (!ids.has(id)) delete state.byId[id];
    }
  }
  for (const job of message.jobs) {
    const known = state.byId[job.id];
    if (known) reconcile(job)(known);
    else state.byId[job.id] = job;
  }
  if (message.type === "jobs_snapshot") state.ready = true;
}

/** Adds jobs a request answered with, unless the topic has newer news of them. */
export function addJobs(state: JobsState, jobs: readonly Job[]) {
  for (const job of jobs) {
    if (!state.byId[job.id]) state.byId[job.id] = job;
  }
}

interface SharedJobs {
  jobs: JobsState;
  add: (jobs: readonly Job[]) => void;
  consumers: number;
  unsubscribe: () => void;
}

const shared = new WeakMap<Live, SharedJobs>();

/**
 * The `jobs` topic, shared per session while any calling component lives. The last consumer
 * unmounting releases the topic (and the cache goes with it).
 */
export function createJobsView(live: Live): [JobsState, (jobs: readonly Job[]) => void] {
  let view = shared.get(live);
  if (!view) {
    const [jobs, setJobs] = createStore<JobsState>({ byId: {}, ready: false });
    const add = (added: readonly Job[]) => setJobs((draft) => addJobs(draft, added));
    const unsubscribe = live.socket.subscribe("jobs", (message) => {
      setJobs((draft) => applyJobs(draft, message));
    });
    view = { jobs, add, consumers: 0, unsubscribe };
    shared.set(live, view);
  }
  const owned = view;
  owned.consumers += 1;
  onCleanup(() => {
    owned.consumers -= 1;
    if (owned.consumers > 0) return;
    owned.unsubscribe();
    if (shared.get(live) === owned) shared.delete(live);
  });
  return [owned.jobs, owned.add];
}

/** The job target of root at `host` (`root@host:port`, an IPv6 address in brackets). */
export function sshTarget(host: string, port = 22): string {
  return `root@${host.includes(":") ? `[${host}]` : host}:${port}`;
}

/** The running adoption of `host`, found by its target. */
export function adoptionOf(state: JobsState, host: string, port = 22): Job | undefined {
  const target = sshTarget(host, port);
  return Object.values(state.byId).find(
    (job) => job.kind === "adopt" && job.state === "running" && job.target === target,
  );
}
