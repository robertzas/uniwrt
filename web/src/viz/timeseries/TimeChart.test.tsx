import { fireEvent, render, screen } from "@solidjs/testing-library";
import { describe, expect, it, vi } from "vitest";
import type { Line } from "./data";
import { TimeChart } from "./TimeChart";

const lines: Line[] = [
  {
    label: "Down",
    color: "ok",
    at: [0, 60_000],
    values: [10, 30],
  },
  {
    label: "Up",
    color: "info",
    at: [0, 60_000],
    values: [5, 15],
  },
];

describe("TimeChart accessibility", () => {
  it("renders a screen-reader summary table and keyboard zoom", async () => {
    const onZoom = vi.fn();
    render(() => (
      <TimeChart
        title="Throughput"
        lines={lines}
        format={(v) => `${v} Mbps`}
        from={0}
        to={120_000}
        onZoom={onZoom}
      />
    ));
    const table = screen.getByRole("table", { name: "Throughput: latest, minimum and maximum" });
    // The summary table is clipped inside a one-pixel sr-only wrapper, not left to widen the page.
    expect(table).not.toHaveClass("sr-only");
    expect(table.parentElement).toHaveClass("sr-only");
    expect(table.parentElement?.parentElement).toBe(screen.getByRole("figure"));
    expect(table).toHaveTextContent("Series: Down");
    expect(table).toHaveTextContent("Latest: 30 Mbps");
    expect(table).toHaveTextContent("Minimum: 10 Mbps");
    const chart = screen.getByRole("img", { name: "Throughput" });
    chart.focus();
    fireEvent.keyDown(chart, { key: "+" });
    expect(onZoom).toHaveBeenCalledTimes(1);
    const [from, to] = onZoom.mock.calls[0] as [number, number];
    expect(to - from).toBe(60_000);
    expect((from + to) / 2).toBe(60_000);
    fireEvent.keyDown(chart, { key: "-" });
    expect(onZoom).toHaveBeenCalledTimes(2);
  });

  it("draws each legend swatch with its plotted line's dash pattern", () => {
    const many: Line[] = [
      { label: "One", color: "accent", at: [0], values: [1] },
      { label: "Two", color: "info", at: [0], values: [2] },
      { label: "Three", color: "warn", at: [0], values: [3] },
      { label: "Four", color: "ok", at: [0], values: [4] },
      { label: "Five", color: "crit", at: [0], values: [5] },
      { label: "Six", color: "band-6g", at: [0], values: [6] },
    ];
    const { container } = render(() => (
      <TimeChart title="Many" lines={many} format={(v) => `${v}`} />
    ));
    const swatches = [...container.querySelectorAll("figcaption svg line")];
    expect(swatches).toHaveLength(many.length);
    expect(swatches[0]).not.toHaveAttribute("stroke-dasharray");
    expect(swatches[1]).toHaveAttribute("stroke-dasharray", "7 4");
    expect(swatches[2]).toHaveAttribute("stroke-dasharray", "2 3");
    expect(swatches[3]).toHaveAttribute("stroke-dasharray", "9 3 2 3");
    expect(swatches[4]).toHaveAttribute("stroke-dasharray", "4 4");
    expect(swatches[5]).toHaveAttribute("stroke-dasharray", "12 4");
  });

  it("keeps loading and empty status outside the image and describes it", () => {
    const view = render(() => (
      <TimeChart title="Throughput" lines={[]} format={(v) => `${v} Mbps`} loading />
    ));
    const chart = screen.getByRole("img", { name: "Throughput" });
    const status = screen.getByRole("status");
    expect(chart).not.toContainElement(status);
    expect(status).toHaveTextContent("Loading…");
    expect(chart).toHaveAttribute("aria-describedby", status.id);
    view.unmount();

    render(() => (
      <TimeChart title="Throughput" lines={[]} format={(v) => `${v} Mbps`} empty="Nothing yet." />
    ));
    const empty = screen.getByRole("status");
    expect(screen.getByRole("img", { name: "Throughput" })).not.toContainElement(empty);
    expect(empty).toHaveTextContent("Nothing yet.");
  });
});
