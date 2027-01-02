import { render, screen, waitFor } from "@solidjs/testing-library";
import { createSignal } from "solid-js";
import { describe, expect, it } from "vitest";
import { createStepFocus, focusOnMount } from "./focus";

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

describe("createStepFocus", () => {
  it("announces each step and moves focus on changes, not the first step", async () => {
    const [step, setStep] = createSignal("one");
    function Wizard() {
      const focus = createStepFocus(step, () => `Step ${step()}`);
      return (
        <>
          <p role="status">{focus.announcement()}</p>
          <div ref={focus.ref} tabindex="-1">
            {step()}
          </div>
          <button type="button">Initial</button>
        </>
      );
    }
    render(() => <Wizard />);
    const initial = screen.getByRole("button", { name: "Initial" });
    initial.focus();
    expect(screen.getByRole("status")).toHaveTextContent("Step one");
    await Promise.resolve();
    expect(initial).toHaveFocus();
    setStep("two");
    await waitFor(() => expect(screen.getByRole("status")).toHaveTextContent("Step two"));
    await waitFor(() => expect(document.activeElement).toHaveAttribute("tabindex", "-1"));
  });
});
