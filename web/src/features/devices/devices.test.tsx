import { memoryHistory } from "@solidjs/router";
import { render, screen, waitFor, within } from "@solidjs/testing-library";
import { QueryClient, QueryClientProvider } from "@tanstack/solid-query";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { NodeFacts } from "../../api/gen/NodeFacts";
import { createAppRouter } from "../../app/routes";
import { Shell } from "../../app/Shell";
import { steered } from "../../test/clients";
import { detail, facts, summary } from "../../test/fixtures";
import { metricsAnswer } from "../../test/metrics";
import { openTestSocket, SignedInProviders, sendFleet } from "../../test/providers";
import { revisionMeta } from "../../test/site";

function renderAt(path: string, role: "admin" | "viewer" = "admin") {
  const { socket, ws } = openTestSocket();
  const history = memoryHistory(path);
  const Router = createAppRouter(history);
  render(() => (
    <QueryClientProvider client={new QueryClient()}>
      <SignedInProviders socket={socket} role={role}>
        <Router>{(props) => <Shell>{props.children}</Shell>}</Router>
      </SignedInProviders>
    </QueryClientProvider>
  ));
  return { ws, history };
}

/** A gateway with one 5 GHz radio, a client named by its lease, and a mesh peer. */
function wirelessFacts(): NodeFacts {
  const f = facts(12);
  f.radios = [
    {
      name: "radio1",
      phy: "phy1",
      path: null,
      band: "5g",
      up: true,
      disabled: false,
      // Moved by a channel switch; the nightly window restarts it (D-116).
      restart_pending: true,
      channel: 36,
      frequency_mhz: 5180,
      center_frequency_mhz: 5210,
      width: 80,
      standard: "he",
      tx_power_dbm: 23,
      noise_dbm: -92,
      channel_busy_percent: 18,
      country: "US",
      ifaces: [
        {
          name: "phy1-ap0",
          section: "default_radio1",
          mode: "ap",
          ssid: "Home",
          mesh_id: null,
          bssid: "02:00:00:00:01:01",
          encryption: "sae-mixed",
          networks: ["lan"],
          up: true,
        },
      ],
    },
  ];
  const station = {
    iface: "phy1-ap0",
    signal_dbm: -58,
    connected_s: 3720,
    inactive_ms: 10,
    rx_rate: null,
    tx_rate: null,
    rx_bytes: 1_000_000,
    tx_bytes: 4_000_000,
    rx_packets: 1,
    tx_packets: 1,
    tx_retries: null,
    tx_failed: null,
    expected_throughput_kbps: null,
    rx_airtime_us: null,
    tx_airtime_us: null,
    peer_link: null,
    authorized: true,
    standard: null,
    capabilities: [],
  };
  f.stations = [
    { ...station, mac: "aa:00:00:00:00:01" },
    { ...station, mac: "02:00:00:00:00:02", peer_link: "established" },
  ];
  f.leases = [
    {
      ip: "192.168.1.50",
      mac: "aa:00:00:00:00:01",
      hostname: "laptop",
      client_id: null,
      device: "br-lan",
      expires_in_s: 3600,
    },
  ];
  return f;
}

describe("Devices", () => {
  beforeEach(() => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () =>
        Response.json({ status: "ok", version: "1.0.0", commit: "x", built_at: "y" }),
      ),
    );
  });

  it("lists the fleet live, gateway first, and opens a device", async () => {
    const user = userEvent.setup();
    const { ws, history } = renderAt("/devices");
    expect(await screen.findByText("Loading devices…")).toBeInTheDocument();

    sendFleet(ws, [
      summary(2, "attic", { cpu_percent: 7 }),
      summary(1, "gateway", { role: "gateway" }),
    ]);
    const table = await screen.findByRole("table", { name: "Devices" });
    const rows = () => within(table).getAllByRole("row").slice(1);
    expect(rows().map((row) => row.querySelector("td")?.textContent)).toEqual([
      "gatewayGateway",
      "atticAccess point",
    ]);
    expect(rows()[1]).toHaveTextContent("7 %");

    ws.receive({
      type: "fleet_delta",
      topic: "fleet",
      nodes: [
        summary(2, "attic", {
          cpu_percent: 9,
          status: { state: "offline", since: 1, reasons: [{ kind: "no_agent" }] },
        }),
      ],
      removed: [],
    });
    await waitFor(() => expect(rows()[1]).toHaveTextContent("9 %"));
    expect(rows()[1]).toHaveTextContent("Offline");

    await user.click(within(table).getByText("attic"));
    await waitFor(() => expect(history.get()).toBe("/devices/2"));
  });

  it("offers the import while the site is still the defaults", async () => {
    const user = userEvent.setup();
    const { ws, history } = renderAt("/devices");
    sendFleet(ws, [summary(1, "gateway", { role: "gateway" })]);
    await screen.findByRole("table", { name: "Devices" });
    expect(screen.queryByRole("note", { name: "The site is still the defaults" })).toBeNull();
    const config = (head: number) =>
      ws.receive({ type: "config", topic: "config", head: revisionMeta(head), applied: [] });
    config(2);
    await screen.findByRole("table", { name: "Devices" });
    expect(screen.queryByRole("note", { name: "The site is still the defaults" })).toBeNull();
    config(1);
    const banner = await screen.findByRole("note", { name: "The site is still the defaults" });
    await user.click(within(banner).getByRole("button", { name: "Import from the devices" }));
    await waitFor(() => expect(history.get()).toBe("/settings/import"));
  });

  it("shows an empty fleet", async () => {
    const { ws } = renderAt("/devices");
    sendFleet(ws, []);
    await screen.findByRole("heading", { name: "No devices yet" });
    expect(screen.getByRole("button", { name: "Adopt device" })).toBeTruthy();
  });

  it("offers adoption to admins only (D-146)", async () => {
    const { ws } = renderAt("/devices?adopt=1", "viewer");
    sendFleet(ws, [summary(1, "gateway", { role: "gateway" })]);
    await screen.findByText("gateway");
    expect(screen.queryByRole("button", { name: "Adopt device" })).toBeNull();
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("shows a device's stats, radios and clients, and follows its deltas", async () => {
    const { ws } = renderAt("/devices/1");
    await waitFor(() =>
      expect(ws.sent.at(-1)).toEqual({ sub: ["fleet", "alerts", "config", "jobs", "node:1"] }),
    );

    ws.receive({ type: "node_snapshot", topic: "node:1", node: detail(wirelessFacts()) });
    await screen.findByRole("heading", { name: "gw" });
    expect(document.title).toBe("gw · uniwrt");
    expect(screen.getByTitle(/^Read-only/)).toHaveTextContent("Observe");
    expect(screen.queryByText("Unsupported")).toBeNull();
    expect(screen.getByText("5 GHz")).toBeInTheDocument();
    expect(screen.getByText("Channel 36 · 80 MHz · Wi-Fi 6")).toBeInTheDocument();
    expect(screen.getByText("Restarts tonight")).toBeInTheDocument();
    expect(screen.getByText("Home")).toBeInTheDocument();
    expect(screen.getByText("1 mesh peer")).toBeInTheDocument();

    const clients = screen.getByRole("table", { name: "Wi-Fi clients" });
    const [client] = within(clients).getAllByRole("row").slice(1);
    expect(client).toHaveTextContent("laptop");
    expect(within(client as HTMLElement).getByTitle("aa:00:00:00:00:01")).toHaveTextContent(
      "laptop",
    );
    expect(client).toHaveTextContent("192.168.1.50");
    expect(client).toHaveTextContent("Home · 5 GHz");
    expect(client).toHaveTextContent("-58 dBm");
    expect(client).toHaveTextContent("1h 2m");
    expect(client).toHaveTextContent("5 MB");

    ws.receive({
      type: "node_delta",
      topic: "node:1",
      status: {
        state: "degraded",
        since: 2,
        reasons: [{ kind: "collect_failed", set: "stations", error: "timeout" }],
      },
      events: [],
      roams: [],
      removed: false,
    });
    expect(await screen.findByText("Collecting stations failed: timeout")).toBeInTheDocument();
    expect(screen.getByText("Degraded")).toBeInTheDocument();
  });

  it("marks a release adoption doesn't support, as one adopted anyway runs", async () => {
    const { ws } = renderAt("/devices/1");
    await waitFor(() =>
      expect(ws.sent.at(-1)).toEqual({ sub: ["fleet", "alerts", "config", "jobs", "node:1"] }),
    );
    const old = wirelessFacts();
    old.board.release = { ...old.board.release, version: "23.05.5" };
    ws.receive({ type: "node_snapshot", topic: "node:1", node: detail(old) });
    await screen.findByRole("heading", { name: "gw" });
    expect(screen.getByTitle("OpenWrt 23.05.5")).toBeInTheDocument();
    expect(screen.getByText("Unsupported").closest("[title]")).toHaveAttribute(
      "title",
      expect.stringContaining("24.10 or later"),
    );
  });

  it("leads an admin from a gateway no apply has reached to the setup wizard", async () => {
    const { ws } = renderAt("/devices/1");
    await waitFor(() =>
      expect(ws.sent.at(-1)).toEqual({ sub: ["fleet", "alerts", "config", "jobs", "node:1"] }),
    );
    const gateway = detail(wirelessFacts());
    gateway.node = { ...gateway.node, role: "gateway" };
    sendFleet(ws, [summary(1, "gw", { role: "gateway" })]);
    ws.receive({ type: "node_snapshot", topic: "node:1", node: gateway });
    ws.receive({
      type: "config",
      topic: "config",
      head: null,
      applied: [],
      drift: { drifts: [], muted: [] },
    } as never);
    expect(await screen.findByText("Your gateway isn't set up yet")).toBeInTheDocument();
    expect(screen.getByRole("link", { name: "Set up the gateway" })).toHaveAttribute(
      "href",
      "/setup",
    );
  });

  it("says when a device does not exist", async () => {
    const { ws } = renderAt("/devices/9");
    const subscribed = () =>
      waitFor(() => {
        const sent = ws.sent.at(-1) as { sub?: string[] } | undefined;
        expect(new Set(sent?.sub)).toEqual(
          new Set(["fleet", "alerts", "config", "jobs", "node:9"]),
        );
      });
    await subscribed();
    ws.receive({ type: "error", topic: "node:9", message: "no node 9" });
    // Not found unless a decommission or forget removed it, which the jobs tell (their view
    // subscribes once the node is missing: snapshot until it has heard).
    await waitFor(() => {
      ws.receive({ type: "jobs_snapshot", topic: "jobs", jobs: [] });
      expect(screen.getByRole("heading", { name: "Device not found" })).toBeInTheDocument();
    });
  });

  it("names an access point's clients from the gateway's leases", async () => {
    const gateway = detail(wirelessFacts());
    const fetch = vi.fn(async (url: string) => {
      if (url === "/api/v1/nodes/1/facts?sets=leases")
        return Response.json({ collected_at: 1, leases: gateway.facts?.leases ?? [] });
      if (url.startsWith("/api/v1/events?"))
        return Response.json({
          events: [
            steered(
              Date.now() - 60_000,
              { action: "signal_kick", signal_dbm: -84, min_signal_dbm: -80, to: null },
              { client: "aa:00:00:00:00:01" },
            ),
          ],
          next: null,
        });
      return Response.json({ status: "ok", version: "1", commit: "x", built_at: "y" });
    });
    vi.stubGlobal("fetch", fetch);
    const { ws } = renderAt("/devices/2");
    sendFleet(ws, [summary(1, "gw", { role: "gateway" }), summary(2, "attic")]);
    const ap = detail({ ...wirelessFacts(), leases: [] });
    ap.node = { ...ap.node, id: 2, name: "attic", role: "ap" };
    ws.receive({ type: "node_snapshot", topic: "node:2", node: ap });

    const clients = await screen.findByRole("table", { name: "Wi-Fi clients" });
    await waitFor(() => expect(clients).toHaveTextContent("laptop"));
    expect(fetch).toHaveBeenCalledWith("/api/v1/nodes/1/facts?sets=leases", expect.anything());
    expect(fetch).not.toHaveBeenCalledWith("/api/v1/nodes/1", expect.anything());
    // What it steered, its clients named by the leases too.
    const steering = await screen.findByRole("region", { name: "Steering" });
    expect(steering).toHaveTextContent("1 disconnected");
    expect(
      within(steering).getByRole("link", { name: "attic disconnected laptop (weak signal)" }),
    ).toHaveAttribute("href", "/clients/aa%3A00%3A00%3A00%3A00%3A01");
    expect(fetch).toHaveBeenCalledWith(
      expect.stringMatching(/^\/api\/v1\/events\?kinds=client_steered&nodes=2&from=\d+&limit=200$/),
      expect.anything(),
    );
    // The gateway's topic stays unsubscribed: its focus is not held.
    expect(ws.sent.at(-1)).toEqual({ sub: ["fleet", "alerts", "config", "jobs", "node:2"] });
  });

  it("charts the device's history: one interface at a time, its radios by band", async () => {
    const user = userEvent.setup();
    const calls: string[] = [];
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: string) => {
        calls.push(url);
        if (url === "/api/v1/metrics/series?under=node%3A1")
          return Response.json([
            { entity: "node:1", metrics: ["cpu", "memory", "load"] },
            { entity: "node:1/dev:eth0", metrics: ["rx_bps", "tx_bps"] },
            { entity: "node:1/dev:br-lan", metrics: ["rx_bps", "tx_bps"] },
            { entity: "node:1/radio:radio1", metrics: ["busy", "noise", "stations"] },
          ]);
        if (url.startsWith("/api/v1/metrics?")) return Response.json(metricsAnswer(url));
        return Response.json({ status: "ok", version: "1", commit: "x", built_at: "y" });
      }),
    );
    const { ws } = renderAt("/devices/1");
    sendFleet(ws, [summary(1, "gw", { role: "gateway" })]);
    await waitFor(() =>
      expect(ws.sent.at(-1)).toEqual({ sub: ["fleet", "alerts", "config", "jobs", "node:1"] }),
    );
    ws.receive({ type: "node_snapshot", topic: "node:1", node: detail(wirelessFacts()) });

    expect(await screen.findByRole("heading", { name: "Performance" })).toBeVisible();
    expect(await screen.findByRole("img", { name: "CPU and memory" })).toBeVisible();
    expect(screen.getByRole("img", { name: "Load" })).toBeVisible();
    expect(screen.queryByRole("img", { name: "Temperature" })).toBeNull();
    expect(screen.getByRole("img", { name: "Channel utilization" })).toBeVisible();
    expect(screen.getAllByText("5 GHz · radio1")).toHaveLength(3);
    // The last day by default, every entity read once.
    await waitFor(() =>
      expect(calls.filter((u) => u.startsWith("/api/v1/metrics?"))).toHaveLength(3),
    );
    const entities = calls
      .filter((u) => u.startsWith("/api/v1/metrics?"))
      .map((u) => new URL(u, "http://test").searchParams.get("entity"));
    expect(entities).toEqual(["node:1", "node:1/dev:br-lan", "node:1/radio:radio1"]);

    expect(screen.getByRole("img", { name: "Throughput" })).toBeVisible();
    expect(screen.getByLabelText("Interface")).toHaveValue("br-lan");
    await user.selectOptions(screen.getByLabelText("Interface"), "eth0");
    expect(screen.getByLabelText("Interface")).toHaveValue("eth0");
    await waitFor(() => expect(calls.some((u) => u.includes("dev%3Aeth0"))).toBe(true));
    expect(screen.getByRole("link", { name: "Open in Metrics" })).toHaveAttribute(
      "href",
      "/insights/metrics?entity=node%3A1&range=24h",
    );
  });
});
