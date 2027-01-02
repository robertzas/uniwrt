import { render, screen } from "@solidjs/testing-library";
import { createSignal } from "solid-js";
import { afterEach, describe, expect, it, vi } from "vitest";
import { FormField, focusFirstInvalid, INPUT } from "./FormField";
import { TextField } from "./TextField";

describe("FormField and INPUT", () => {
  afterEach(() => {
    vi.restoreAllMocks();
    vi.useRealTimers();
  });

  it("links a label and note to the control and marks errors invalid", async () => {
    const [error, setError] = createSignal<string | undefined>("Give it a name");
    render(() => (
      <FormField label="SSID" error={error()} hint="Up to 32 characters">
        <input class={INPUT} />
      </FormField>
    ));
    const input = screen.getByLabelText("SSID");
    expect(input).toHaveClass("border-edge-strong");
    expect(input).toHaveClass("focus-visible:outline-2", "focus-visible:outline-accent");
    expect(input.className).not.toContain("ring-accent/30");
    expect(input.className).not.toContain("outline-none");
    expect(input).toHaveAttribute("aria-invalid", "true");
    const note = screen.getByRole("alert");
    expect(note).toHaveTextContent("Give it a name");
    expect(input).toHaveAttribute("aria-describedby", note.id);

    setError(undefined);
    await Promise.resolve();
    expect(input).not.toHaveAttribute("aria-invalid");
    expect(input).toHaveAttribute("aria-describedby", note.id);
    expect(screen.getByText("Up to 32 characters")).toBeInTheDocument();
  });

  it("respects an explicit for and focuses the first invalid field", () => {
    render(() => (
      <form>
        <FormField label="Name" for="custom-name" error="Required">
          <input id="custom-name" />
        </FormField>
        <button type="button">Save</button>
      </form>
    ));
    expect(screen.getByLabelText("Name")).toHaveAttribute("id", "custom-name");
    vi.useFakeTimers();
    const form = screen.getByLabelText("Name").closest("form");
    focusFirstInvalid(form);
    vi.advanceTimersByTime(1);
    expect(document.activeElement).toBe(screen.getByLabelText("Name"));
  });

  it("uses the solid focus outline on TextField too", () => {
    render(() => <TextField label="Name" value="" onInput={() => {}} />);
    const input = screen.getByLabelText("Name");
    expect(input).toHaveClass("focus-visible:outline-2", "focus-visible:outline-accent");
    expect(input.className).not.toContain("ring-accent/30");
    expect(input.className).not.toContain("outline-none");
  });
});
