import { memoryHistory } from "@solidjs/router";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@solidjs/testing-library";
import { QueryClient, QueryClientProvider } from "@tanstack/solid-query";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { Topology } from "../../api/gen/Topology";
import { createAppRouter } from "../../app/routes";
import { summary } from "../../test/fixtures";
import { openTestSocket, SignedInProviders, sendFleet } from "../../test/providers";
import { chain, house } from "../../test/topology";

let calls: string[] = [];
/** The history's reads fail while set. */
let historyDown = false;

function stubApi() {
  calls = [];
  historyDown = false;
  const fetch = vi.fn(async (url: string, init?: RequestInit) => {
    const key = `${init?.method ?? "GET"} ${url}`;
    calls.push(key);
    if (key === "GET /api/v1/topology/layout")
      return Response.json([{ vertex: "node:2", x: 5, y: 6 }]);
    if (key === "GET /api/v1/topology/timeline")
      return Response.json({ start: 500, changes: [800] });
    if (key.startsWith("GET /api/v1/topology/at/")) {
      if (historyDown) return Response.json({ message: "down" }, { status: 500 });
      const past: Topology = {
        ...house(),
        at: 700,
        nodes: house().nodes.slice(0, 3),
        edges: house().edges.slice(0, 2),
      };
      return Response.json(past);
    }
    if (init?.method === "PUT" || init?.method === "DELETE")
      return new Response(null, { status: 204 });
    return Response.json({ status: "ok", version: "1", commit: "x", built_at: "y" });
  });
  vi.stubGlobal("fetch", fetch);
}

/** Renders the page, and sends the topology once the page has subscribed to it. */
async function renderAt(
  path: string,
  topology: Topology = house(),
  nodes = [summary(1, "Gateway", { role: "gateway" }), summary(2, "Living room")],
  role?: "viewer",
) {
  const { socket, ws } = openTestSocket();
  const history = memoryHistory(path);
  const Router = createAppRouter(history);
  render(() => (
    <QueryClientProvider client={new QueryClient()}>
      <SignedInProviders socket={socket} role={role}>
        <Router />
      </SignedInProviders>
    </QueryClientProvider>
  ));
  sendFleet(ws, nodes);
  await waitFor(() =>
    expect(ws.sent).toContainEqual({ sub: expect.arrayContaining(["topology"]) }),
  );
  ws.receive({ type: "topology_snapshot", topic: "topology", topology });
  return { ws, history };
}

async function openList(user: ReturnType<typeof userEvent.setup>) {
  await user.click(screen.getByRole("button", { name: "Devices and clients on the map" }));
  return screen.getByRole("list", { name: "Devices and clients on the map" });
}

describe("the topology page", () => {
  beforeEach(stubApi);

  it("maps the network and details what is selected", async () => {
    const user = userEvent.setup();
    await renderAt("/topology");
    expect(
      await screen.findByRole("img", { name: "Network map: 2 devices and 3 clients" }),
    ).toBeInTheDocument();
    const list = await openList(user);
    await user.click(within(list).getByRole("button", { name: "Living room, Access point" }));
    const details = screen.getByRole("region", { name: "Details" });
    await waitFor(() =>
      expect(within(details).getByRole("heading", { name: "Living room" })).toHaveFocus(),
    );
    expect(within(details).getByText("Degraded")).toBeInTheDocument();
    expect(within(details).getByText("Gateway over Mesh 5 GHz")).toBeInTheDocument();
    expect(within(details).getByRole("link", { name: "Open device" })).toHaveAttribute(
      "href",
      "/devices/2",
    );

    // The tree groups the access point's two clients; picking one shows it.
    const again = await openList(user);
    await user.click(within(again).getByRole("button", { name: "2 clients, Client group" }));
    await user.click(
      within(screen.getByRole("region", { name: "Details" })).getByRole("button", {
        name: "phone",
      }),
    );
    const client = screen.getByRole("region", { name: "Details" });
    expect(within(client).getByRole("heading", { name: "phone" })).toBeInTheDocument();
    expect(within(client).getByText("Living room")).toBeInTheDocument();
    expect(within(client).getByText("-55 dBm")).toBeInTheDocument();

    await user.click(within(client).getByRole("button", { name: "Close details" }));
    expect(screen.queryByRole("region", { name: "Details" })).not.toBeInTheDocument();
    // Focus returns to the list button that opened the details.
    await waitFor(() =>
      expect(screen.getByRole("button", { name: "Devices and clients on the map" })).toHaveFocus(),
    );
  });

  it("tells each link's health, what a node depends on and what goes with it", async () => {
    const user = userEvent.setup();
    await renderAt("/topology", chain());
    const list = await openList(user);

    await user.click(within(list).getByRole("button", { name: "ap3, Access point" }));
    let details = screen.getByRole("region", { name: "Details" });
    expect(within(details).getByText("2 hops, 2 over the air")).toBeInTheDocument();
    expect(within(details).getByText("1 client lose the gateway")).toBeInTheDocument();
    // What it depends on is one click away.
    await user.click(within(details).getByRole("button", { name: "Living room" }));
    details = screen.getByRole("region", { name: "Details" });
    expect(within(details).getByRole("heading", { name: "Living room" })).toBeInTheDocument();
    expect(within(details).getByText("Single point of failure")).toBeInTheDocument();
    expect(within(details).getByText("1 hop, 1 over the air")).toBeInTheDocument();
    expect(
      within(details).getByText("1 device and 3 clients lose the gateway"),
    ).toBeInTheDocument();
    const show = within(details).getByRole("button", { name: "Show what goes down" });
    await user.click(show);
    expect(within(details).getByRole("button", { name: "Back to the map" })).toHaveAttribute(
      "aria-pressed",
      "true",
    );

    const again = await openList(user);
    await user.click(within(again).getByRole("button", { name: "Gateway, Gateway" }));
    expect(
      within(screen.getByRole("region", { name: "Details" })).queryByRole("button", {
        name: "Show what goes down",
      }),
    ).not.toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "Weak spots" }));
    expect(screen.getByText("1 single point of failure")).toBeInTheDocument();
  });

  it("details a link's score, drops and whether it is critical", async () => {
    const user = userEvent.setup();
    await renderAt("/topology", chain());
    const list = await openList(user);
    await user.click(
      within(list).getByRole("button", { name: "Gateway to Living room, Mesh link" }),
    );
    const details = screen.getByRole("region", { name: "Details" });
    expect(within(details).getByText("Critical link")).toBeInTheDocument();
    expect(within(details).getByText("55 / 100, limited by signal")).toHaveClass("text-warn-text");
    expect(within(details).getByText(/^2, last at /)).toBeInTheDocument();
    // Clients' links aren't listed: their client is.
    expect(within(list).queryByRole("button", { name: /phone to|to phone/ })).toBeNull();
  });

  it("switches views in the URL and unpins a pinned device", async () => {
    const user = userEvent.setup();
    const { history } = await renderAt("/topology");
    await user.click(await screen.findByRole("radio", { name: "RF / mesh" }));
    await waitFor(() => expect(history.get()).toBe("/topology?view=rf"));
    await waitFor(() => expect(screen.getByRole("radio", { name: "RF / mesh" })).toBeChecked());
    const list = await openList(user);
    expect(within(list).queryByRole("button", { name: /phone/ })).not.toBeInTheDocument();
    await user.click(within(list).getByRole("button", { name: "Living room, Access point" }));
    const details = screen.getByRole("region", { name: "Details" });
    await waitFor(() => expect(within(details).getByText("Pinned")).toBeInTheDocument());
    await user.click(within(details).getByRole("button", { name: "Unpin" }));
    expect(calls).toContain("DELETE /api/v1/topology/layout/node%3A2");
    expect(within(details).queryByText("Pinned")).not.toBeInTheDocument();
  });

  it("shows a toast and restores only the failed unpin or unpin-all", async () => {
    const deletes: string[] = [];
    const base = globalThis.fetch;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: string, init?: RequestInit) => {
        if (init?.method === "DELETE" && url.startsWith("/api/v1/topology/layout")) {
          deletes.push(`${init.method} ${url}`);
          return Response.json(
            { title: "Error", detail: "cannot unpin" },
            { status: 500, headers: { "content-type": "application/problem+json" } },
          );
        }
        return base(url, init);
      }),
    );
    const user = userEvent.setup();
    await renderAt("/topology?view=rf");
    const list = await openList(user);
    await user.click(within(list).getByRole("button", { name: "Living room, Access point" }));
    const details = screen.getByRole("region", { name: "Details" });
    await waitFor(() => expect(within(details).getByText("Pinned")).toBeInTheDocument());
    await user.click(within(details).getByRole("button", { name: "Unpin" }));
    expect(await screen.findByText("Cannot remove the pin")).toBeVisible();
    expect(within(details).getByText("Pinned")).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "Unpin all" }));
    expect(await screen.findByText("Cannot remove the pins")).toBeVisible();
    expect(within(details).getByText("Pinned")).toBeInTheDocument();
    expect(deletes).toContain("DELETE /api/v1/topology/layout/node%3A2");
    expect(deletes).toContain("DELETE /api/v1/topology/layout");
  });

  it("replays the topology at a time, then goes live again", async () => {
    const user = userEvent.setup();
    await renderAt("/topology");
    const slider = await screen.findByRole("slider", { name: "Replay the last 24 hours" });
    // Before the history's start (500), the start is asked for.
    fireEvent.input(slider, { target: { value: "400" } });
    await waitFor(() => expect(calls).toContain("GET /api/v1/topology/at/500"));
    fireEvent.input(slider, { target: { value: "700" } });
    await waitFor(() => expect(calls).toContain("GET /api/v1/topology/at/700"));
    expect(await screen.findByText("Replaying")).toBeInTheDocument();
    await waitFor(() =>
      expect(
        screen.getByRole("img", { name: "Network map: 2 devices and 0 clients" }),
      ).toBeInTheDocument(),
    );
    await user.click(screen.getByRole("button", { name: "Back to live" }));
    expect(screen.queryByText("Replaying")).not.toBeInTheDocument();
    expect(
      screen.getByRole("img", { name: "Network map: 2 devices and 3 clients" }),
    ).toBeInTheDocument();
  });

  it("says when a time can't be replayed, shows the live map, and tries again", async () => {
    const user = userEvent.setup();
    await renderAt("/topology");
    const slider = await screen.findByRole("slider", { name: "Replay the last 24 hours" });
    historyDown = true;
    fireEvent.input(slider, { target: { value: "700" } });
    expect(await screen.findByRole("alert")).toHaveTextContent(
      "Cannot load the topology at that time",
    );
    expect(screen.queryByText("Replaying")).not.toBeInTheDocument();
    expect(
      screen.getByRole("img", { name: "Network map: 2 devices and 3 clients" }),
    ).toBeInTheDocument();
    historyDown = false;
    await user.click(screen.getByRole("button", { name: "Try again" }));
    expect(await screen.findByText("Replaying")).toBeInTheDocument();
    await waitFor(() =>
      expect(screen.queryByText("Cannot load the topology at that time")).not.toBeInTheDocument(),
    );
    expect(
      screen.getByRole("img", { name: "Network map: 2 devices and 0 clients" }),
    ).toBeInTheDocument();
  });

  it("guides to adoption while there is nothing to map", async () => {
    await renderAt("/topology", { at: 1, nodes: house().nodes.slice(0, 1), edges: [] });
    expect(await screen.findByText("Nothing to map yet")).toBeInTheDocument();
    // Devices are adopted: the map is waiting for them, there is nothing to do.
    expect(screen.queryByRole("link", { name: "Adopt a device" })).not.toBeInTheDocument();
  });

  it("links an admin to adoption while no device is adopted, and a viewer nowhere", async () => {
    const empty = { at: 1, nodes: [], edges: [] };
    await renderAt("/topology", empty, []);
    expect(await screen.findByRole("link", { name: "Adopt a device" })).toHaveAttribute(
      "href",
      "/devices?adopt=1",
    );
    cleanup();
    await renderAt("/topology", empty, [], "viewer");
    await screen.findByText("Nothing to map yet");
    expect(screen.queryByRole("link", { name: "Adopt a device" })).not.toBeInTheDocument();
  });
});
