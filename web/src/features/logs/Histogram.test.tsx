import { fireEvent, render, screen, waitFor } from "@solidjs/testing-library";
import { describe, expect, it, vi } from "vitest";
import type { LogHistogram } from "../../api/gen/LogHistogram";
import { Histogram } from "./Histogram";

function histogram(): LogHistogram {
  return {
    from: 0,
    to: 4_000,
    step_ms: 1_000,
    buckets: [
      { start: 0, counts: [0, 0, 0, 1, 0, 0, 0, 0] },
      { start: 1_000, counts: [0, 0, 0, 0, 2, 0, 0, 0] },
      { start: 2_000, counts: [0, 0, 0, 0, 0, 0, 3, 0] },
      { start: 3_000, counts: [0, 0, 0, 0, 0, 0, 0, 4] },
    ],
  };
}

describe("Histogram accessibility", () => {
  it("navigates buckets and zooms with the keyboard, with instructions and a live readout", async () => {
    const onZoom = vi.fn();
    const onZoomOut = vi.fn();
    render(() => (
      <Histogram
        data={histogram()}
        failed={false}
        onWidth={() => undefined}
        onZoom={onZoom}
        onZoomOut={onZoomOut}
      />
    ));
    const plot = screen.getByRole("img", {
      name: "Log volume: 10 entries, 1 errors and 2 warnings",
    });
    expect(plot).toHaveAttribute("tabindex", "0");
    const instructions = document.getElementById(plot.getAttribute("aria-describedby") ?? "");
    expect(instructions).toHaveTextContent(/left and right arrow keys/);
    expect(instructions).toHaveTextContent(/Shift\+Enter/);
    const live = document.querySelector('[aria-live="polite"]') as HTMLElement;
    expect(live).toBeInTheDocument();

    fireEvent.focus(plot);
    await waitFor(() => expect(live).toHaveTextContent(/Errors 1/));
    fireEvent.keyDown(plot, { key: "ArrowRight" });
    await waitFor(() => expect(live).toHaveTextContent(/Warnings 2/));
    fireEvent.keyDown(plot, { key: "Enter" });
    expect(onZoom).toHaveBeenLastCalledWith(1_000, 2_000);

    fireEvent.keyDown(plot, { key: "End" });
    await waitFor(() => expect(live).toHaveTextContent(/Debug 4/));
    fireEvent.keyDown(plot, { key: "Enter" });
    expect(onZoom).toHaveBeenLastCalledWith(3_000, 4_000);
    expect(onZoom).toHaveBeenCalledTimes(2);

    fireEvent.keyDown(plot, { key: "Home" });
    fireEvent.keyDown(plot, { key: "ArrowLeft" });
    expect(onZoom).toHaveBeenCalledTimes(2);
    fireEvent.keyDown(plot, { key: "Enter", shiftKey: true });
    expect(onZoomOut).toHaveBeenCalledTimes(1);
    expect(onZoom).toHaveBeenCalledTimes(2);
  });
});
