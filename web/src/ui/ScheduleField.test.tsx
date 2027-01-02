import { render, screen, within } from "@solidjs/testing-library";
import { afterEach, describe, expect, it, vi } from "vitest";
import { focusFirstInvalid } from "./FormField";
import { ScheduleField } from "./ScheduleField";

afterEach(() => vi.useRealTimers());

describe("ScheduleField", () => {
  it("associates its error with the time inputs and focuses the first invalid one", () => {
    render(() => (
      <form>
        <ScheduleField
          title="Schedule"
          label="Only on at certain times"
          hint="In the site's time zone."
          scheduled={true}
          spans={[{ days: ["mon", "tue"], from: "07:00", to: "07:00" }]}
          error="The times overlap"
          onChange={() => {}}
        />
      </form>
    ));
    const alert = screen.getByRole("alert");
    expect(alert).toHaveTextContent("The times overlap");
    const from = screen.getByLabelText("From, time 1");
    const to = screen.getByLabelText("To, time 1");
    expect(from).toHaveAttribute("aria-invalid", "true");
    expect(from).toHaveAttribute("aria-describedby", alert.id);
    expect(to).toHaveAttribute("aria-invalid", "true");
    expect(to).toHaveAttribute("aria-describedby", alert.id);
    vi.useFakeTimers();
    focusFirstInvalid(from.closest("form"));
    vi.advanceTimersByTime(1);
    expect(from).toHaveFocus();
  });

  it("names each repeated time span and its controls distinctly", () => {
    render(() => (
      <ScheduleField
        title="Schedule"
        label="Only on at certain times"
        hint="In the site's time zone."
        scheduled={true}
        spans={[
          { days: ["mon", "tue"], from: "07:00", to: "09:00" },
          { days: ["sat"], from: "18:00", to: "22:00" },
        ]}
        error={undefined}
        onChange={() => {}}
      />
    ));
    const first = screen.getByRole("group", { name: "Time 1" });
    const second = screen.getByRole("group", { name: "Time 2" });
    expect(within(first).getByLabelText("From, time 1")).toHaveValue("07:00");
    expect(within(first).getByLabelText("To, time 1")).toHaveValue("09:00");
    expect(within(first).getByRole("button", { name: "Monday, time 1" })).toHaveAttribute(
      "aria-pressed",
      "true",
    );
    expect(within(first).getByRole("button", { name: "Remove time 1" })).toBeInTheDocument();
    expect(within(second).getByLabelText("From, time 2")).toHaveValue("18:00");
    expect(within(second).getByRole("button", { name: "Saturday, time 2" })).toHaveAttribute(
      "aria-pressed",
      "true",
    );
    expect(within(second).getByRole("button", { name: "Remove time 2" })).toBeInTheDocument();
  });
});
