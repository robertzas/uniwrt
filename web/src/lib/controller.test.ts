import { createRoot, flush } from "solid-js";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { ControllerUpdate } from "../api/gen/ControllerUpdate";
import type { RestoreState } from "../api/gen/RestoreState";
import { controllerUpdate } from "../test/controller";
import {
  followInstall,
  followRestore,
  INSTALL_POLL_MS,
  REQUEST_TIMEOUT_MS,
  RESTART_LIMIT_MS,
} from "./controller";

describe("followInstall", () => {
  const setHidden = (hidden: boolean) =>
    Object.defineProperty(document, "hidden", { configurable: true, value: hidden });

  beforeEach(() => {
    vi.useFakeTimers();
    setHidden(false);
  });
  afterEach(() => {
    setHidden(false);
    vi.useRealTimers();
    vi.restoreAllMocks();
  });

  it("keeps one install read in flight across a visibility wake and stops after unmount", async () => {
    const resolvers: ((value: ControllerUpdate) => void)[] = [];
    const fetch = vi.fn(
      (_signal: AbortSignal) => new Promise<ControllerUpdate>((resolve) => resolvers.push(resolve)),
    );
    const onUpdate = vi.fn();
    const onOutcome = vi.fn();
    const dispose = createRoot((stop) => {
      followInstall({ version: () => "1.2.4", fetch, onUpdate, onOutcome });
      return stop;
    });
    flush();
    await vi.advanceTimersByTimeAsync(INSTALL_POLL_MS);
    expect(fetch).toHaveBeenCalledTimes(1);

    setHidden(true);
    document.dispatchEvent(new Event("visibilitychange"));
    setHidden(false);
    document.dispatchEvent(new Event("visibilitychange"));
    expect(fetch).toHaveBeenCalledTimes(1);
    await vi.advanceTimersByTimeAsync(INSTALL_POLL_MS);
    expect(fetch).toHaveBeenCalledTimes(1);

    const update = controllerUpdate({ current: "1.2.4" });
    resolvers[0]?.(update);
    await vi.advanceTimersByTimeAsync(0);
    expect(onUpdate).toHaveBeenCalledWith(update);
    expect(onOutcome).toHaveBeenCalledWith({ kind: "running", version: "1.2.4" });
    await vi.advanceTimersByTimeAsync(INSTALL_POLL_MS);
    expect(fetch).toHaveBeenCalledTimes(2);

    // Unmounted: a late response is ignored.
    dispose();
    resolvers[1]?.(controllerUpdate({ current: "1.2.4" }));
    await vi.advanceTimersByTimeAsync(0);
    expect(onUpdate).toHaveBeenCalledTimes(1);
  });

  it("aborts a hung read and reports lost at the deadline", async () => {
    const signals: AbortSignal[] = [];
    const fetch = vi.fn((signal: AbortSignal) => {
      signals.push(signal);
      return new Promise<ControllerUpdate>(() => {});
    });
    const onUpdate = vi.fn();
    const onOutcome = vi.fn();
    let dispose: () => void = () => {};
    createRoot((stop) => {
      dispose = stop;
      followInstall({ version: () => "1.2.4", fetch, onUpdate, onOutcome });
    });
    flush();
    await vi.advanceTimersByTimeAsync(INSTALL_POLL_MS);
    expect(fetch).toHaveBeenCalledTimes(1);
    expect(signals[0]?.aborted).toBe(false);

    await vi.advanceTimersByTimeAsync(REQUEST_TIMEOUT_MS);
    expect(signals[0]?.aborted).toBe(true);

    await vi.advanceTimersByTimeAsync(RESTART_LIMIT_MS);
    expect(onOutcome).toHaveBeenCalledWith({ kind: "lost", version: "1.2.4" });
    expect(onOutcome).toHaveBeenCalledTimes(1);
    expect(onUpdate).not.toHaveBeenCalled();
    const calls = fetch.mock.calls.length;
    await vi.advanceTimersByTimeAsync(60_000);
    expect(fetch).toHaveBeenCalledTimes(calls);
    dispose();
  });
});

describe("followRestore", () => {
  beforeEach(() => {
    vi.useFakeTimers();
  });
  afterEach(() => {
    vi.useRealTimers();
    vi.restoreAllMocks();
  });

  it("aborts hung reads and reports lost at the deadline when the controller never answers", async () => {
    const signals: AbortSignal[] = [];
    const health = vi.fn((signal: AbortSignal) => {
      signals.push(signal);
      return new Promise<unknown>(() => {});
    });
    const state = vi.fn(async (_signal: AbortSignal): Promise<RestoreState> => ({ state: "none" }));
    const onBack = vi.fn();
    const onLost = vi.fn();
    const stop = followRestore({ health, state, onBack, onLost });
    await vi.advanceTimersByTimeAsync(INSTALL_POLL_MS);
    expect(health).toHaveBeenCalledTimes(1);
    expect(signals[0]?.aborted).toBe(false);

    await vi.advanceTimersByTimeAsync(REQUEST_TIMEOUT_MS);
    expect(signals[0]?.aborted).toBe(true);
    expect(state).not.toHaveBeenCalled();

    await vi.advanceTimersByTimeAsync(RESTART_LIMIT_MS);
    expect(onLost).toHaveBeenCalledTimes(1);
    expect(onBack).not.toHaveBeenCalled();
    const calls = health.mock.calls.length;
    await vi.advanceTimersByTimeAsync(60_000);
    expect(health).toHaveBeenCalledTimes(calls);
    stop();
  });
});
