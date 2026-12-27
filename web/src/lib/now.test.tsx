import { render, screen } from "@solidjs/testing-library";
import { afterEach, describe, expect, it, vi } from "vitest";
import { createNow } from "./now";

function Clock() {
  const now = createNow();
  return <p>{now()}</p>;
}

describe("createNow", () => {
  afterEach(() => {
    vi.useRealTimers();
    vi.restoreAllMocks();
  });

  it("ticks on the interval and clears its timer when the component unmounts", async () => {
    vi.useFakeTimers();
    vi.setSystemTime(1_000_000);
    const setIntervalSpy = vi.spyOn(globalThis, "setInterval");
    const clearIntervalSpy = vi.spyOn(globalThis, "clearInterval");
    const { unmount } = render(() => <Clock />);
    expect(screen.getByText("1000000")).toBeInTheDocument();
    const call = setIntervalSpy.mock.calls.findIndex(([, ms]) => ms === 15_000);
    expect(call).toBeGreaterThanOrEqual(0);
    const timer = setIntervalSpy.mock.results[call]?.value;
    await vi.advanceTimersByTimeAsync(15_000);
    expect(screen.getByText("1015000")).toBeInTheDocument();
    unmount();
    expect(clearIntervalSpy).toHaveBeenCalledWith(timer);
    await vi.advanceTimersByTimeAsync(30_000);
    expect(clearIntervalSpy).toHaveBeenCalledTimes(1);
  });
});
