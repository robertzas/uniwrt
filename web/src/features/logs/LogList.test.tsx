import { fireEvent, render, screen, waitFor } from "@solidjs/testing-library";
import { createSignal } from "solid-js";
import { describe, expect, it, vi } from "vitest";
import type { LogRecord } from "../../api/gen/LogRecord";
import { LogList } from "./LogList";

function record(id: number): LogRecord {
  return {
    id,
    received: 1_800_000_000_000 - id * 1_000,
    node: 1,
    host: null,
    via: "agent",
    pattern: null,
    seq: id,
    time: 1_800_000_000_000 - id * 1_000,
    facility: 3,
    severity: "info",
    program: "netifd",
    pid: null,
    message: `entry ${id}`,
  };
}

/** jsdom has no layout: give the scroll box a height for the virtualizer. */
function withHeight(run: () => Promise<void> | void) {
  const height = Object.getOwnPropertyDescriptor(HTMLElement.prototype, "clientHeight");
  const offset = Object.getOwnPropertyDescriptor(HTMLElement.prototype, "offsetHeight");
  const scroll = Object.getOwnPropertyDescriptor(HTMLElement.prototype, "scrollHeight");
  Object.defineProperty(HTMLElement.prototype, "clientHeight", {
    configurable: true,
    get: () => 600,
  });
  Object.defineProperty(HTMLElement.prototype, "offsetHeight", {
    configurable: true,
    get: () => 31,
  });
  Object.defineProperty(HTMLElement.prototype, "scrollHeight", {
    configurable: true,
    get: () => 10_000,
  });
  return Promise.resolve()
    .then(run)
    .finally(() => {
      if (height) Object.defineProperty(HTMLElement.prototype, "clientHeight", height);
      else Reflect.deleteProperty(HTMLElement.prototype, "clientHeight");
      if (offset) Object.defineProperty(HTMLElement.prototype, "offsetHeight", offset);
      else Reflect.deleteProperty(HTMLElement.prototype, "offsetHeight");
      if (scroll) Object.defineProperty(HTMLElement.prototype, "scrollHeight", scroll);
      else Reflect.deleteProperty(HTMLElement.prototype, "scrollHeight");
    });
}

const row = (item: LogRecord) => (
  <button type="button" data-testid={`row-${item.id}`}>
    {item.message}
  </button>
);

describe("the virtualized log list", () => {
  it("renders only the visible entries above the threshold", async () => {
    const total = 300;
    const records = Array.from({ length: total }, (_, i) => record(total - i));
    await withHeight(async () => {
      render(() => (
        <LogList
          records={records}
          row={row}
          onFollow={() => {}}
          onEnd={() => {}}
          footer={<div>Footer</div>}
          empty={<div>Empty</div>}
        />
      ));
      const list = await screen.findByRole("list", { name: "Log entries" });
      expect(list).toBeVisible();
      await waitFor(() => expect(screen.getAllByTestId(/^row-/).length).toBeGreaterThan(0));
      expect(screen.getAllByTestId(/^row-/).length).toBeLessThan(total);
      expect(screen.getByText("Footer")).toBeVisible();
    });
  });

  it("scrolls the virtualized list by keyboard with a named region and hint", async () => {
    const total = 300;
    const records = Array.from({ length: total }, (_, i) => record(total - i));
    const onFollow = vi.fn();
    await withHeight(async () => {
      render(() => (
        <LogList
          records={records}
          row={row}
          onFollow={onFollow}
          onEnd={() => {}}
          footer={<div>Footer</div>}
          empty={<div>Empty</div>}
        />
      ));
      const region = await screen.findByRole("region", { name: "Log entries" });
      expect(region).toHaveAttribute("tabindex", "0");
      const hintId = region.getAttribute("aria-describedby");
      expect(hintId).toBeTruthy();
      expect(document.getElementById(hintId ?? "")).toHaveTextContent(
        /Scroll the log entries with the arrow keys/,
      );
      region.focus();
      fireEvent.keyDown(region, { key: "ArrowDown" });
      expect(region.scrollTop).toBe(31);
      expect(onFollow).toHaveBeenLastCalledWith(false);
      fireEvent.keyDown(region, { key: "End" });
      expect(region.scrollTop).toBe(9400);
      fireEvent.keyDown(region, { key: "Home" });
      expect(region.scrollTop).toBe(0);
    });
  });

  it("keeps a virtualized row's DOM and focus when a live entry arrives", async () => {
    const total = 300;
    const initial = Array.from({ length: total }, (_, i) => record(total - i));
    const [records, setRecords] = createSignal(initial);
    await withHeight(async () => {
      render(() => (
        <LogList
          records={records()}
          row={row}
          onFollow={() => {}}
          onEnd={() => {}}
          footer={<div>Footer</div>}
          empty={<div>Empty</div>}
        />
      ));
      const existing = await screen.findByTestId("row-300");
      const element = existing;
      existing.focus();
      expect(existing).toHaveFocus();

      setRecords([record(301), ...initial]);
      await screen.findByTestId("row-301");
      expect(screen.getByTestId("row-300")).toBe(element);
      expect(element).toHaveFocus();
    });
  });

  it("keeps focus on a short list's row when a live entry arrives", async () => {
    const initial = [record(3), record(2), record(1)];
    const [records, setRecords] = createSignal(initial);
    render(() => (
      <LogList
        records={records()}
        row={row}
        onFollow={() => {}}
        onEnd={() => {}}
        footer={<div>Footer</div>}
        empty={<div>Empty</div>}
      />
    ));
    const existing = screen.getByTestId("row-3");
    existing.focus();
    setRecords([record(4), ...initial]);
    expect(await screen.findByTestId("row-4")).toBeVisible();
    expect(screen.getByTestId("row-3")).toBe(existing);
    expect(existing).toHaveFocus();
  });
});
