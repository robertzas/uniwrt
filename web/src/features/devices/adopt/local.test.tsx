import { memoryHistory } from "@solidjs/router";
import { render, screen, waitFor } from "@solidjs/testing-library";
import { QueryClient, QueryClientProvider } from "@tanstack/solid-query";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { LocalGatewayView } from "../../../api/gen/LocalGatewayView";
import { createAppRouter } from "../../../app/routes";
import { Shell } from "../../../app/Shell";
import { adoptJob, summary } from "../../../test/fixtures";
import { openTestSocket, SignedInProviders, sendFleet } from "../../../test/providers";

const LOCAL: LocalGatewayView = {
  host: "127.0.0.1",
  port: 22,
  blank: false,
  model: "Linksys E8450",
  hostname: "gateway",
  release: "OpenWrt 24.10.8",
  unsupported: null,
  unreachable: null,
  adopted: null,
};

let local: LocalGatewayView | null = LOCAL;
let posted: unknown;

beforeEach(() => {
  local = LOCAL;
  posted = undefined;
  vi.stubGlobal(
    "fetch",
    vi.fn(async (url: string, init?: RequestInit) => {
      if (url === "/api/v1/adopt/local" && init?.method === "POST") {
        posted = JSON.parse(String(init.body));
        return Response.json(adoptJob(7, "127.0.0.1", 0), { status: 202 });
      }
      if (url === "/api/v1/adopt/local") return Response.json(local);
      if (url === "/api/v1/discovered") return Response.json({ scanning: false, nodes: [] });
      return Response.json({ status: "ok", version: "1", commit: "x", built_at: "y" });
    }),
  );
});

function renderDevices(role: "admin" | "viewer" = "admin") {
  const { socket, ws } = openTestSocket();
  const Router = createAppRouter(memoryHistory("/devices"));
  render(() => (
    <QueryClientProvider client={new QueryClient()}>
      <SignedInProviders socket={socket} role={role}>
        <Router>{(props) => <Shell>{props.children}</Shell>}</Router>
      </SignedInProviders>
    </QueryClientProvider>
  ));
  sendFleet(ws, [summary(2, "ap-1", { role: "ap" })]);
  return ws;
}

describe("the router this controller runs on (D-166)", () => {
  it("is adopted over loopback in one click", async () => {
    const user = userEvent.setup();
    renderDevices();
    expect(await screen.findByText("This router runs the controller")).toBeInTheDocument();
    expect(screen.getByText("Linksys E8450 · OpenWrt 24.10.8")).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Adopt this router" }));
    await waitFor(() => expect(posted).toEqual({}));
  });

  it("refreshes after the job ends: adopted goes away and a failed job offers a retry", async () => {
    const user = userEvent.setup();
    const ws = renderDevices();
    await screen.findByText("This router runs the controller");
    await user.click(screen.getByRole("button", { name: "Adopt this router" }));
    await waitFor(() => expect(posted).toEqual({}));
    const failed = adoptJob(7, "127.0.0.1", 0, "failed", {
      state: "failed",
      error: { code: "unreachable", message: "loopback failed" },
    });
    ws.receive({ type: "jobs_delta", topic: "jobs", jobs: [failed] });
    await user.click(await screen.findByRole("button", { name: "Try again" }));
    expect(await screen.findByRole("button", { name: "Adopt this router" })).toBeVisible();
    await user.click(screen.getByRole("button", { name: "Adopt this router" }));
    local = { ...LOCAL, adopted: 1 };
    ws.receive({
      type: "jobs_delta",
      topic: "jobs",
      jobs: [adoptJob(7, "127.0.0.1", 9, "done", { state: "succeeded", node: 1 })],
    });
    await waitFor(() =>
      expect(screen.queryByText("This router runs the controller")).not.toBeInTheDocument(),
    );
  });

  it("says why it can't be adopted", async () => {
    local = { ...LOCAL, unreachable: "Dropbear answers only on the lan network" };
    renderDevices();
    expect(await screen.findByText(/Dropbear answers only on the lan network/)).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Adopt this router" })).toBeNull();
  });

  it("asks before adopting a release adoption refuses", async () => {
    const user = userEvent.setup();
    local = { ...LOCAL, unsupported: "OpenWrt 22.03 is too old" };
    renderDevices();
    const adopt = await screen.findByRole("button", { name: "Adopt this router" });
    expect(adopt).toBeDisabled();
    await user.click(screen.getByRole("checkbox", { name: "Adopt it anyway" }));
    await user.click(adopt);
    await waitFor(() => expect(posted).toEqual({ allow_unsupported_release: true }));
  });

  it("is offered to admins only", async () => {
    renderDevices("viewer");
    await screen.findByText("ap-1");
    expect(screen.queryByText("This router runs the controller")).toBeNull();
  });

  it("is not offered once adopted", async () => {
    local = { ...LOCAL, adopted: 1 };
    renderDevices();
    await screen.findByText("ap-1");
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(screen.queryByText("This router runs the controller")).toBeNull();
  });
});
