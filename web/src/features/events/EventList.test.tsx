import { render, screen, waitFor } from "@solidjs/testing-library";
import { describe, expect, it } from "vitest";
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

describe("the virtualized event list", () => {
  it("renders only the visible rows of a list above the threshold", async () => {
    const total = VIRTUALIZE_ABOVE + 100;
    const events = Array.from({ length: total }, (_, i) => event(total - i));
    const height = Object.getOwnPropertyDescriptor(HTMLElement.prototype, "clientHeight");
    Object.defineProperty(HTMLElement.prototype, "clientHeight", {
      configurable: true,
      get: () => 600,
    });
    try {
      render(() => (
        <EventList
          days={[{ day: "2026-12-27", label: "Today", events }]}
          row={(item) => <li data-testid="event-row">{item.id}</li>}
        />
      ));
      const list = await screen.findByRole("list", { name: "Events" });
      expect(list).toBeVisible();
      await waitFor(() => expect(screen.getAllByTestId("event-row").length).toBeGreaterThan(0));
      // The day heading is part of the virtualized list and only a window of the rows is mounted.
      expect(screen.getByRole("heading", { name: "Today" })).toBeVisible();
      expect(screen.getAllByTestId("event-row").length).toBeLessThan(total);
    } finally {
      if (height) Object.defineProperty(HTMLElement.prototype, "clientHeight", height);
      else Reflect.deleteProperty(HTMLElement.prototype, "clientHeight");
    }
  });
});
