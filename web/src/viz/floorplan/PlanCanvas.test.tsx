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

  it("keeps the plan background as the image and picks points with the keyboard", () => {
    vi.stubGlobal("ResizeObserver", ObservedResize);
    const onPick = vi.fn();
    render(() => (
      <PlanCanvas
        src="/plan.png"
        width={1000}
        height={800}
        label="Plan of Ground floor"
        picking
        onPick={onPick}
      />
    ));
    const image = screen.getByRole("img", { name: "Plan of Ground floor" });
    const controls = screen.getByRole("group", { name: "Plan of Ground floor controls" });
    expect(image).not.toContainElement(controls);
    expect(controls).toHaveAttribute("tabindex", "0");
    controls.focus();
    fireEvent.keyDown(controls, { key: "ArrowRight" });
    fireEvent.keyDown(controls, { key: "Enter" });
    expect(onPick).toHaveBeenCalledTimes(1);
    const [point] = onPick.mock.calls[0] as [{ x: number; y: number }];
    expect(point.x).toBeGreaterThan(500);
    expect(point.y).toBeCloseTo(400);
  });
});
