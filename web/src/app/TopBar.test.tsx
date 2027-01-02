import { memoryHistory } from "@solidjs/router";
import { render, screen } from "@solidjs/testing-library";
import { QueryClient, QueryClientProvider } from "@tanstack/solid-query";
import { describe, expect, it, vi } from "vitest";
import { controllerUpdate } from "../test/controller";
import { summary } from "../test/fixtures";
import { openTestSocket, SignedInProviders, sendFleet } from "../test/providers";
import { createAppRouter } from "./routes";
import { Shell } from "./Shell";

describe("TopBar", () => {
  it("keeps the title shrinkable and the actions compact on phones", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: string) =>
        url === "/api/v1/firmware"
          ? Response.json({ nodes: [], error: null })
          : url === "/api/v1/controller/update"
            ? Response.json(controllerUpdate())
            : Response.json({
                status: "ok",
                version: "1.2.3",
                commit: "abc1234",
                built_at: "2026-10-22",
                ready: true,
                degraded: false,
                checks: [],
                storage: null,
              }),
      ),
    );
    const { socket, ws } = openTestSocket();
    const Router = createAppRouter(memoryHistory("/updates"));
    render(() => (
      <QueryClientProvider client={new QueryClient()}>
        <SignedInProviders socket={socket}>
          <Router>{(props) => <Shell>{props.children}</Shell>}</Router>
        </SignedInProviders>
      </QueryClientProvider>
    ));
    sendFleet(ws, [summary(1, "Gateway", { role: "gateway" })]);

    const header = await screen.findByRole("banner", {}, { timeout: 10_000 });
    expect(header).toHaveClass("min-w-0");
    expect(header.className).toContain("gap-2");
    const title = header.querySelector("span.truncate");
    expect(title).toHaveClass("min-w-0");
    expect(title).toHaveClass("flex-1");
    const actions = title?.nextElementSibling;
    expect(actions).toHaveClass("shrink-0");
    expect(actions).toHaveClass("gap-1");

    const health = await screen.findByRole("button", {
      name: "Controller status: Online, v1.2.3",
    });
    expect(health.className).toContain("max-sm:w-8");
    expect(health).toHaveTextContent("Online");
    expect(health.querySelector(".max-sm\\:sr-only")).toBeTruthy();
  });
});
