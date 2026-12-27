import { render, screen } from "@solidjs/testing-library";
import { QueryClient, QueryClientProvider } from "@tanstack/solid-query";
import { describe, expect, it, vi } from "vitest";
import { HealthBadge } from "./HealthBadge";

function renderBadge(socket?: "connecting" | "open" | "reconnecting") {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  render(() => (
    <QueryClientProvider client={client}>
      <HealthBadge socket={socket} />
    </QueryClientProvider>
  ));
  return client;
}

describe("HealthBadge", () => {
  it("shows the version when the controller answers", async () => {
    const health = { status: "ok", version: "1.2.3", commit: "abc1234", built_at: "2026-10-22" };
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => Response.json(health)),
    );
    renderBadge();

    expect(await screen.findByText("Online")).toBeInTheDocument();
    expect(screen.getByText("v1.2.3")).toBeInTheDocument();
    expect(screen.getByRole("status")).toHaveAttribute("title", "Commit abc1234, built 2026-10-22");
  });

  it("reports an unreachable controller", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => {
        throw new TypeError("Failed to fetch");
      }),
    );
    renderBadge();

    expect(await screen.findByText("Unreachable")).toBeInTheDocument();
    expect(screen.queryByText(/^v\d/)).not.toBeInTheDocument();
  });

  it("recovers when the controller answers again", async () => {
    const health = { status: "ok", version: "1.2.3", commit: "abc1234", built_at: "2026-10-22" };
    const fetch = vi.fn(async (): Promise<Response> => {
      throw new TypeError("Failed to fetch");
    });
    vi.stubGlobal("fetch", fetch);
    const client = renderBadge();
    expect(await screen.findByText("Unreachable")).toBeInTheDocument();

    fetch.mockImplementation(async () => Response.json(health));
    await client.refetchQueries({ queryKey: ["health"] });
    expect(await screen.findByText("Online")).toBeInTheDocument();
    expect(screen.getByText("v1.2.3")).toBeInTheDocument();
  });

  it("shows a degraded controller with its failing check names", async () => {
    const health = {
      status: "degraded",
      version: "1.2.3",
      commit: "abc1234",
      built_at: "2026-10-22",
      ready: false,
      degraded: true,
      checks: [
        { name: "storage", ok: false },
        { name: "store", ok: true },
      ],
      storage: { available_bytes: 1, total_bytes: 1024, db_bytes: 1, low: true },
    };
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => Response.json(health)),
    );
    renderBadge();

    expect(await screen.findByText("Degraded")).toBeInTheDocument();
    expect(screen.getByText("v1.2.3")).toBeInTheDocument();
    expect(screen.getByRole("status")).toHaveAttribute(
      "title",
      "Controller checks failing: storage. See the event log or Settings → Support.",
    );
  });

  it("distinguishes a reconnecting live socket from an unreachable controller", async () => {
    const health = { status: "ok", version: "1.2.3", commit: "abc1234", built_at: "2026-10-22" };
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => Response.json(health)),
    );
    renderBadge("reconnecting");
    expect(await screen.findByText("Reconnecting")).toBeInTheDocument();
    expect(screen.queryByText("Online")).not.toBeInTheDocument();
    expect(screen.getByRole("status")).toHaveAttribute(
      "title",
      "Live updates paused. Reconnecting…",
    );
  });
});
