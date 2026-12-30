import { render, screen, waitFor, within } from "@solidjs/testing-library";
import { QueryClient, QueryClientProvider } from "@tanstack/solid-query";
import userEvent from "@testing-library/user-event";
import { createSignal } from "solid-js";
import { describe, expect, it, vi } from "vitest";
import { HealthBadge } from "./HealthBadge";

function health(extra: Record<string, unknown> = {}) {
  return {
    status: "ok",
    version: "1.2.3",
    commit: "abc1234",
    built_at: "2026-10-22",
    ready: true,
    degraded: false,
    checks: [{ name: "store", ok: true }],
    storage: { low: false, cleanup_pending: false },
    ...extra,
  };
}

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
  it("shows the version, and opens a popover with build, storage and checks", async () => {
    const user = userEvent.setup();
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => Response.json(health())),
    );
    renderBadge();

    const trigger = await screen.findByRole("button", {
      name: "Controller status: Online, v1.2.3",
    });
    expect(trigger).toHaveTextContent("Online");
    expect(trigger).toHaveTextContent("v1.2.3");
    await user.click(trigger);
    const popover = await screen.findByRole("dialog");
    expect(within(popover).getByText("Controller status")).toBeVisible();
    expect(within(popover).getByText("abc1234")).toBeVisible();
    expect(within(popover).getByText("2026-10-22")).toBeVisible();
    expect(within(popover).getByText("Space is available.")).toBeVisible();
    expect(
      within(popover).getByText("Exact volume and database sizes are in the support bundle."),
    ).toBeVisible();
    expect(within(popover).getByText("All readiness checks pass.")).toBeVisible();
  });

  it("reports an unreachable controller and why in its popover", async () => {
    const user = userEvent.setup();
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => {
        throw new TypeError("Failed to fetch");
      }),
    );
    renderBadge();

    const trigger = await screen.findByRole("button", {
      name: "Controller status: Unreachable",
    });
    expect(trigger).toHaveTextContent("Unreachable");
    expect(trigger).not.toHaveTextContent(/^v\d/);
    await user.click(trigger);
    const popover = await screen.findByRole("dialog");
    expect(within(popover).getByText(/The controller is not answering/)).toBeVisible();
  });

  it("recovers when the controller answers again", async () => {
    const fetch = vi.fn(async (): Promise<Response> => {
      throw new TypeError("Failed to fetch");
    });
    vi.stubGlobal("fetch", fetch);
    const client = renderBadge();
    expect(
      await screen.findByRole("button", { name: "Controller status: Unreachable" }),
    ).toBeInTheDocument();

    fetch.mockImplementation(async () => Response.json(health()));
    await client.refetchQueries({ queryKey: ["health"] });
    expect(
      await screen.findByRole("button", { name: "Controller status: Online, v1.2.3" }),
    ).toBeInTheDocument();
    expect(screen.getByText("v1.2.3")).toBeInTheDocument();
  });

  it("shows a degraded controller with its failing checks listed", async () => {
    const user = userEvent.setup();
    vi.stubGlobal(
      "fetch",
      vi.fn(async () =>
        Response.json(
          health({
            status: "degraded",
            ready: false,
            degraded: true,
            checks: [
              { name: "storage", ok: false },
              { name: "store", ok: true },
            ],
            storage: { low: true, cleanup_pending: false },
          }),
        ),
      ),
    );
    renderBadge();

    const trigger = await screen.findByRole("button", {
      name: "Controller status: Degraded, v1.2.3",
    });
    expect(trigger).toHaveTextContent("Degraded");
    await user.click(trigger);
    const popover = await screen.findByRole("dialog");
    const failed = within(popover).getByRole("list", { name: "Failed checks" });
    expect(within(failed).getByRole("listitem")).toHaveTextContent("storage");
    expect(within(popover).queryByText("store")).toBeNull();
    expect(within(popover).getByText("Low on space.")).toBeVisible();
  });

  it("announces state transitions in a visually hidden live region", async () => {
    const fetch = vi.fn(async (): Promise<Response> => {
      throw new TypeError("Failed to fetch");
    });
    vi.stubGlobal("fetch", fetch);
    const client = renderBadge();
    const status = await screen.findByRole("status");
    expect(status).toHaveClass("sr-only");
    expect(status).toHaveAttribute("aria-live", "polite");
    await waitFor(() => expect(status).toHaveTextContent("Unreachable"));

    fetch.mockImplementation(async () =>
      Response.json(health({ status: "degraded", ready: false })),
    );
    await client.refetchQueries({ queryKey: ["health"] });
    await waitFor(() => expect(status).toHaveTextContent("Degraded"));

    fetch.mockImplementation(async () => Response.json(health()));
    await client.refetchQueries({ queryKey: ["health"] });
    await waitFor(() => expect(status).toHaveTextContent("Online"));
  });

  it("distinguishes a reconnecting live socket from an unreachable controller", async () => {
    const user = userEvent.setup();
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => Response.json(health())),
    );
    renderBadge("reconnecting");
    const trigger = await screen.findByRole("button", {
      name: "Controller status: Reconnecting, v1.2.3",
    });
    expect(trigger).toHaveTextContent("Reconnecting");
    expect(trigger).not.toHaveTextContent("Online");
    await user.click(trigger);
    const popover = await screen.findByRole("dialog");
    expect(within(popover).getByText("Live updates paused. Reconnecting…")).toBeVisible();
  });

  it("keeps polling health while the socket is open, slower when healthy and faster otherwise", async () => {
    vi.useFakeTimers();
    try {
      const fetch = vi.fn(async () => Response.json(health()));
      vi.stubGlobal("fetch", fetch);
      const [socket, setSocket] = createSignal<"connecting" | "open" | "reconnecting">("open");
      const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
      render(() => (
        <QueryClientProvider client={client}>
          <HealthBadge socket={socket()} />
        </QueryClientProvider>
      ));
      await vi.advanceTimersByTimeAsync(0);
      expect(fetch).toHaveBeenCalledTimes(1);
      expect(
        screen.getByRole("button", { name: "Controller status: Online, v1.2.3" }),
      ).toBeInTheDocument();

      // Open + healthy still polls, every 60 s, so later readiness/storage changes show.
      await vi.advanceTimersByTimeAsync(60_000);
      expect(fetch).toHaveBeenCalledTimes(2);

      // A later degradation is picked up even though the socket stayed open.
      fetch.mockImplementation(async () =>
        Response.json(health({ status: "degraded", ready: false, degraded: true })),
      );
      await vi.advanceTimersByTimeAsync(60_000);
      expect(fetch).toHaveBeenCalledTimes(3);
      await vi.waitFor(() =>
        expect(
          screen.getByRole("button", { name: "Controller status: Degraded, v1.2.3" }),
        ).toBeInTheDocument(),
      );

      // Degraded health keeps the faster cadence with the socket open.
      await vi.advanceTimersByTimeAsync(15_000);
      expect(fetch).toHaveBeenCalledTimes(4);

      // Recovering returns to the slower healthy cadence.
      fetch.mockImplementation(async () => Response.json(health()));
      await vi.advanceTimersByTimeAsync(15_000);
      expect(fetch).toHaveBeenCalledTimes(5);
      await vi.advanceTimersByTimeAsync(59_000);
      expect(fetch).toHaveBeenCalledTimes(5);
      await vi.advanceTimersByTimeAsync(1_000);
      expect(fetch).toHaveBeenCalledTimes(6);

      // An unknown socket state polls faster again, and leaving open reads at once.
      setSocket("reconnecting");
      await vi.advanceTimersByTimeAsync(0);
      expect(fetch).toHaveBeenCalledTimes(7);
      await vi.advanceTimersByTimeAsync(15_000);
      expect(fetch).toHaveBeenCalledTimes(8);
      setSocket("connecting");
      await vi.advanceTimersByTimeAsync(0);
      expect(fetch).toHaveBeenCalledTimes(9);
    } finally {
      vi.useRealTimers();
    }
  });
});
