import { render, screen } from "@solidjs/testing-library";
import { createMemo, createSignal } from "solid-js";
import { describe, expect, it } from "vitest";
import { takeDiagnostics } from "./diagnostics";

// The setup's guard (D-158): these findings would fail the test that caused them.
describe("Solid's dev diagnostics", () => {
  it("catches a prop read once in a component body", async () => {
    function Frozen(props: { count: number }) {
      const count = props.count;
      return <p>{count}</p>;
    }
    const [count] = createSignal(1);
    render(() => <Frozen count={count()} />);
    expect(await screen.findByText("1")).toBeVisible();
    const found = takeDiagnostics();
    expect(found).toHaveLength(1);
    expect(found[0]).toMatch(/^\[STRICT_READ_UNTRACKED\][\s\S]*in <Frozen>/);
  });

  it("catches an async read outside a Loading boundary", async () => {
    function Answer() {
      const answer = createMemo(async () => 42);
      return <p>{answer()}</p>;
    }
    render(() => <Answer />);
    expect(await screen.findByText("42")).toBeVisible();
    expect(takeDiagnostics().join("\n")).toMatch(/^\[ASYNC_OUTSIDE_LOADING_BOUNDARY\]/);
  });
});
