import { memoryHistory } from "@solidjs/router";
import { render, screen, waitFor, within } from "@solidjs/testing-library";
import { QueryClient, QueryClientProvider } from "@tanstack/solid-query";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { GatewayView } from "../../api/gen/GatewayView";
import type { LocalGatewayView } from "../../api/gen/LocalGatewayView";
import type { NodeFacts } from "../../api/gen/NodeFacts";
import type { SiteConfig } from "../../api/gen/SiteConfig";
import type { SiteSave } from "../../api/gen/SiteSave";
import type { SiteView } from "../../api/gen/SiteView";
import { blocklistsView } from "../../test/blocklists";
import { adoptJob, detail, facts, summary } from "../../test/fixtures";
import { applyJob, applyPlan } from "../../test/plan";
import { LUMEN, PPPOE } from "../../test/presets";
import { openTestSocket, SignedInProviders, sendFleet } from "../../test/providers";
import { revisionMeta, siteView } from "../../test/site";
import type { FakeWebSocket } from "../../test/socket";
import { createAppRouter } from "../routes";

let calls: { method: string; url: string; body: unknown }[] = [];
let found: GatewayView[] = [];
let local: LocalGatewayView | null = null;
let head = 1;
let saved: SiteConfig | undefined;
let secrets: SiteView["secrets"] = [];

const FACTORY: GatewayView = {
  host: "192.168.1.1",
  port: 22,
  host_key: "ssh-ed25519 AAAAC3Nza",
  fingerprint: "SHA256:5bXUECT2eXzZC5NK7F9nS1zBxpxX7K8ubpDXGxs9sGY",
  algorithm: "ssh-ed25519",
  blank: true,
  model: "GL.iNet GL-MT6000",
  hostname: "OpenWrt",
  release: "OpenWrt 25.12.6",
  unsupported: null,
  adopted: null,
};

/** What the address plan suggests for a guest network in 10.0.0.0/16. */
const GUEST = {
  ...siteView(1).config.networks[0],
  id: "guest",
  name: "Guest",
  purpose: "guest",
  vlan: 40,
  ipv4: {
    address: "10.0.40.1/24",
    dhcp: {
      start: "10.0.40.100",
      end: "10.0.40.249",
      lease_time_s: 43200,
      reservations: [],
      options: { dns: [], ntp: [], domain: null, boot: null, custom: [] },
    },
  },
  isolation: true,
};

/** The gateway's facts with a radio per band. */
function radioFacts(bands: string[]): NodeFacts {
  const radios = bands.map((band, i) => ({ name: `radio${i}`, band }));
  return { ...facts(10), radios: radios as unknown as NodeFacts["radios"] };
}

beforeEach(() => {
  calls = [];
  found = [FACTORY];
  local = null;
  head = 1;
  saved = undefined;
  secrets = [];
  vi.stubGlobal(
    "fetch",
    vi.fn(async (url: string, init?: RequestInit) => {
      const method = init?.method ?? "GET";
      const body = init?.body ? JSON.parse(String(init.body)) : undefined;
      calls.push({ method, url, body });
      if (url === "/api/v1/site" && method === "GET") {
        return Response.json({ ...siteView(head, saved), secrets });
      }
      if (url === "/api/v1/site" && method === "PUT") {
        head += 1;
        saved = (body as SiteSave).config;
        return Response.json(siteView(head, saved));
      }
      if (url === "/api/v1/isp/presets") return Response.json([PPPOE, LUMEN]);
      if (url === "/api/v1/ipam/network?purpose=guest") return Response.json(GUEST);
      if (url === "/api/v1/adopt/local" && method === "GET") return Response.json(local);
      if (url === "/api/v1/adopt/local") {
        return Response.json(adoptJob(11, "127.0.0.1", 0), { status: 202 });
      }
      if (url === "/api/v1/bootstrap/gateway") {
        return Response.json({ candidates: ["192.168.1.1"], gateways: found });
      }
      if (url === "/api/v1/adopt") {
        return Response.json(adoptJob(11, "192.168.1.1", 0), { status: 202 });
      }
      if (url === "/api/v1/nodes/1/management") {
        return Response.json({ ...adoptJob(12, "192.168.1.1", 0), kind: "manage", node: 1 });
      }
      if (url === "/api/v1/nodes/1") return Response.json(detail(radioFacts(["2g", "5g", "6g"])));
      if (url === "/api/v1/apply/plan") return Response.json(applyPlan());
      if (url === "/api/v1/services/blocklists") return Response.json(blocklistsView());
      if (url === "/api/v1/apply") return Response.json(applyJob("running"), { status: 202 });
      return Response.json({ status: "ok", version: "1", commit: "x", built_at: "y" });
    }),
  );
});

const sent = (method: string, url: string) =>
  calls.find((call) => call.method === method && call.url === url)?.body;
const saves = () =>
  calls
    .filter((c) => c.method === "PUT" && c.url === "/api/v1/site")
    .map((c) => c.body as SiteSave);

async function renderSetup(
  role: "admin" | "viewer" = "admin",
  path = "/setup",
  client = new QueryClient(),
) {
  const { socket, ws } = openTestSocket();
  const history = memoryHistory(path);
  const Router = createAppRouter(history);
  render(() => (
    <QueryClientProvider client={client}>
      <SignedInProviders socket={socket} role={role}>
        <Router />
      </SignedInProviders>
    </QueryClientProvider>
  ));
  await screen.findByRole(
    "heading",
    { name: "Set up your internet router", level: 1 },
    { timeout: 10_000 },
  );
  return { ws, history };
}

const jobs = (ws: FakeWebSocket, job: unknown) =>
  ws.receive({ type: "jobs_delta", topic: "jobs", jobs: [job] } as never);

describe("the first-run wizard", () => {
  it("finds a factory-default router, adopts it as the gateway and manages it", async () => {
    const user = userEvent.setup();
    const { ws } = await renderSetup();
    sendFleet(ws, []);

    expect(await screen.findByText("GL.iNet GL-MT6000")).toBeInTheDocument();
    expect(screen.getByText("Factory defaults")).toBeInTheDocument();
    expect(screen.getByText(FACTORY.fingerprint)).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Use this router" }));
    // Without a password, and as the gateway: nothing else says so before it has internet.
    await waitFor(() =>
      expect(sent("POST", "/api/v1/adopt")).toEqual({
        host: "192.168.1.1",
        host_key: FACTORY.host_key,
        role: "gateway",
        password: "",
      }),
    );
    expect(await screen.findByText("Adopting the router")).toBeInTheDocument();

    jobs(ws, adoptJob(11, "192.168.1.1", 9, "done", { state: "succeeded", node: 1 }));
    await waitFor(() =>
      expect(sent("PUT", "/api/v1/nodes/1/management")).toEqual({ enabled: true }),
    );
    expect(await screen.findByText("Turning on management")).toBeInTheDocument();

    sendFleet(ws, [summary(1, "OpenWrt", { role: "gateway", mode: "managed" })]);
    expect(await screen.findByText("OpenWrt is your gateway")).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Continue" }));
    expect(
      await screen.findByRole("heading", { name: "Connect to the internet" }, { timeout: 10_000 }),
    ).toBeVisible();
  });

  it("adopts the router it runs on over loopback, without a password or a host key (D-166)", async () => {
    local = {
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
    const user = userEvent.setup();
    const { ws } = await renderSetup();
    sendFleet(ws, []);

    expect(await screen.findByText("Runs this controller")).toBeInTheDocument();
    expect(screen.getByText("Linksys E8450")).toBeInTheDocument();
    expect(screen.queryByText("SSH host key")).toBeNull();
    expect(screen.queryByLabelText("Root password")).toBeNull();
    await user.click(screen.getByRole("button", { name: "Adopt and continue" }));
    await waitFor(() => expect(sent("POST", "/api/v1/adopt/local")).toEqual({}));
    expect(sent("GET", "/api/v1/bootstrap/gateway")).toBeUndefined();
    expect(sent("POST", "/api/v1/adopt")).toBeUndefined();
  });

  it("asks what to do with a router that is configured, and leaves for the import to keep it", async () => {
    found = [{ ...FACTORY, blank: false, model: null, release: null }];
    const user = userEvent.setup();
    const { ws, history } = await renderSetup();
    sendFleet(ws, []);

    expect(await screen.findByText("Already configured")).toBeInTheDocument();
    const adopt = screen.getByRole("button", { name: "Adopt and continue" });
    expect(adopt).toBeDisabled();
    await user.type(screen.getByLabelText("Root password"), "hunter2!");
    await user.click(screen.getByRole("radio", { name: /Keep its configuration/ }));
    await user.click(screen.getByRole("button", { name: "Adopt and import" }));
    await waitFor(() =>
      expect(sent("POST", "/api/v1/adopt")).toMatchObject({
        role: "gateway",
        password: "hunter2!",
      }),
    );

    jobs(ws, adoptJob(11, "192.168.1.1", 9, "done", { state: "succeeded", node: 1 }));
    await waitFor(() => expect(history.get()).toBe("/settings/import"));
    // Kept as it is: management stays off.
    expect(sent("PUT", "/api/v1/nodes/1/management")).toBeUndefined();
  });

  it("adopts a router on an unsupported release only when asked to", async () => {
    const why = "The node runs OpenWrt 23.05.5; OpenWrt 24.10 or later is required";
    found = [{ ...FACTORY, release: "OpenWrt 23.05.5", unsupported: why }];
    const user = userEvent.setup();
    const { ws } = await renderSetup();
    sendFleet(ws, []);

    expect(await screen.findByText("This router's release isn't supported")).toBeInTheDocument();
    expect(screen.getByText(why)).toBeInTheDocument();
    const use = screen.getByRole("button", { name: "Use this router" });
    expect(use).toBeDisabled();
    await user.click(screen.getByRole("checkbox", { name: /Adopt it anyway/ }));
    expect(use).toBeEnabled();
    await user.click(use);
    await waitFor(() =>
      expect(sent("POST", "/api/v1/adopt")).toMatchObject({
        host: "192.168.1.1",
        role: "gateway",
        allow_unsupported_release: true,
      }),
    );
  });

  it("says so when no router answers, and takes an address", async () => {
    found = [];
    const { ws } = await renderSetup();
    sendFleet(ws, []);
    expect(await screen.findByText("No OpenWrt router answered")).toBeInTheDocument();
    expect(screen.getByLabelText("Router address")).toBeVisible();
    expect(screen.getByRole("button", { name: "Look there" })).toBeDisabled();
  });

  it("saves each step as a revision, applies none until the review, then applies them", async () => {
    const user = userEvent.setup();
    const { ws, history } = await renderSetup();
    sendFleet(ws, [summary(1, "OpenWrt", { role: "gateway", mode: "managed" })]);

    await user.click(await screen.findByRole("button", { name: "Continue" }));
    await screen.findByRole("heading", { name: "Connect to the internet" }, { timeout: 10_000 });
    expect(history.get()).toBe("/setup?step=internet");
    // The gateway manages what a router needs.
    expect(saves()[0]?.config.nodes.find((n) => n.node === 1)?.managed).toEqual([
      "dhcp",
      "firewall",
      "network",
      "system",
      "wireless",
    ]);
    await user.click(await screen.findByRole("button", { name: /Lumen/ }));
    await user.click(screen.getByRole("button", { name: "Continue" }));

    await screen.findByRole("heading", { name: "Plan your networks" }, { timeout: 10_000 });
    expect(saves().at(-1)?.config.wan.preset).toBe("us-lumen-ipoe");
    const space = screen.getByLabelText("Address space");
    await user.clear(space);
    await user.type(space, "10.0.0.0/16");
    // The main network moved with the space, its pool along.
    const main = within(screen.getByRole("region", { name: "Main network" }));
    const address = main.getByLabelText("Gateway address");
    expect(address).toHaveValue("10.0.1.1/24");
    expect(main.getByLabelText("Pool start")).toHaveValue("10.0.1.100");
    await user.clear(address);
    await user.type(address, "10.0.0.1/15");
    await user.click(screen.getByRole("button", { name: "Continue" }));
    expect(screen.getByText(/prefix between \/16 and \/30/)).toBeInTheDocument();
    expect(saves()).toHaveLength(2);
    await user.clear(address);
    await user.type(address, "10.0.0.1/22");
    expect(main.getByLabelText("Pool end")).toHaveValue("10.0.3.249");
    expect(screen.getByText(/moves to 10.0.0.1/)).toBeInTheDocument();

    // Adding a network saves the step first, then the editor saves the network.
    await user.click(screen.getByRole("button", { name: "Add a network" }));
    const choose = within(await screen.findByRole("dialog", { name: "New network" }));
    expect(saves().at(-1)?.config.networks[0]?.ipv4?.address).toBe("10.0.0.1/22");
    await user.click(choose.getByRole("button", { name: /^Guest/ }));
    await user.click(choose.getByRole("button", { name: "Continue" }));
    const editor = within(await screen.findByRole("dialog", { name: "New network" }));
    await user.click(editor.getByRole("button", { name: "Save" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
    expect(
      saves()
        .at(-1)
        ?.config.networks.map((n) => n.id),
    ).toEqual(["lan", "guest"]);
    const others = within(screen.getByRole("region", { name: "Other networks" }));
    expect(others.getByRole("listitem", { name: "Guest" })).toBeInTheDocument();
    expect(others.getByText("10.0.40.0/24")).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Continue" }));

    await screen.findByRole("heading", { name: "Start your Wi-Fi" }, { timeout: 10_000 });
    // Nothing changed since the editor's save: no revision of its own.
    expect(saves()).toHaveLength(4);
    expect(saves().at(-1)?.config.addressing.ipv4).toBe("10.0.0.0/16");
    expect(await screen.findByText("On 2.4 GHz and 5 GHz.")).toBeInTheDocument();
    expect(screen.getByText(/6 GHz radio stays off/)).toBeInTheDocument();
    // What is missing shows once Continue is tried.
    const ssid = screen.getByLabelText("Network name (SSID)");
    await user.clear(ssid);
    await user.click(screen.getByRole("button", { name: "Continue" }));
    expect(screen.getByText("Enter a name of up to 32 bytes.")).toBeInTheDocument();
    await user.type(ssid, "Maple Street");
    await user.type(screen.getByLabelText("Passphrase"), "a long passphrase");
    await user.selectOptions(screen.getByLabelText("Country"), "US");
    await user.click(screen.getByRole("button", { name: "Continue" }));

    // Security, Services and System: the pages' cards, holding nothing, so saving nothing.
    for (const heading of [
      "Secure your networks",
      "Choose your services",
      "Name your site",
      "Add your access points",
    ]) {
      await screen.findByRole("heading", { name: heading }, { timeout: 10_000 });
      await user.click(screen.getByRole("button", { name: "Continue" }));
    }
    await screen.findByRole("heading", { name: "Review and apply" }, { timeout: 10_000 });
    const wifi = saves().at(-1);
    expect(wifi?.message).toBe("First-run setup");
    expect(wifi?.secrets).toEqual({ "wlans/home/passphrase": "a long passphrase" });
    expect(wifi?.config.wlans.find((w) => w.id === "home")).toMatchObject({
      ssid: "Maple Street",
      bands: ["2g", "5g"],
    });
    expect(wifi?.config.site.country).toBe("US");
    expect(saves()).toHaveLength(5);
    expect(screen.getByText("Maple Street on 2.4 GHz and 5 GHz · US")).toBeInTheDocument();
    expect(screen.getByText("10.0.0.0/22, router at 10.0.0.1")).toBeInTheDocument();
    expect(screen.getByText("Guest · VLAN 40 · 10.0.40.1/24")).toBeInTheDocument();
    expect(screen.getByText("This network is renumbered")).toBeInTheDocument();
    expect(sent("POST", "/api/v1/apply")).toBeUndefined();

    await user.click(screen.getByRole("button", { name: "Check with the router" }));
    const apply = await screen.findByRole("button", { name: "Apply" });
    // The review checks what the steps saved, and saves nothing itself.
    expect(saves()).toHaveLength(5);
    await user.click(apply);
    await waitFor(() => expect(sent("POST", "/api/v1/apply")).toEqual({ revision: 5 }));
    expect(await screen.findByRole("progressbar")).toBeInTheDocument();
    jobs(ws, applyJob("succeeded"));
    expect(await screen.findByText("Your router is set up")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Skip for now" })).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Open the dashboard" })).toBeEnabled();
  });

  it("resumes at the step in its address, from what was saved", async () => {
    secrets = [{ path: "wlans/home/passphrase", set: true }] as SiteView["secrets"];
    const user = userEvent.setup();
    const { ws } = await renderSetup("admin", "/setup?step=wifi");
    sendFleet(ws, [summary(1, "OpenWrt", { role: "gateway", mode: "managed" })]);
    await screen.findByRole("heading", { name: "Start your Wi-Fi" }, { timeout: 10_000 });
    // The saved WLAN, its passphrase kept by the vault.
    const home = siteView(1).config.wlans.find((w) => w.id === "home");
    expect(screen.getByLabelText("Network name (SSID)")).toHaveValue(home?.ssid);
    expect(screen.getByText(/Leave it empty to keep it/)).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Back" }));
    expect(
      await screen.findByRole("heading", { name: "Plan your networks" }, { timeout: 10_000 }),
    ).toBeVisible();
  });

  it("saves and validates the current step before a forward step link, so Review shows what applies", async () => {
    secrets = [{ path: "wlans/home/passphrase", set: true }] as SiteView["secrets"];
    const user = userEvent.setup();
    const { ws, history } = await renderSetup("admin", "/setup?step=wifi");
    sendFleet(ws, [summary(1, "OpenWrt", { role: "gateway", mode: "managed" })]);
    await screen.findByRole("heading", { name: "Start your Wi-Fi" }, { timeout: 10_000 });
    const ssid = screen.getByLabelText("Network name (SSID)");
    await user.clear(ssid);
    // An invalid draft cannot be jumped past, just like Continue.
    await user.click(screen.getByRole("button", { name: "Review" }));
    expect(await screen.findByText("Enter a name of up to 32 bytes.")).toBeVisible();
    expect(saves()).toHaveLength(0);
    expect(history.get()).toBe("/setup?step=wifi");

    // A valid draft is saved first; the Review rows come from that saved view.
    await user.type(ssid, "Maple Street");
    await user.click(screen.getByRole("button", { name: "Review" }));
    await screen.findByRole("heading", { name: "Review and apply" }, { timeout: 10_000 });
    expect(saves()).toHaveLength(1);
    expect(
      saves()
        .at(-1)
        ?.config.wlans.find((w) => w.id === "home")?.ssid,
    ).toBe("Maple Street");
    expect(screen.getByText("Maple Street on 2.4 GHz and 5 GHz · US")).toBeInTheDocument();
  });

  it("saves dirty intermediate drafts in order when jumping forward after going back", async () => {
    secrets = [{ path: "wlans/home/passphrase", set: true }] as SiteView["secrets"];
    const user = userEvent.setup();
    const { ws } = await renderSetup("admin", "/setup?step=wifi");
    sendFleet(ws, [summary(1, "OpenWrt", { role: "gateway", mode: "managed" })]);
    await screen.findByRole("heading", { name: "Start your Wi-Fi" }, { timeout: 10_000 });
    const ssid = screen.getByLabelText("Network name (SSID)");
    await user.clear(ssid);
    await user.type(ssid, "Maple Street");
    await user.click(screen.getByRole("button", { name: "Back" }));
    await screen.findByRole("heading", { name: "Plan your networks" }, { timeout: 10_000 });
    expect(screen.getByLabelText("Address space")).toHaveValue("192.168.0.0/16");
    const space = screen.getByLabelText("Address space");
    await user.clear(space);
    await user.type(space, "10.0.0.0/16");
    const main = within(screen.getByRole("region", { name: "Main network" }));
    const address = main.getByLabelText("Gateway address");
    await user.clear(address);
    await user.type(address, "10.0.0.1/22");
    await user.click(screen.getByRole("button", { name: "Review" }));
    await screen.findByRole("heading", { name: "Review and apply" }, { timeout: 10_000 });
    const saved = saves();
    expect(saved).toHaveLength(2);
    expect(saved[0]?.config.addressing.ipv4).toBe("10.0.0.0/16");
    expect(saved[0]?.config.networks[0]?.ipv4?.address).toBe("10.0.0.1/22");
    expect(saved[1]?.config.wlans.find((wlan) => wlan.id === "home")?.ssid).toBe("Maple Street");
    expect(screen.getByText("Maple Street on 2.4 GHz and 5 GHz · US")).toBeInTheDocument();
    expect(screen.getByText("10.0.0.0/22, router at 10.0.0.1")).toBeInTheDocument();
  });

  it("lands on a skipped step that refuses to save and shows its errors", async () => {
    secrets = [{ path: "wlans/home/passphrase", set: true }] as SiteView["secrets"];
    const user = userEvent.setup();
    const { ws, history } = await renderSetup("admin", "/setup?step=wifi");
    sendFleet(ws, [summary(1, "OpenWrt", { role: "gateway", mode: "managed" })]);
    await screen.findByRole("heading", { name: "Start your Wi-Fi" }, { timeout: 10_000 });
    // Leave an invalid Wi-Fi draft behind and go back to Networks.
    await user.clear(screen.getByLabelText("Network name (SSID)"));
    await user.click(screen.getByRole("button", { name: "Back" }));
    await screen.findByRole("heading", { name: "Plan your networks" }, { timeout: 10_000 });
    expect(history.get()).toBe("/setup?step=networks");

    // Jumping past the invalid draft refuses the jump and moves to the step that refused.
    await user.click(screen.getByRole("button", { name: "Review" }));
    expect(
      await screen.findByRole("heading", { name: "Start your Wi-Fi" }, { timeout: 10_000 }),
    ).toBeVisible();
    expect(history.get()).toBe("/setup?step=wifi");
    expect(screen.getByText("Enter a name of up to 32 bytes.")).toBeVisible();
    await waitFor(() =>
      expect(screen.getAllByRole("status").map((el) => el.textContent)).toContain("Wi-Fi"),
    );
    expect(saves()).toHaveLength(0);
  });

  it("disables step links while a save is in flight", async () => {
    secrets = [{ path: "wlans/home/passphrase", set: true }] as SiteView["secrets"];
    let release: (() => void) | undefined;
    const savedFetch = globalThis.fetch;
    vi.stubGlobal("fetch", async (url: string, init?: RequestInit) => {
      if (url === "/api/v1/site" && init?.method === "PUT") {
        await new Promise<void>((resolve) => {
          release = resolve;
        });
      }
      return savedFetch(url, init);
    });
    const user = userEvent.setup();
    const { ws } = await renderSetup("admin", "/setup?step=wifi");
    sendFleet(ws, [summary(1, "OpenWrt", { role: "gateway", mode: "managed" })]);
    await screen.findByRole("heading", { name: "Start your Wi-Fi" }, { timeout: 10_000 });
    await user.type(screen.getByLabelText("Network name (SSID)"), "!");
    await user.click(screen.getByRole("button", { name: "Security" }));
    await waitFor(() => expect(screen.getByRole("button", { name: "Security" })).toBeDisabled());
    expect(screen.getByRole("button", { name: "Review" })).toBeDisabled();
    release?.();
    await screen.findByRole("heading", { name: "Secure your networks" }, { timeout: 10_000 });
  });

  it("embeds the pages' cards, whose saves wait for the review, and saves what they hold", async () => {
    const user = userEvent.setup();
    const { ws, history } = await renderSetup("admin", "/setup?step=system");
    sendFleet(ws, [
      summary(1, "OpenWrt", { role: "gateway", mode: "managed" }),
      summary(4, "Garage", { role: "ap", mode: "observe" }),
    ]);
    await screen.findByRole("heading", { name: "Name your site" }, { timeout: 10_000 });
    const card = within(screen.getByRole("region", { name: "Site" }));
    const name = card.getByLabelText("Name");

    // A card's own save is a revision the review applies: no way out to /changes.
    await user.clear(name);
    await user.type(name, "Maple Street");
    await user.click(card.getByRole("button", { name: "Save" }));
    expect(await screen.findByText(/The setup's review applies it/)).toBeInTheDocument();
    expect(screen.queryByRole("link", { name: "Review and apply" })).not.toBeInTheDocument();
    expect(saves().at(-1)?.config.site.name).toBe("Maple Street");

    // What a card holds that it can't save keeps the wizard at the step.
    await user.clear(name);
    await user.click(screen.getByRole("button", { name: "Continue" }));
    expect(await screen.findByText(/A card still holds changes/)).toBeInTheDocument();
    expect(history.get()).toBe("/setup?step=system");
    expect(saves()).toHaveLength(1);

    // Continue saves what a card holds, then moves on.
    await user.type(name, "Elm Road");
    await user.click(screen.getByRole("button", { name: "Continue" }));
    await screen.findByRole("heading", { name: "Add your access points" }, { timeout: 10_000 });
    expect(saves()).toHaveLength(2);
    expect(saves().at(-1)?.config.site.name).toBe("Elm Road");
    await user.click(screen.getByRole("button", { name: "Continue" }));
    await screen.findByRole("heading", { name: "Review and apply" }, { timeout: 10_000 });
    expect(screen.getByText(/^Elm Road · /)).toBeInTheDocument();
    // The review names every node the Apply reaches, and those it leaves alone.
    expect(
      screen.getByText("Garage · Access point · observe mode, not changed"),
    ).toBeInTheDocument();
  });

  it("keeps a System card draft across Back and forward, and saves it before Review", async () => {
    const user = userEvent.setup();
    const { ws } = await renderSetup("admin", "/setup?step=system");
    sendFleet(ws, [summary(1, "OpenWrt", { role: "gateway", mode: "managed" })]);
    await screen.findByRole("heading", { name: "Name your site" }, { timeout: 10_000 });
    const card = within(screen.getByRole("region", { name: "Site" }));
    await user.clear(card.getByLabelText("Name"));
    await user.type(card.getByLabelText("Name"), "Maple Street");
    await user.click(screen.getByRole("button", { name: "Back" }));
    await screen.findByRole("heading", { name: "Choose your services" }, { timeout: 10_000 });

    await user.click(screen.getByRole("button", { name: "System" }));
    await screen.findByRole("heading", { name: "Name your site" }, { timeout: 10_000 });
    const again = within(screen.getByRole("region", { name: "Site" }));
    expect(again.getByLabelText("Name")).toHaveValue("Maple Street");
    await user.click(screen.getByRole("button", { name: "Continue" }));
    await screen.findByRole("heading", { name: "Add your access points" }, { timeout: 10_000 });
    expect(saves().at(-1)?.config.site.name).toBe("Maple Street");

    await user.click(screen.getByRole("button", { name: "Continue" }));
    await screen.findByRole("heading", { name: "Review and apply" }, { timeout: 10_000 });
    expect(screen.getByText(/^Maple Street · /)).toBeInTheDocument();
  });

  it("keeps a Security card draft across Back and forward, and saves it on Continue", async () => {
    secrets = [{ path: "wlans/home/passphrase", set: true }] as SiteView["secrets"];
    const user = userEvent.setup();
    const { ws } = await renderSetup("admin", "/setup?step=security");
    sendFleet(ws, [summary(1, "OpenWrt", { role: "gateway", mode: "managed" })]);
    await screen.findByRole("heading", { name: "Secure your networks" }, { timeout: 10_000 });
    const card = await screen.findByLabelText("UPnP and NAT-PMP", { selector: "section" });
    await user.click(within(card).getByRole("button", { name: "Edit" }));
    await user.click(within(card).getByLabelText("Let clients open ports"));
    expect(within(card).getByLabelText("Let clients open ports")).not.toBeChecked();
    await user.click(screen.getByRole("button", { name: "Back" }));
    await screen.findByRole("heading", { name: "Start your Wi-Fi" }, { timeout: 10_000 });

    await user.click(screen.getByRole("button", { name: "Security" }));
    await screen.findByRole("heading", { name: "Secure your networks" }, { timeout: 10_000 });
    const again = await screen.findByLabelText("UPnP and NAT-PMP", { selector: "section" });
    expect(within(again).getByLabelText("Let clients open ports")).not.toBeChecked();
    expect(within(again).getByRole("button", { name: "Save" })).toBeVisible();
    await user.click(screen.getByRole("button", { name: "Continue" }));
    await screen.findByRole("heading", { name: "Choose your services" }, { timeout: 10_000 });
    expect(saves().at(-1)?.config.firewall.upnp).toEqual({ enabled: false, networks: ["lan"] });
  });

  it("keeps Wi-Fi mesh and radio card drafts across Back and forward, and saves them on Continue", async () => {
    secrets = [{ path: "wlans/home/passphrase", set: true }] as SiteView["secrets"];
    const user = userEvent.setup();
    const { ws } = await renderSetup("admin", "/setup?step=wifi");
    sendFleet(ws, [summary(1, "OpenWrt", { role: "gateway", mode: "managed" })]);
    await screen.findByRole("heading", { name: "Start your Wi-Fi" }, { timeout: 10_000 });
    const mesh = screen.getByRole("region", { name: "Mesh backhaul" });
    const meshId = within(mesh).getByLabelText("Mesh ID");
    await user.clear(meshId);
    await user.type(meshId, "maple-mesh");
    const radios = screen.getByRole("region", { name: "Radios" });
    await user.click(within(radios).getByRole("button", { name: "Edit" }));
    await user.selectOptions(within(radios).getByLabelText("Channel, 2.4 GHz"), "6");

    await user.click(screen.getByRole("button", { name: "Back" }));
    await screen.findByRole("heading", { name: "Plan your networks" }, { timeout: 10_000 });
    await user.click(screen.getByRole("button", { name: "Wi-Fi" }));
    await screen.findByRole("heading", { name: "Start your Wi-Fi" }, { timeout: 10_000 });
    expect(
      within(screen.getByRole("region", { name: "Mesh backhaul" })).getByLabelText("Mesh ID"),
    ).toHaveValue("maple-mesh");
    expect(
      within(screen.getByRole("region", { name: "Radios" })).getByLabelText("Channel, 2.4 GHz"),
    ).toHaveValue("6");

    await user.click(screen.getByRole("button", { name: "Continue" }));
    await screen.findByRole("heading", { name: "Secure your networks" }, { timeout: 10_000 });
    expect(saves().some((save) => save.config.mesh.mesh_id === "maple-mesh")).toBe(true);
    expect(
      saves().some((save) => {
        const band = save.config.radio.bands.find((entry) => entry.band === "2g");
        return band !== undefined && JSON.stringify(band.channel) === JSON.stringify({ fixed: 6 });
      }),
    ).toBe(true);
  });

  it("closes a dialog when browser history hides the step that opened it", async () => {
    const user = userEvent.setup();
    const { history, ws } = await renderSetup("admin", "/setup?step=security");
    sendFleet(ws, [summary(1, "OpenWrt", { role: "gateway", mode: "managed" })]);
    await screen.findByRole("heading", { name: "Secure your networks" }, { timeout: 10_000 });
    history.set({ value: "/setup?step=services" });
    await screen.findByRole("heading", { name: "Choose your services" }, { timeout: 10_000 });
    const ddns = await screen.findByRole("region", { name: "Dynamic DNS" }, { timeout: 10_000 });
    await user.click(within(ddns).getByRole("button", { name: "Add a name" }));
    expect(await screen.findByRole("dialog", { name: "Add a DDNS name" })).toBeInTheDocument();

    history.back();
    await screen.findByRole("heading", { name: "Secure your networks" }, { timeout: 10_000 });
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  });

  it("sets the page title, focuses the first step and announces it", async () => {
    const { ws } = await renderSetup("admin", "/setup?step=wifi");
    sendFleet(ws, [summary(1, "OpenWrt", { role: "gateway", mode: "managed" })]);
    await screen.findByRole("heading", { name: "Start your Wi-Fi" }, { timeout: 10_000 });
    expect(document.title).toBe("Set up your internet router · uniwrt");
    await waitFor(() => expect(document.activeElement).toHaveAttribute("tabindex", "-1"));
    await waitFor(() =>
      expect(screen.getAllByRole("status").map((el) => el.textContent)).toContain("Wi-Fi"),
    );
  });

  it("lists the other WLANs, added with the Wi-Fi page's editor, beside its mesh and bands", async () => {
    const user = userEvent.setup();
    const { ws } = await renderSetup("admin", "/setup?step=wifi");
    sendFleet(ws, [summary(1, "OpenWrt", { role: "gateway", mode: "managed" })]);
    const others = within(await screen.findByRole("region", { name: "Other Wi-Fi networks" }));
    // The router's own WLAN is the form above, not the list.
    expect(others.getByText("No other Wi-Fi networks yet.")).toBeInTheDocument();
    await user.click(others.getByRole("button", { name: "Add a Wi-Fi network" }));
    expect(await screen.findByRole("dialog")).toBeInTheDocument();
    expect(saves()).toHaveLength(0);
  });

  it("links to help and jumps between steps, announcing the new step", async () => {
    const user = userEvent.setup();
    const { ws } = await renderSetup("admin", "/setup?step=wifi");
    sendFleet(ws, [summary(1, "OpenWrt", { role: "gateway", mode: "managed" })]);
    await screen.findByRole("heading", { name: "Start your Wi-Fi" }, { timeout: 10_000 });
    expect(screen.getByRole("link", { name: "Help" })).toHaveAttribute(
      "href",
      "/help/getting-started#set-up-your-internet-router",
    );
    await user.click(screen.getByRole("button", { name: "Networks" }));
    expect(
      await screen.findByRole("heading", { name: "Plan your networks" }, { timeout: 10_000 }),
    ).toBeVisible();
    expect(screen.getAllByRole("status").some((el) => el.textContent?.includes("Networks"))).toBe(
      true,
    );
  });

  it("stays at the router until the gateway is managed", async () => {
    const { ws } = await renderSetup("admin", "/setup?step=review");
    sendFleet(ws, [summary(1, "OpenWrt", { role: "gateway", mode: "observe" })]);
    expect(await screen.findByText("OpenWrt is adopted, in observe mode")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Turn on management" })).toBeEnabled();
    expect(saves()).toHaveLength(0);
  });

  it("announces that it is loading until the fleet and site are ready", async () => {
    const { socket } = openTestSocket();
    const Router = createAppRouter(memoryHistory("/setup"));
    render(() => (
      <QueryClientProvider client={new QueryClient()}>
        <SignedInProviders socket={socket}>
          <Router />
        </SignedInProviders>
      </QueryClientProvider>
    ));
    const status = await screen.findByRole("status");
    expect(status).toHaveTextContent("Loading");
    expect(status.querySelector("[aria-hidden='true']")).not.toBeNull();
  });

  it("waits for fresh site data before seeding the wizard's drafts", async () => {
    const old = siteView(1);
    const client = new QueryClient();
    client.setQueryData(["site", "setup"], old);
    saved = { ...old.config, site: { ...old.config.site, name: "Fresh name" } };
    let release: (() => void) | undefined;
    const baseFetch = globalThis.fetch;
    vi.stubGlobal("fetch", async (url: string, init?: RequestInit) => {
      if (url === "/api/v1/site" && (init?.method ?? "GET") === "GET") {
        await new Promise<void>((resolve) => {
          release = resolve;
        });
      }
      return baseFetch(url, init);
    });
    const { ws } = await renderSetup("admin", "/setup?step=system", client);
    sendFleet(ws, [summary(1, "OpenWrt", { role: "gateway", mode: "managed" })]);
    await new Promise((resolve) => setTimeout(resolve, 30));
    expect(screen.queryByRole("heading", { name: "Name your site" })).toBeNull();
    release?.();
    await screen.findByRole("heading", { name: "Name your site" }, { timeout: 10_000 });
    expect(screen.getByLabelText("Name")).toHaveValue("Fresh name");
  });

  it("keeps the steps and drafts through a failed background site refetch", async () => {
    const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    let fail = false;
    let release: (() => void) | undefined;
    const baseFetch = globalThis.fetch;
    vi.stubGlobal("fetch", async (url: string, init?: RequestInit) => {
      if (fail && url === "/api/v1/site" && (init?.method ?? "GET") === "GET") {
        await new Promise<void>((resolve) => {
          release = resolve;
        });
        return Response.json(
          { title: "Error", detail: "site unavailable" },
          { status: 500, headers: { "content-type": "application/problem+json" } },
        );
      }
      return baseFetch(url, init);
    });
    const user = userEvent.setup();
    const { ws } = await renderSetup("admin", "/setup?step=networks", client);
    sendFleet(ws, [summary(1, "OpenWrt", { role: "gateway", mode: "managed" })]);
    await screen.findByRole("heading", { name: "Plan your networks" }, { timeout: 10_000 });
    const space = screen.getByLabelText("Address space");
    await user.clear(space);
    await user.type(space, "10.0.0.0/16");
    fail = true;
    const pending = client.refetchQueries({ queryKey: ["site", "setup"] });
    await waitFor(() => expect(release).toBeDefined());
    expect(screen.getByRole("heading", { name: "Plan your networks" })).toBeVisible();
    expect(screen.getByLabelText("Address space")).toHaveValue("10.0.0.0/16");
    release?.();
    await pending;
    expect(client.getQueryState(["site", "setup"])?.error).toBeTruthy();
    expect(screen.queryByText("The controller's settings could not be read.")).toBeNull();
    expect(screen.getByRole("heading", { name: "Plan your networks" })).toBeVisible();
    expect(screen.getByLabelText("Address space")).toHaveValue("10.0.0.0/16");
  });

  it("waits for the router's radios before saving Wi-Fi, and retries a failed save", async () => {
    let ready = false;
    let sitePuts = 0;
    const baseFetch = globalThis.fetch;
    vi.stubGlobal("fetch", async (url: string, init?: RequestInit) => {
      if (url === "/api/v1/nodes/1" && (init?.method ?? "GET") === "GET" && !ready) {
        return Response.json(
          { title: "Error", detail: "node busy" },
          { status: 503, headers: { "content-type": "application/problem+json" } },
        );
      }
      if (url === "/api/v1/site" && init?.method === "PUT") {
        sitePuts += 1;
        if (sitePuts === 1) {
          return Response.json(
            { title: "Error", detail: "storage full" },
            { status: 500, headers: { "content-type": "application/problem+json" } },
          );
        }
      }
      return baseFetch(url, init);
    });
    const user = userEvent.setup();
    const { ws, history } = await renderSetup(
      "admin",
      "/setup?step=wifi",
      new QueryClient({ defaultOptions: { queries: { retry: false } } }),
    );
    sendFleet(ws, [summary(1, "OpenWrt", { role: "gateway", mode: "managed" })]);
    expect(await screen.findByText("node busy")).toBeInTheDocument();
    expect(screen.queryByRole("heading", { name: "Start your Wi-Fi" })).toBeNull();
    ready = true;
    await user.click(screen.getByRole("button", { name: "Try again" }));
    await screen.findByRole("heading", { name: "Start your Wi-Fi" }, { timeout: 10_000 });
    await user.clear(screen.getByLabelText("Network name (SSID)"));
    await user.type(screen.getByLabelText("Network name (SSID)"), "Maple");
    await user.type(screen.getByLabelText("Passphrase"), "a long passphrase");
    await user.selectOptions(screen.getByLabelText("Country"), "US");
    await user.click(screen.getByRole("button", { name: "Continue" }));
    expect(await screen.findByText("storage full")).toBeInTheDocument();
    expect(history.get()).toBe("/setup?step=wifi");
    await user.click(screen.getByRole("button", { name: "Continue" }));
    await screen.findByRole("heading", { name: "Secure your networks" }, { timeout: 10_000 });
    expect(
      saves()
        .at(-1)
        ?.config.wlans.find((w) => w.id === "home")?.ssid,
    ).toBe("Maple");
  });

  it("retries turning management on without adopting again after adoption succeeded", async () => {
    let manageCalls = 0;
    const baseFetch = globalThis.fetch;
    vi.stubGlobal("fetch", async (url: string, init?: RequestInit) => {
      if (url === "/api/v1/nodes/1/management" && init?.method === "PUT") {
        manageCalls += 1;
        if (manageCalls === 1) {
          return Response.json(
            { title: "Error", detail: "cannot install guard" },
            { status: 500, headers: { "content-type": "application/problem+json" } },
          );
        }
      }
      return baseFetch(url, init);
    });
    const user = userEvent.setup();
    const { ws } = await renderSetup();
    sendFleet(ws, []);
    expect(await screen.findByText("GL.iNet GL-MT6000")).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Use this router" }));
    await waitFor(() => expect(sent("POST", "/api/v1/adopt")).toBeDefined());
    jobs(ws, adoptJob(11, "192.168.1.1", 9, "done", { state: "succeeded", node: 1 }));
    expect(await screen.findByText("cannot install guard")).toBeInTheDocument();
    expect(manageCalls).toBe(1);
    await user.click(await screen.findByRole("button", { name: "Try again" }));
    await waitFor(() => expect(manageCalls).toBe(2));
    expect(await screen.findByText("Turning on management")).toBeInTheDocument();
    jobs(
      ws,
      adoptJob(12, "192.168.1.1", 0, "failed", {
        state: "failed",
        error: { code: "unreachable", message: "node unreachable" },
      }),
    );
    await user.click(await screen.findByRole("button", { name: "Try again" }));
    await waitFor(() => expect(manageCalls).toBe(3));
    expect(
      calls.filter((call) => call.method === "POST" && call.url === "/api/v1/adopt"),
    ).toHaveLength(1);
  });

  it("marks a checked plan stale when the site head moves or a 409 is refused", async () => {
    let planRevision = 5;
    const baseFetch = globalThis.fetch;
    vi.stubGlobal("fetch", async (url: string, init?: RequestInit) => {
      if (url === "/api/v1/apply/plan") {
        return Response.json({ ...applyPlan(), revision: planRevision });
      }
      if (url === "/api/v1/apply" && init?.method === "POST") {
        return Response.json(
          { title: "Conflict", detail: "stale revision" },
          { status: 409, headers: { "content-type": "application/problem+json" } },
        );
      }
      return baseFetch(url, init);
    });
    const user = userEvent.setup();
    const { ws } = await renderSetup("admin", "/setup?step=review");
    sendFleet(ws, [summary(1, "OpenWrt", { role: "gateway", mode: "managed" })]);
    ws.receive({ type: "config", topic: "config", head: revisionMeta(5), applied: [] } as never);
    await screen.findByRole("heading", { name: "Review and apply" }, { timeout: 10_000 });
    await user.click(screen.getByRole("button", { name: "Check with the router" }));
    const apply = await screen.findByRole("button", { name: "Apply" });
    apply.focus();
    ws.receive({ type: "config", topic: "config", head: revisionMeta(6), applied: [] } as never);
    const stale = () =>
      screen.getByText("The site changed since this plan was checked").closest('[role="alert"]');
    await waitFor(() => expect(stale()).not.toBeNull());
    expect(stale()).toHaveTextContent("Check the latest revision with the router again");
    // The focused Apply stays in place, disabled, and Check again is offered beside it.
    expect(screen.getByRole("button", { name: "Apply" })).toBe(apply);
    expect(apply).toBeDisabled();
    expect(screen.getByRole("button", { name: "Check again" })).toBeEnabled();
    planRevision = 6;
    await user.click(screen.getByRole("button", { name: "Check again" }));
    const next = await screen.findByRole("button", { name: "Apply" });
    await waitFor(() => expect(next).toBeEnabled());
    expect(screen.queryByText("The site changed since this plan was checked")).toBeNull();
    await user.click(next);
    expect(await screen.findByText("stale revision")).toBeVisible();
    await waitFor(() => expect(stale()).not.toBeNull());
    expect(screen.getByRole("button", { name: "Apply" })).toBeDisabled();
    expect(screen.getByRole("button", { name: "Check again" })).toBeEnabled();
  });

  it("shows the retry card when the site fails its first load", async () => {
    let fail = true;
    const baseFetch = globalThis.fetch;
    vi.stubGlobal("fetch", async (url: string, init?: RequestInit) => {
      if (fail && url === "/api/v1/site" && (init?.method ?? "GET") === "GET") {
        return Response.json(
          { title: "Internal Server Error", detail: "site unavailable" },
          { status: 500, headers: { "content-type": "application/problem+json" } },
        );
      }
      return baseFetch(url, init);
    });
    const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    const { ws } = await renderSetup("admin", "/setup", client);
    sendFleet(ws, []);
    expect(
      await screen.findByText("The controller's settings could not be read."),
    ).toBeInTheDocument();
    fail = false;
    await userEvent.setup().click(screen.getByRole("button", { name: "Try again" }));
    expect(await screen.findByText("GL.iNet GL-MT6000")).toBeInTheDocument();
  });

  it("is for admins", async () => {
    await renderSetup("viewer");
    expect(screen.getByText("Only admins set up the router.")).toBeInTheDocument();
    expect(sent("GET", "/api/v1/bootstrap/gateway")).toBeUndefined();
  });
});
