import { type Accessor, createEffect } from "solid-js";
import type { ControllerUpdate } from "../api/gen/ControllerUpdate";
import type { RestoreState } from "../api/gen/RestoreState";
import { visibleInterval } from "./poll";

/** How often an install is followed. */
export const INSTALL_POLL_MS = 2000;
/** How long one controller read may take before it is aborted and retried. */
export const REQUEST_TIMEOUT_MS = 10_000;
/**
 * How long a restart may keep the controller away: the launcher's trial waits up to three
 * minutes for the new release to answer, then soaks it, or rolls back and starts the old one.
 */
export const RESTART_LIMIT_MS = 6 * 60_000;

/**
 * Runs `run` with a fresh signal linked to `parent`, and rejects after `ms` even when the callee
 * ignores its signal: a controller read can never keep a poll busy forever.
 */
async function withTimeout<T>(
  parent: AbortSignal,
  ms: number,
  run: (signal: AbortSignal) => Promise<T>,
): Promise<T> {
  if (parent.aborted) throw new Error("aborted");
  const controller = new AbortController();
  const onParent = () => controller.abort();
  parent.addEventListener("abort", onParent, { once: true });
  let timer: ReturnType<typeof setTimeout> | undefined;
  let settled = false;
  try {
    return await new Promise<T>((resolve, reject) => {
      const onAbort = () => finish(() => reject(new Error("aborted")));
      const finish = (then: () => void) => {
        if (settled) return;
        settled = true;
        clearTimeout(timer);
        controller.signal.removeEventListener("abort", onAbort);
        parent.removeEventListener("abort", onParent);
        then();
      };
      timer = setTimeout(() => {
        controller.abort();
        finish(() => reject(new Error("timeout")));
      }, ms);
      controller.signal.addEventListener("abort", onAbort, { once: true });
      run(controller.signal).then(
        (value) => finish(() => resolve(value)),
        (reason) => finish(() => reject(reason)),
      );
    });
  } finally {
    clearTimeout(timer);
    parent.removeEventListener("abort", onParent);
  }
}

/** How an install the page started ended. */
export type InstallOutcome =
  | { kind: "running"; version: string }
  | { kind: "rolled_back"; version: string; reason: string }
  | { kind: "failed"; version: string; reason: string }
  | { kind: "lost"; version: string };

/**
 * What a read of the controller tells of the install of `version`: running it, back on the old
 * release after a failed trial, refused before the restart, or still under way (`undefined`).
 */
export function installOutcome(
  version: string,
  update: ControllerUpdate,
): InstallOutcome | undefined {
  if (update.current === version) return { kind: "running", version };
  if (update.failure?.version === version) {
    return { kind: "rolled_back", version, reason: update.failure.reason };
  }
  const progress = update.progress;
  if (progress.state === "failed" && progress.version === version) {
    return { kind: "failed", version, reason: progress.reason };
  }
  return undefined;
}

/**
 * Reads the controller again every few seconds while `version` is being installed, through
 * `fetch`, until [`installOutcome`] tells how it ended; reads that fail (the controller is
 * restarting) are expected, until [`RESTART_LIMIT_MS`] has passed without an outcome.
 */
export function followInstall(options: {
  version: Accessor<string | undefined>;
  fetch: (signal: AbortSignal) => Promise<ControllerUpdate>;
  onUpdate: (update: ControllerUpdate) => void;
  onOutcome: (outcome: InstallOutcome) => void;
  now?: () => number;
}) {
  const now = options.now ?? Date.now;
  createEffect(options.version, (version) => {
    if (!version) return;
    const controller = new AbortController();
    const started = now();
    let busy = false;
    let finished = false;
    let generation = 0;
    let stop: (() => void) | undefined;
    let deadline: ReturnType<typeof setTimeout> | undefined;
    let expired = false;
    const lose = () => {
      if (finished) return;
      finished = true;
      clearTimeout(deadline);
      controller.abort();
      stop?.();
      options.onOutcome({ kind: "lost", version });
    };
    // A deadline that passes while the tab is hidden waits for it to become visible: the
    // visibility wake does one last read before deciding, instead of reporting a healthy
    // controller lost.
    const expire = () => {
      if (finished) return;
      if (document.hidden) {
        expired = true;
        return;
      }
      lose();
    };
    deadline = setTimeout(expire, Math.max(0, RESTART_LIMIT_MS - (now() - started)));
    stop = visibleInterval(() => {
      if (busy || finished || controller.signal.aborted) return;
      busy = true;
      const attempt = ++generation;
      void withTimeout(controller.signal, REQUEST_TIMEOUT_MS, options.fetch)
        .then((update) => {
          if (finished || controller.signal.aborted || attempt !== generation) return;
          options.onUpdate(update);
          const outcome = installOutcome(version, update);
          if (outcome) options.onOutcome(outcome);
          else if (expired) expire();
        })
        .catch(() => {
          if (finished || controller.signal.aborted || attempt !== generation) return;
          if (expired || now() - started > RESTART_LIMIT_MS) expire();
        })
        .finally(() => {
          if (attempt === generation) busy = false;
        });
    }, INSTALL_POLL_MS);
    return () => {
      finished = true;
      clearTimeout(deadline);
      controller.abort();
      stop?.();
    };
  });
}

/**
 * Follows the restart that puts a staged controller backup in place (D-129): reads `/health`
 * every few seconds and calls `onBack` once the controller answers after being away, or answers
 * with the restore no longer staged (a restart quicker than a read, or the restored controller
 * refusing a state read it no longer allows); `onLost` after [`RESTART_LIMIT_MS`] without either.
 * Returns a function that stops following.
 */
export function followRestore(options: {
  health: (signal: AbortSignal) => Promise<unknown>;
  state: (signal: AbortSignal) => Promise<RestoreState>;
  onBack: () => void;
  onLost: () => void;
  now?: () => number;
}): () => void {
  const now = options.now ?? Date.now;
  const controller = new AbortController();
  const started = now();
  let away = false;
  let busy = false;
  let finished = false;
  let expired = false;
  let stopFollow: (() => void) | undefined;
  let deadline: ReturnType<typeof setTimeout> | undefined;
  const stop = () => {
    clearTimeout(deadline);
    controller.abort();
    stopFollow?.();
  };
  const end = (then: () => void) => {
    if (finished) return;
    finished = true;
    stop();
    then();
  };
  // A deadline that passes while the tab is hidden waits for it to become visible and one last
  // read before deciding, so hiding the tab during a restore does not report the controller lost.
  const expire = () => {
    if (finished) return;
    if (document.hidden) {
      expired = true;
      return;
    }
    end(options.onLost);
  };
  const read = async () => {
    try {
      await withTimeout(controller.signal, REQUEST_TIMEOUT_MS, options.health);
    } catch {
      away = true;
      return false;
    }
    if (away) return true;
    try {
      return (
        (await withTimeout(controller.signal, REQUEST_TIMEOUT_MS, options.state)).state !== "ready"
      );
    } catch {
      return true;
    }
  };
  deadline = setTimeout(expire, Math.max(0, RESTART_LIMIT_MS - (now() - started)));
  stopFollow = visibleInterval(() => {
    if (busy || finished || controller.signal.aborted) return;
    busy = true;
    void read().then((back) => {
      busy = false;
      if (finished || controller.signal.aborted) return;
      if (back) end(options.onBack);
      else if (expired || now() - started > RESTART_LIMIT_MS) expire();
    });
  }, INSTALL_POLL_MS);
  return stop;
}
