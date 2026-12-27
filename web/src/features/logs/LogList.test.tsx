import { render, screen, waitFor } from "@solidjs/testing-library";
import { describe, expect, it } from "vitest";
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

describe("the virtualized log list", () => {
  it("renders only the visible entries above the threshold", async () => {
    const total = 300;
    const records = Array.from({ length: total }, (_, i) => record(total - i));
    const height = Object.getOwnPropertyDescriptor(HTMLElement.prototype, "clientHeight");
    Object.defineProperty(HTMLElement.prototype, "clientHeight", {
      configurable: true,
      get: () => 600,
    });
    try {
      render(() => (
        <LogList
          records={records}
          row={(item) => <span data-testid="log-row">{item.id}</span>}
          onFollow={() => {}}
          onEnd={() => {}}
          footer={<div>Footer</div>}
          empty={<div>Empty</div>}
        />
      ));
      const list = await screen.findByRole("list", { name: "Log entries" });
      expect(list).toBeVisible();
      await waitFor(() => expect(screen.getAllByTestId("log-row").length).toBeGreaterThan(0));
      expect(screen.getAllByTestId("log-row").length).toBeLessThan(total);
      expect(screen.getByText("Footer")).toBeVisible();
    } finally {
      if (height) Object.defineProperty(HTMLElement.prototype, "clientHeight", height);
      else Reflect.deleteProperty(HTMLElement.prototype, "clientHeight");
    }
  });
});
