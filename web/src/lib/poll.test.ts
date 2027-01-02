import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { visibleInterval } from "./poll";

function setHidden(hidden: boolean) {
  Object.defineProperty(document, "hidden", { configurable: true, value: hidden });
}

describe("visibleInterval", () => {
  beforeEach(() => {
    vi.useFakeTimers();
    setHidden(false);
  });
  afterEach(() => {
    setHidden(false);
    vi.useRealTimers();
  });

  it("runs while visible, stops while hidden, and catches up when visible again", () => {
    const run = vi.fn();
    const stop = visibleInterval(run, 1000);
    vi.advanceTimersByTime(2000);
    expect(run).toHaveBeenCalledTimes(2);

    setHidden(true);
    document.dispatchEvent(new Event("visibilitychange"));
    vi.advanceTimersByTime(5000);
    expect(run).toHaveBeenCalledTimes(2);

    setHidden(false);
    document.dispatchEvent(new Event("visibilitychange"));
    expect(run).toHaveBeenCalledTimes(3);
    vi.advanceTimersByTime(1000);
    expect(run).toHaveBeenCalledTimes(4);

    stop();
    vi.advanceTimersByTime(5000);
    expect(run).toHaveBeenCalledTimes(4);
  });

  it("does not start while hidden", () => {
    setHidden(true);
    const run = vi.fn();
    const stop = visibleInterval(run, 500);
    vi.advanceTimersByTime(2000);
    expect(run).not.toHaveBeenCalled();
    setHidden(false);
    document.dispatchEvent(new Event("visibilitychange"));
    expect(run).toHaveBeenCalledTimes(1);
    stop();
  });
});
