import { render, screen, waitFor } from "@solidjs/testing-library";
import { createSignal } from "solid-js";
import { describe, expect, it } from "vitest";
import { focusOnMount } from "./focus";

describe("focusOnMount", () => {
  it("focuses the control after it appears", async () => {
    render(() => (
      <button type="button" ref={focusOnMount}>
        Delete
      </button>
    ));
    await waitFor(() => expect(screen.getByRole("button", { name: "Delete" })).toHaveFocus());
  });

  it("does not focus a removed control", async () => {
    const [shown, setShown] = createSignal(true);
    render(() => (
      <>
        <button type="button">Other</button>
        {shown() && (
          <button type="button" ref={focusOnMount}>
            Confirm
          </button>
        )}
      </>
    ));
    setShown(false);
    await Promise.resolve();
    expect(screen.getByRole("button", { name: "Other" })).not.toHaveFocus();
  });
});
