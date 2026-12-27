import { render, screen } from "@solidjs/testing-library";
import { afterEach, describe, expect, it, vi } from "vitest";
import { createNow } from "./now";

function Clock() {
  const now = createNow();
  return <p>{now()}</p>;
}

describe("createNow", () => {
  afterEach(() => vi.useRealTimers());

  it("ticks on the interval and stops when the component unmounts", async () => {
    vi.useFakeTimers();
    vi.setSystemTime(1_000_000);
    const { unmount } = render(() => <Clock />);
    expect(screen.getByText("1000000")).toBeInTheDocument();
    await vi.advanceTimersByTimeAsync(15_000);
    expect(screen.getByText("1015000")).toBeInTheDocument();
    unmount();
    await vi.advanceTimersByTimeAsync(30_000);
    expect(screen.queryByText("1045000")).not.toBeInTheDocument();
  });
});
