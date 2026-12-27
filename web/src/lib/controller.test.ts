import { createRoot, flush } from "solid-js";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { ControllerUpdate } from "../api/gen/ControllerUpdate";
import { controllerUpdate } from "../test/controller";
import { followInstall, INSTALL_POLL_MS } from "./controller";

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
    await Promise.resolve();
    await Promise.resolve();
    expect(onUpdate).toHaveBeenCalledWith(update);
    expect(onOutcome).toHaveBeenCalledWith({ kind: "running", version: "1.2.4" });
    await vi.advanceTimersByTimeAsync(INSTALL_POLL_MS);
    expect(fetch).toHaveBeenCalledTimes(2);

    // Unmounted: a late response is ignored.
    dispose();
    resolvers[1]?.(controllerUpdate({ current: "1.2.4" }));
    await Promise.resolve();
    await Promise.resolve();
    expect(onUpdate).toHaveBeenCalledTimes(1);
  });
});
