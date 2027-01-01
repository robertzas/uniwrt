import { memoryHistory } from "@solidjs/router";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@solidjs/testing-library";
import { QueryClient, QueryClientProvider } from "@tanstack/solid-query";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { EventRecord } from "../../api/gen/EventRecord";
import type { Job } from "../../api/gen/Job";
import type { SiteSave } from "../../api/gen/SiteSave";
import type { SpeedTest } from "../../api/gen/SpeedTest";
import type { StepName } from "../../api/gen/StepName";
import type { Suggestion } from "../../api/gen/Suggestion";
import type { WanMonitorSettings } from "../../api/gen/WanMonitorSettings";
import type { WanMonitorView } from "../../api/gen/WanMonitorView";
import type { WanTestBody } from "../../api/gen/WanTestBody";
import { createAppRouter } from "../../app/routes";
import { Shell } from "../../app/Shell";
import { summary } from "../../test/fixtures";
import { metricsAnswer } from "../../test/metrics";
import { LUMEN, PPPOE } from "../../test/presets";
import { openTestSocket, SignedInProviders, sendFleet } from "../../test/providers";
import { revisionMeta, siteView } from "../../test/site";
import type { FakeWebSocket } from "../../test/socket";

let calls: { method: string; url: string; body: unknown }[] = [];
let speedTests: SpeedTest[] = [];
let suggestion: Suggestion | null = null;
let wanEvents: EventRecord[] = [];
let head = 2;
let monitor: WanMonitorView;

function monitorView(extra: Partial<WanMonitorView> = {}): WanMonitorView {
  return {
    settings: {
      enabled: true,
      targets: [
        { id: "first-hop", name: "ISP gateway", probe: { kind: "icmp", host: null } },
        { id: "cloudflare", name: "Cloudflare", probe: { kind: "icmp", host: "1.1.1.1" } },
        {
          id: "isp-dns",
          name: "ISP DNS",
          probe: { kind: "dns", via: { via: "upstreams" }, name: "openwrt.org" },
        },
      ],
    },
    gateway: 1,
    health: { state: "up" },
    since: Date.now() - 3 * 3600_000,
    last_hop: null,
    error: null,
    round: {
      at: Date.now() - 10_000,
      route: true,
      first_hop: "100.64.0.1",
      results: [
        { key: "first-hop", sent: 10, rtt_ms: [1, 2, 3, 2, 2, 2, 2, 2, 2, 2], error: null },
        { key: "cloudflare", sent: 10, rtt_ms: [9, 11, 10, 10, 10, 10, 10, 10], error: null },
        { key: "isp-dns@192.0.2.53", sent: 1, rtt_ms: [], error: "timed out" },
      ],
    },
    ...extra,
  };
}

const STEPS: StepName[] = [
  "connect",
  "plan",
  "stage",
  "apply",
  "link",
  "address",
  "gateway",
  "dns",
  "https",
  "ipv6",
  "six_rd",
  "rollback",
];

function wanJob(
  state: Job["state"],
  states: Partial<Record<StepName, Job["steps"][0]["state"]>>,
): Job {
  return {
    id: 21,
    kind: "wan_test",
    target: "gw",
    node: 1,
    revision: null,
    state,
    steps: STEPS.map((name) => ({
      name,
      state: states[name] ?? (state === "running" ? "pending" : "done"),
      detail: name === "address" ? "Lease 203.0.113.57/24" : null,
      started_at: null,
      finished_at: null,
    })),
    nodes: [],
    error: null,
    created_by: 1,
    started_at: 1,
    finished_at: state === "running" ? null : 2,
  };
}

function speedJob(state: Job["state"]): Job {
  return {
    ...wanJob(state, {}),
    id: 31,
    kind: "speed_test",
    steps: (["connect", "idle", "download", "upload", "record"] as StepName[]).map((name) => ({
      name,
      state: state === "running" ? "pending" : "done",
      detail: null,
      started_at: null,
      finished_at: null,
    })),
  };
}

beforeEach(() => {
  calls = [];
  speedTests = [];
  suggestion = null;
  wanEvents = [];
  head = 2;
  monitor = monitorView();
  vi.stubGlobal(
    "fetch",
    vi.fn(async (url: string, init?: RequestInit) => {
      const method = init?.method ?? "GET";
      const body = init?.body ? JSON.parse(String(init.body)) : undefined;
      calls.push({ method, url, body });
      if (url === "/api/v1/site" && method === "GET") return Response.json(siteView(head));
      if (url === "/api/v1/site" && method === "PUT") {
        head += 1;
        return Response.json(siteView(head, (body as SiteSave).config));
      }
      if (url === "/api/v1/isp/presets") return Response.json([PPPOE, LUMEN]);
      if (url === "/api/v1/wan/monitor" && method === "GET") return Response.json(monitor);
      if (url === "/api/v1/wan/monitor" && method === "PUT") {
        monitor = { ...monitor, settings: body as WanMonitorSettings };
        return Response.json(monitor);
      }
      if (url.startsWith("/api/v1/metrics?")) return Response.json(metricsAnswer(url));
      if (url.startsWith("/api/v1/wan/speed-tests")) {
        return Response.json({ tests: speedTests, suggestion });
      }
      if (url === "/api/v1/wan/speed-test") {
        return Response.json(speedJob("running"), { status: 202 });
      }
      if (url.startsWith("/api/v1/events?"))
        return Response.json({ events: wanEvents, next: null });
      if (url === "/api/v1/wan/test") {
        return Response.json(wanJob("running", { connect: "running" }), { status: 202 });
      }
      return Response.json({ status: "ok", version: "1", commit: "x", built_at: "y" });
    }),
  );
});

async function renderInternet(
  mode: "managed" | "observe" = "managed",
  nodes = [summary(1, "gw", { role: "gateway", mode })],
): Promise<FakeWebSocket> {
  const { socket, ws } = openTestSocket();
  const Router = createAppRouter(memoryHistory("/internet"));
  render(() => (
    <QueryClientProvider
      client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}
    >
      <SignedInProviders socket={socket}>
        <Router>{(props) => <Shell>{props.children}</Shell>}</Router>
      </SignedInProviders>
    </QueryClientProvider>
  ));
  sendFleet(ws, nodes);
  ws.receive({ type: "config", topic: "config", head: revisionMeta(head), applied: [] });
  await screen.findByRole("heading", { name: "Internet", level: 1 });
  return ws;
}

describe("Internet", () => {
  it("guides an admin to the gateway while there is none", async () => {
    await renderInternet("managed", [summary(2, "ap", { role: "ap" })]);
    expect(await screen.findByText("No gateway yet")).toBeInTheDocument();
    expect(screen.getByRole("link", { name: "Adopt your gateway" })).toHaveAttribute(
      "href",
      "/devices?adopt=1",
    );
    expect(screen.getByRole("link", { name: "Set up a new router" })).toHaveAttribute(
      "href",
      "/setup",
    );
  });

  it("shows the connection in words", async () => {
    await renderInternet();
    const card = await screen.findByLabelText("Connection");
    expect(await within(card).findByText("Custom settings")).toBeInTheDocument();
    expect(within(card).getByText("DHCPv6 with prefix delegation")).toBeInTheDocument();
    // The fixture's gateway manages no package: applying would leave its WAN alone.
    expect(screen.getByText(/doesn't manage the network package on gw/)).toBeInTheDocument();
  });

  it("picks Lumen, tests it with the 6rd fallback, and saves 6rd when native IPv6 failed", async () => {
    const user = userEvent.setup();
    const ws = await renderInternet();
    await user.click(await screen.findByRole("button", { name: "Set up" }));
    const dialog = await screen.findByRole("dialog", { name: "Internet connection" });
    // The site's country (US) lists its ISPs before the generic presets.
    const lumen = within(dialog).getByRole("button", { name: /Lumen/ });
    expect(lumen.className).toContain("focus-visible:outline-2");
    expect(lumen.className).toContain("focus-visible:outline-accent");
    expect(lumen.className).not.toContain("focus-visible:outline-none");
    await user.click(lumen);
    await waitFor(() =>
      expect(screen.getAllByRole("status").map((el) => el.textContent)).toContain("Settings"),
    );
    await waitFor(() => expect(document.activeElement).toHaveAttribute("tabindex", "-1"));
    expect(within(dialog).getByText(/tries native IPv6 first/)).toBeInTheDocument();
    await user.click(within(dialog).getByRole("button", { name: "Test the connection" }));
    await waitFor(() => expect(calls.some((c) => c.url === "/api/v1/wan/test")).toBe(true));
    const sent = calls.find((c) => c.url === "/api/v1/wan/test")?.body as WanTestBody;
    expect(sent.wan).toMatchObject({
      vlan: 201,
      preset: "us-lumen-ipoe",
      ipv6: { mode: "dhcpv6" },
    });
    expect(sent.fallback).toEqual({
      mode: "6rd",
      prefix: "2602::/24",
      border_relay: "205.171.2.64",
      ipv4_mask_len: 0,
    });
    expect(await within(dialog).findByText("Log in to the gateway")).toBeInTheDocument();

    ws.receive({
      type: "jobs_delta",
      topic: "jobs",
      jobs: [wanJob("succeeded", { ipv6: "failed" })],
    });
    expect(await within(dialog).findByText(/but 6rd did/)).toBeInTheDocument();
    await user.click(within(dialog).getByRole("button", { name: "Save" }));
    expect(await within(dialog).findByText("Saved as revision 3")).toBeInTheDocument();
    const put = calls.find((c) => c.method === "PUT" && c.url === "/api/v1/site")?.body as SiteSave;
    expect(put.base).toBe(2);
    expect(put.message).toBe("Internet: Lumen / Quantum Fiber / CenturyLink Fiber · IPoE");
    expect(put.config.wan).toMatchObject({ vlan: 201, ipv6: { mode: "6rd", prefix: "2602::/24" } });
    expect(within(dialog).getByRole("button", { name: "Review and apply" })).toBeEnabled();
  });

  it("asks for a preset's fields and checks them before testing", async () => {
    const user = userEvent.setup();
    await renderInternet("observe");
    expect(await screen.findByText(/gw is in observe mode/)).toBeInTheDocument();
    await user.click(await screen.findByRole("button", { name: "Set up" }));
    const dialog = await screen.findByRole("dialog", { name: "Internet connection" });
    await user.click(within(dialog).getByRole("button", { name: /DSL and PPPoE fiber/ }));
    // The gateway is observed: no test, but saving works.
    expect(within(dialog).getByRole("button", { name: "Test the connection" })).toBeDisabled();
    expect(within(dialog).getByText(/so it needs management on/)).toBeInTheDocument();
    await user.click(within(dialog).getByRole("button", { name: "Save without testing" }));
    expect(within(dialog).getByText("PPPoE needs the ISP's username")).toBeInTheDocument();
    await user.type(within(dialog).getByLabelText("Username"), "me@isp");
    await user.type(within(dialog).getByLabelText("Password"), "secret");
    await user.click(within(dialog).getByRole("button", { name: "Save without testing" }));
    expect(await within(dialog).findByText("Saved as revision 3")).toBeInTheDocument();
    const put = calls.find((c) => c.method === "PUT" && c.url === "/api/v1/site")?.body as SiteSave;
    expect(put.config.wan.proto).toEqual({
      kind: "pppoe",
      username: "me@isp",
      password: null,
      service: null,
    });
    expect(put.secrets).toEqual({ "wan/password": "secret" });
    expect(put.config.wan.mtu).toBe(1492);
  });
});

function speedTest(extra: Partial<SpeedTest> = {}): SpeedTest {
  return {
    job: 30,
    node: 1,
    at: 1_800_000_000_000,
    bypassed: true,
    download_kbps: 500_000,
    upload_kbps: 100_000,
    idle_us: 9_000,
    download_us: 104_000,
    upload_us: 249_000,
    grade: "D",
    ...extra,
  };
}

describe("SQM, speed tests, failover and the timeline", () => {
  it("runs a test of the line, takes its suggestion and saves SQM", async () => {
    const user = userEvent.setup();
    speedTests = [speedTest()];
    suggestion = { job: 30, download_kbps: 450_000, upload_kbps: 95_000, drifted: false };
    const ws = await renderInternet();
    const card = await screen.findByLabelText("Speed and bufferbloat");
    expect(
      await within(card).findByText("A busy line makes everything sluggish."),
    ).toBeInTheDocument();
    expect(within(card).getByText(/shaping at 450 Mb\/s down and 95 Mb\/s up/)).toBeInTheDocument();

    await user.click(within(card).getByRole("button", { name: "Measure the line" }));
    await waitFor(() => expect(calls.some((c) => c.url === "/api/v1/wan/speed-test")).toBe(true));
    expect(calls.find((c) => c.url === "/api/v1/wan/speed-test")?.body).toEqual({
      bypass_sqm: true,
    });
    expect(await within(card).findByText("Latency, idle")).toBeInTheDocument();
    const reads = () => calls.filter((c) => c.url.startsWith("/api/v1/wan/speed-tests")).length;
    const before = reads();
    ws.receive({ type: "jobs_delta", topic: "jobs", jobs: [speedJob("succeeded")] });
    await waitFor(() => expect(reads()).toBeGreaterThan(before));

    await user.click(within(card).getByRole("button", { name: "Use these rates" }));
    const sqm = screen.getByLabelText("Smart queueing");
    expect(within(sqm).getByLabelText("Download (Mbit/s)")).toHaveValue("450");
    expect(within(sqm).getByLabelText("Upload (Mbit/s)")).toHaveValue("95");
    await user.selectOptions(within(sqm).getByLabelText("Link layer"), "fiber");
    await user.click(within(sqm).getByRole("button", { name: "Save" }));
    expect(await within(sqm).findByText(/Saved as revision 3/)).toBeInTheDocument();
    expect(within(sqm).getByText(/installs the packages/)).toBeInTheDocument();
    const put = calls.find((c) => c.method === "PUT" && c.url === "/api/v1/site")?.body as SiteSave;
    expect(put.message).toBe("SQM");
    expect(put.config.wan.sqm).toEqual({
      download_kbps: 450_000,
      upload_kbps: 95_000,
      overhead: 38,
      autotune: true,
    });
  });

  it("checks a rate before saving", async () => {
    const user = userEvent.setup();
    await renderInternet();
    const sqm = await screen.findByLabelText("Smart queueing");
    expect(within(sqm).getByText(/the ISP's buffers fill/)).toBeInTheDocument();
    await user.click(within(sqm).getByRole("button", { name: "Edit" }));
    await user.click(within(sqm).getByLabelText("Shape the line with cake"));
    await user.type(within(sqm).getByLabelText("Download (Mbit/s)"), "lots");
    await user.click(within(sqm).getByRole("button", { name: "Save" }));
    expect(within(sqm).getAllByText("A rate is 0.064 to 10000 Mbit/s")).toHaveLength(2);
    expect(calls.some((c) => c.method === "PUT")).toBe(false);
  });

  it("saves a USB backup line", async () => {
    const user = userEvent.setup();
    await renderInternet();
    const card = await screen.findByLabelText("Failover");
    await user.click(within(card).getByRole("button", { name: "Edit" }));
    await user.click(within(card).getByLabelText("Fail over to a backup line"));
    await user.click(within(card).getByRole("button", { name: "USB tethering" }));
    await user.click(within(card).getByRole("button", { name: "Save" }));
    expect(await within(card).findByText(/Saved as revision 3/)).toBeInTheDocument();
    const put = calls.find((c) => c.method === "PUT" && c.url === "/api/v1/site")?.body as SiteSave;
    expect(put.config.wan.failover).toEqual({
      link: { kind: "usb", device: "usb0" },
      proto: { kind: "dhcp" },
    });
  });

  it("charts the WAN's outages", async () => {
    const at = Date.now() - 3600_000;
    const event = (id: number, when: number, what: EventRecord["what"]): EventRecord => ({
      id,
      at: when,
      last_at: when,
      count: 1,
      level: "notice",
      category: "wan",
      node: 1,
      client: null,
      condition: null,
      what,
    });
    wanEvents = [
      event(2, at + 120_000, { kind: "wan_up", device: "eth1", down_ms: 120_000 }),
      event(1, at, { kind: "wan_down", device: "eth1" }),
    ];
    await renderInternet();
    const card = await screen.findByLabelText("Connection history");
    expect(await within(card).findByText("Internet down on gw (eth1)")).toBeInTheDocument();
    expect(within(card).getByText("Internet back on gw (eth1)")).toBeInTheDocument();
    expect(within(card).getByRole("img", { name: /^Up 5\dm/ })).toBeInTheDocument();
  });

  it("shows loading and a retryable error for the timeline and outages", async () => {
    const baseFetch = globalThis.fetch;
    const pending: ((response: Response) => void)[] = [];
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: string, init?: RequestInit) => {
        if (url.startsWith("/api/v1/events?")) {
          return await new Promise<Response>((resolve) => {
            pending.push(resolve);
          });
        }
        return baseFetch(url, init);
      }),
    );
    await renderInternet();
    const history = await screen.findByLabelText("Connection history");
    expect(within(history).getByRole("status")).toHaveTextContent("Loading the connection history");
    expect(
      within(history).queryByRole("img", { name: /Up .* without a break/ }),
    ).not.toBeInTheDocument();
    const monitor = await screen.findByLabelText("Connection quality");
    expect(await within(monitor).findByText(/Loading the outages/)).toBeInTheDocument();
    for (const resolve of pending) {
      resolve(
        Response.json(
          { title: "Error", detail: "events down" },
          { status: 500, headers: { "content-type": "application/problem+json" } },
        ),
      );
    }
    expect(await within(history).findByRole("alert")).toHaveTextContent("events down");
    expect(await within(monitor).findByRole("alert")).toHaveTextContent("events down");
    expect(
      within(history).queryByRole("img", { name: /Up .* without a break/ }),
    ).not.toBeInTheDocument();
    vi.stubGlobal("fetch", baseFetch);
    await userEvent.setup().click(within(history).getByRole("button", { name: "Try again" }));
    expect(await within(history).findByRole("img", { name: /^Up / })).toBeInTheDocument();
  });
});

describe("the WAN monitor", () => {
  const event = (id: number, when: number, what: EventRecord["what"]): EventRecord => ({
    id,
    at: when,
    last_at: when,
    count: 1,
    level: "critical",
    category: "wan",
    node: 1,
    client: null,
    condition: null,
    what,
  });

  it("shows the health, the latest round, a target's chart and the outages", async () => {
    const user = userEvent.setup();
    monitor = monitorView({
      health: { state: "down", fault: "line" },
      since: Date.now() - 5 * 60_000,
      last_hop: "192.168.100.1",
    });
    const start = Date.now() - 86_400_000;
    wanEvents = [
      event(4, Date.now() - 5 * 60_000, { kind: "wan_outage", fault: "line", last_hop: null }),
      event(3, start + 180_000, { kind: "wan_restored", fault: "isp", down_ms: 180_000 }),
      event(2, start, { kind: "wan_outage", fault: "isp", last_hop: "100.64.0.1" }),
    ];
    await renderInternet();
    const card = await screen.findByLabelText("Connection quality");
    expect(await within(card).findByText("Internet down")).toBeInTheDocument();
    expect(within(card).getByText(/The fault is on the line/)).toBeInTheDocument();
    expect(within(card).getByText("A traceroute still reaches 192.168.100.1.")).toBeInTheDocument();
    expect(within(card).getByText(/ISP's first hop 100\.64\.0\.1/)).toBeInTheDocument();

    const table = within(card).getByRole("table", { name: "Latest round" });
    const cloudflare = within(table).getByText("Cloudflare").closest("tr") as HTMLElement;
    expect(within(cloudflare).getByText("1.1.1.1")).toBeInTheDocument();
    expect(within(cloudflare).getByText(/^20\s?%$/)).toBeInTheDocument();
    const dns = within(table).getByText("ISP DNS · 192.0.2.53").closest("tr") as HTMLElement;
    expect(within(dns).getByText("No answer")).toHaveAttribute("title", "timed out");

    // Picking a target by keyboard charts it: the stored series of `probe:<key>`.
    const pick = within(cloudflare).getByRole("button", { name: /^Cloudflare/ });
    expect(cloudflare).not.toHaveAttribute("tabindex");
    expect(pick).toHaveAttribute("aria-pressed", "false");
    pick.focus();
    await user.keyboard("{Enter}");
    expect(within(card).getByLabelText("Target")).toHaveValue("cloudflare");
    await waitFor(() =>
      expect(calls.some((c) => c.url.includes("entity=probe%3Acloudflare"))).toBe(true),
    );

    const outages = within(card).getByLabelText("Outages");
    expect(await within(outages).findByText("Ongoing")).toBeInTheDocument();
    expect(within(outages).getByText("Line, ONT or modem")).toBeInTheDocument();
    expect(within(outages).getByText(/reached 100\.64\.0\.1/)).toBeInTheDocument();
    expect(within(outages).getByText("Lasted 3m")).toBeInTheDocument();
  });

  it("ticks the WAN clock and refreshes the timeline and outages every minute", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    try {
      monitor = monitorView({
        health: { state: "down", fault: "line" },
        since: Date.now() - 5 * 60_000,
      });
      await renderInternet();
      const card = await screen.findByLabelText("Connection quality");
      expect(await within(card).findByText(/5m/)).toBeInTheDocument();
      const reads = () =>
        calls.filter(
          (c) =>
            c.url.startsWith("/api/v1/events?") &&
            (c.url.includes("categories=wan") || c.url.includes("from=")),
        ).length;
      const before = reads();
      await vi.advanceTimersByTimeAsync(61_000);
      await waitFor(() => expect(within(card).getByText(/6m/)).toBeInTheDocument());
      await waitFor(() => expect(reads()).toBeGreaterThan(before));
    } finally {
      vi.useRealTimers();
    }
  });

  it("keeps the timeline and outages on screen while their minute refresh is pending", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    try {
      const now = Date.now();
      monitor = monitorView({ health: { state: "down", fault: "line" }, since: now - 5 * 60_000 });
      wanEvents = [
        event(2, now - 60_000, { kind: "wan_up", device: "eth1", down_ms: 60_000 }),
        event(1, now - 120_000, { kind: "wan_down", device: "eth1" }),
        event(3, now - 3 * 3600_000, { kind: "wan_outage", fault: "line", last_hop: null }),
      ];
      await renderInternet();
      const card = await screen.findByLabelText("Connection quality");
      expect(await within(card).findByText("Line, ONT or modem")).toBeInTheDocument();
      const history = await screen.findByLabelText("Connection history");
      expect(await within(history).findByText("Internet down on gw (eth1)")).toBeInTheDocument();

      const baseFetch = globalThis.fetch;
      let pending = 0;
      vi.stubGlobal(
        "fetch",
        vi.fn(async (url: string, init?: RequestInit) => {
          if (String(url).startsWith("/api/v1/events?")) {
            pending += 1;
            return await new Promise<Response>(() => {});
          }
          return baseFetch(url, init);
        }),
      );
      await vi.advanceTimersByTimeAsync(61_000);
      await waitFor(() => expect(pending).toBeGreaterThan(0));
      expect(within(history).queryByText(/Loading the connection history/)).not.toBeInTheDocument();
      expect(within(history).getByText("Internet down on gw (eth1)")).toBeInTheDocument();
      expect(within(card).queryByText(/Loading the outages/)).not.toBeInTheDocument();
      expect(within(card).getByText("Line, ONT or modem")).toBeInTheDocument();
    } finally {
      vi.unstubAllGlobals();
      vi.useRealTimers();
    }
  });

  it("guards Cancel, Escape and a click outside on dirty probe targets", async () => {
    const user = userEvent.setup();
    await renderInternet();
    const card = await screen.findByLabelText("Connection quality");
    await user.click(await within(card).findByRole("button", { name: "Targets" }));
    const dialog = await screen.findByRole("dialog", { name: "Probe targets" });
    await waitFor(() => expect(dialog).toContainElement(document.activeElement as HTMLElement));
    await user.click(within(dialog).getByRole("checkbox", { name: "Probe the connection" }));
    const confirm = vi.spyOn(window, "confirm").mockReturnValue(false);
    await user.click(within(dialog).getByRole("button", { name: "Cancel" }));
    expect(confirm).toHaveBeenCalledWith("Discard your unsaved changes?");
    expect(screen.getByRole("dialog", { name: "Probe targets" })).toBeInTheDocument();
    await user.keyboard("{Escape}");
    expect(confirm).toHaveBeenCalledTimes(2);
    fireEvent.pointerDown(document.body, { button: 0, pointerType: "mouse" });
    expect(confirm).toHaveBeenCalledTimes(3);
    expect(screen.getByRole("dialog", { name: "Probe targets" })).toBeInTheDocument();
    confirm.mockReturnValue(true);
    await user.click(within(dialog).getByRole("button", { name: "Cancel" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
    confirm.mockRestore();
  });

  it("lets an admin add a target, checked before it is saved", async () => {
    const user = userEvent.setup();
    await renderInternet();
    const card = await screen.findByLabelText("Connection quality");
    await user.click(await within(card).findByRole("button", { name: "Targets" }));
    const dialog = await screen.findByRole("dialog", { name: "Probe targets" });
    expect(within(dialog).getByText("probe:cloudflare")).toBeInTheDocument();
    await user.click(within(dialog).getByRole("button", { name: "Add a target" }));
    await user.type(within(dialog).getAllByLabelText("Name").at(-1) as HTMLElement, "Home NAS");
    await user.selectOptions(
      within(dialog).getAllByLabelText("Probe").at(-1) as HTMLElement,
      "http",
    );
    await user.type(within(dialog).getByLabelText("URL"), "nas.lan");
    await user.click(within(dialog).getByRole("button", { name: "Save" }));
    expect(within(dialog).getByText("An http:// or https:// URL with a host")).toBeInTheDocument();
    expect(calls.some((c) => c.method === "PUT")).toBe(false);

    await user.clear(within(dialog).getByLabelText("URL"));
    await user.type(within(dialog).getByLabelText("URL"), "http://nas.lan:5000/");
    await user.click(within(dialog).getByRole("button", { name: "Remove ISP DNS" }));
    await user.click(within(dialog).getByRole("button", { name: "Save" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
    const put = calls.find((c) => c.method === "PUT" && c.url === "/api/v1/wan/monitor");
    const sent = put?.body as WanMonitorSettings;
    expect(sent.targets.map((target) => target.id)).toEqual([
      "first-hop",
      "cloudflare",
      "home-nas",
    ]);
    expect(sent.targets[2]?.probe).toEqual({
      kind: "http",
      url: "http://nas.lan:5000/",
    });
  });

  it("shows the connection card's error when ISP presets fail, and still renders when speed tests fail", async () => {
    const base = globalThis.fetch;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: string, init?: RequestInit) => {
        if (url === "/api/v1/isp/presets") {
          return Response.json(
            { title: "Internal Server Error", detail: "presets unavailable" },
            { status: 500, headers: { "content-type": "application/problem+json" } },
          );
        }
        return base(url, init);
      }),
    );
    await renderInternet();
    const card = await screen.findByLabelText("Connection");
    expect(await within(card).findByText("presets unavailable")).toBeInTheDocument();
    expect(
      screen.queryByRole("heading", { name: "This page hit a problem" }),
    ).not.toBeInTheDocument();

    vi.stubGlobal("fetch", async (url: string, init?: RequestInit) => {
      if (url.startsWith("/api/v1/wan/speed-tests")) {
        return Response.json(
          { title: "Internal Server Error", detail: "speed tests unavailable" },
          { status: 500, headers: { "content-type": "application/problem+json" } },
        );
      }
      return base(url, init);
    });
    cleanup();
    await renderInternet();
    const connection = await screen.findByLabelText("Connection");
    expect(await within(connection).findByText("Custom settings")).toBeInTheDocument();
  });

  it("shows one QueryError when the site fails to load", async () => {
    const base = globalThis.fetch;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: string, init?: RequestInit) =>
        url === "/api/v1/site"
          ? Response.json(
              { title: "Internal Server Error", detail: "site unavailable" },
              { status: 500, headers: { "content-type": "application/problem+json" } },
            )
          : base(url, init),
      ),
    );
    await renderInternet();
    expect(await screen.findByText("site unavailable")).toBeInTheDocument();
    expect(screen.getByText("This page hit a problem")).toBeInTheDocument();
    await waitFor(() => expect(screen.getAllByRole("alert")).toHaveLength(1));
  });
});
