import { render, screen } from "@solidjs/testing-library";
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
    const from = screen.getByLabelText("From");
    const to = screen.getByLabelText("To");
    expect(from).toHaveAttribute("aria-invalid", "true");
    expect(from).toHaveAttribute("aria-describedby", alert.id);
    expect(to).toHaveAttribute("aria-invalid", "true");
    expect(to).toHaveAttribute("aria-describedby", alert.id);
    vi.useFakeTimers();
    focusFirstInvalid(from.closest("form"));
    vi.advanceTimersByTime(1);
    expect(from).toHaveFocus();
  });
});
