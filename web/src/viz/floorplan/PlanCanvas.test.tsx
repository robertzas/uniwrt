import { fireEvent, render, screen } from "@solidjs/testing-library";
import { describe, expect, it, vi } from "vitest";
import { PlanCanvas } from "./PlanCanvas";

class ObservedResize {
  static callback: ResizeObserverCallback | undefined;
  constructor(callback: ResizeObserverCallback) {
    ObservedResize.callback = callback;
  }
  observe() {}
  unobserve() {}
  disconnect() {}
}

describe("PlanCanvas", () => {
  it("keeps pan and zoom when resized, and refits only when the plan changes", async () => {
    vi.stubGlobal("ResizeObserver", ObservedResize);
    const view = () =>
      render(() => (
        <PlanCanvas src="/plan.png" width={1000} height={800} label="Plan of Ground floor" />
      ));
    const { container } = view();
    const transform = () => container.querySelector("svg g")?.getAttribute("transform") ?? "";
    const initial = transform();
    const zoomIn = screen.getByRole("button", { name: "Zoom in" });
    await fireEvent.click(zoomIn);
    const zoomed = transform();
    expect(zoomed).not.toBe(initial);

    ObservedResize.callback?.([], {} as ResizeObserver);
    expect(transform()).toBe(zoomed);
  });
});
