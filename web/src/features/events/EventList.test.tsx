import { fireEvent, render, screen, waitFor } from "@solidjs/testing-library";
import { createSignal } from "solid-js";
import { describe, expect, it, vi } from "vitest";
import type { EventRecord } from "../../api/gen/EventRecord";
import { EventList, VIRTUALIZE_ABOVE } from "./EventList";

function event(id: number): EventRecord {
  return {
    id,
    at: 1_800_000_000_000 - id * 1_000,
    last_at: 1_800_000_000_000 - id * 1_000,
    count: 1,
    level: "info",
    category: "system",
    node: 1,
    client: null,
    condition: null,
    what: { kind: "node_adopted" },
  };
}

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
    get: () => 52,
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

describe("the virtualized event list", () => {
  it("renders only the visible rows of a list above the threshold, all measured with data-index", async () => {
    const total = VIRTUALIZE_ABOVE + 100;
    const events = Array.from({ length: total }, (_, i) => event(total - i));
    const warn = vi.spyOn(console, "warn").mockImplementation(() => {});
    await withHeight(async () => {
      render(() => (
        <EventList
          days={[{ day: "2026-12-27", label: "Today", events }]}
          row={(item, ref) => (
            <li ref={ref} data-testid="event-row">
              {item.id}
            </li>
          )}
        />
      ));
      const list = await screen.findByRole("list", { name: "Events" });
      expect(list).toBeVisible();
      await waitFor(() => expect(screen.getAllByTestId("event-row").length).toBeGreaterThan(0));
      // The day heading is part of the virtualized list and only a window of the rows is mounted.
      const heading = screen.getByRole("heading", { name: "Today" });
      expect(heading).toBeVisible();
      const day = heading.closest("li");
      expect(day).toHaveAttribute("data-index", "0");
      expect(screen.getAllByTestId("event-row").length).toBeLessThan(total);
      for (const row of screen.getAllByTestId("event-row")) {
        expect(row).toHaveAttribute("data-index");
      }
      expect(warn.mock.calls.some((call) => String(call[0]).includes("data-index"))).toBe(false);
    });
    warn.mockRestore();
  });

  it("gives virtualized event rows their position and a keyboard-scrollable region", async () => {
    const total = VIRTUALIZE_ABOVE + 100;
    const events = Array.from({ length: total }, (_, i) => event(total - i));
    await withHeight(async () => {
      render(() => (
        <EventList
          days={[{ day: "2026-12-27", label: "Today", events }]}
          row={(item, ref) => (
            <li ref={ref} data-testid="event-row">
              {item.id}
            </li>
          )}
        />
      ));
      const region = await screen.findByRole("region", { name: "Events" });
      expect(region).toHaveAttribute("tabindex", "0");
      const hint = document.getElementById(region.getAttribute("aria-describedby") ?? "");
      expect(hint).toHaveTextContent(/Scroll the events with the arrow keys/);
      region.focus();
      fireEvent.keyDown(region, { key: "ArrowDown" });
      expect(region.scrollTop).toBe(52);
      fireEvent.keyDown(region, { key: "Home" });
      expect(region.scrollTop).toBe(0);

      const row = (await screen.findAllByTestId("event-row"))[0] as HTMLElement;
      // Item 0 is the day heading, so the first event is item 2 of the list.
      expect(row).toHaveAttribute("aria-setsize", String(total + 1));
      expect(row).toHaveAttribute("aria-posinset", "2");
    });
  });

  it("keeps a row's DOM and focus when a live event arrives above it", async () => {
    const total = VIRTUALIZE_ABOVE + 100;
    const initial = Array.from({ length: total }, (_, i) => event(total - i));
    const [days, setDays] = createSignal([{ day: "2026-12-27", label: "Today", events: initial }]);
    await withHeight(async () => {
      render(() => (
        <EventList
          days={days()}
          row={(item, ref) => (
            <li ref={ref}>
              <button type="button" data-testid={`event-${item.id}`}>
                {item.id}
              </button>
            </li>
          )}
        />
      ));
      const existing = await screen.findByTestId(`event-${total}`);
      const row = existing.closest("li");
      existing.focus();
      expect(existing).toHaveFocus();

      const newest = event(total + 1);
      setDays([{ day: "2026-12-27", label: "Today", events: [newest, ...initial] }]);
      await screen.findByTestId(`event-${total + 1}`);
      expect(screen.getByTestId(`event-${total}`)).toBe(existing);
      expect(existing.closest("li")).toBe(row);
      expect(existing).toHaveFocus();
    });
  });

  it("refreshes a folded repeat's count and last_at in place, keeping its row and focus", async () => {
    const total = VIRTUALIZE_ABOVE + 100;
    const initial = Array.from({ length: total }, (_, i) => event(total - i));
    const target = initial[0] as EventRecord;
    const folded = { ...target, count: 4, last_at: target.last_at + 5_000 };
    const [days, setDays] = createSignal([{ day: "2026-12-27", label: "Today", events: initial }]);
    await withHeight(async () => {
      render(() => (
        <EventList
          days={days()}
          row={(item, ref) => (
            <li ref={ref}>
              <button type="button" data-testid={`event-${item.id}`}>
                {item.count}:{item.last_at}
              </button>
            </li>
          )}
        />
      ));
      const existing = await screen.findByTestId(`event-${target.id}`);
      const row = existing.closest("li");
      expect(existing).toHaveTextContent(`1:${target.last_at}`);
      existing.focus();
      expect(existing).toHaveFocus();

      const next = days()[0]?.events.map((item) => (item.id === target.id ? folded : item)) ?? [];
      setDays([{ day: "2026-12-27", label: "Today", events: next }]);
      await waitFor(() => expect(existing).toHaveTextContent(`${folded.count}:${folded.last_at}`));
      expect(screen.getByTestId(`event-${target.id}`)).toBe(existing);
      expect(existing.closest("li")).toBe(row);
      expect(existing).toHaveFocus();
    });
  });
});
