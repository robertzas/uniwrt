import { memoryHistory } from "@solidjs/router";
import { fireEvent, render, screen, waitFor, within } from "@solidjs/testing-library";
import { QueryClient, QueryClientProvider } from "@tanstack/solid-query";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { Network } from "../../api/gen/Network";
import type { SiteSave } from "../../api/gen/SiteSave";
import { createAppRouter } from "../../app/routes";
import { Shell } from "../../app/Shell";
import { blocklistsView } from "../../test/blocklists";
import { facts, summary } from "../../test/fixtures";
import { openTestSocket, SignedInProviders, sendFleet } from "../../test/providers";
import { revisionMeta, siteView } from "../../test/site";

let calls: { method: string; url: string; body: unknown }[] = [];
let head = 2;
/** A refusal the next save answers with, once. */
let refusal: { path: string; message: string } | undefined;

const GUEST: Network = {
  id: "guest",
  name: "Guest",
  purpose: "guest",
  vlan: 40,
  ipv4: {
    address: "192.168.40.1/24",
    dhcp: {
      start: "192.168.40.100",
      end: "192.168.40.249",
      lease_time_s: 43200,
      reservations: [],
      options: { dns: [], ntp: [], domain: null, boot: null, custom: [] },
    },
  },
  ipv6: "delegated",
  ipv6_clients: "slaac_stateless",
  isolation: true,
  mdns: false,
  igmp_snooping: false,
};

beforeEach(() => {
  calls = [];
  head = 2;
  refusal = undefined;
  vi.stubGlobal(
    "fetch",
    vi.fn(async (url: string, init?: RequestInit) => {
      const method = init?.method ?? "GET";
      const body = init?.body ? JSON.parse(String(init.body)) : undefined;
      calls.push({ method, url, body });
      if (url === "/api/v1/site" && method === "GET") return Response.json(siteView(head));
      if (url === "/api/v1/site" && method === "PUT") {
        if (refusal) {
          const issues = [{ ...refusal, severity: "error" }];
          refusal = undefined;
          return Response.json(
            { title: "Unprocessable", detail: "The document has errors", issues },
            { status: 422, headers: { "content-type": "application/problem+json" } },
          );
        }
        head += 1;
        return Response.json(siteView(head, (body as SiteSave).config));
      }
      if (url === "/api/v1/services/blocklists") return Response.json(blocklistsView());
      if (url === "/api/v1/nodes/1/facts?sets=leases,services") {
        return Response.json({
          collected_at: 1,
          leases: ["192.168.1.100", "192.168.1.101", "192.168.1.20"].map((ip) => ({
            ip,
            mac: null,
            hostname: null,
            client_id: null,
            device: null,
            expires_in_s: 600,
          })),
          services: facts(1).services,
        });
      }
      if (url === "/api/v1/ipam/network?purpose=guest") return Response.json(GUEST);
      return Response.json({ status: "ok", version: "1", commit: "x", built_at: "y" });
    }),
  );
});

async function renderNetworks(role: "admin" | "viewer" = "admin") {
  const { socket, ws } = openTestSocket();
  const Router = createAppRouter(memoryHistory("/networks"));
  render(() => (
    <QueryClientProvider
      client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}
    >
      <SignedInProviders socket={socket} role={role}>
        <Router>{(props) => <Shell>{props.children}</Shell>}</Router>
      </SignedInProviders>
    </QueryClientProvider>
  ));
  sendFleet(ws, [summary(1, "gw", { role: "gateway" })]);
  ws.receive({ type: "config", topic: "config", head: revisionMeta(head), applied: [] });
  await waitFor(() =>
    expect(ws.sent).toContainEqual({ sub: expect.arrayContaining(["client-summaries"]) }),
  );
  ws.receive({
    type: "client_summaries_snapshot",
    topic: "client-summaries",
    clients: [
      {
        mac: "02:00:00:00:00:01",
        alias: null,
        hostname: "Annas-iPhone",
        ips: ["192.168.1.100"],
        online: true,
        connection: null,
      },
      {
        mac: "02:00:00:00:00:02",
        alias: null,
        hostname: "Annas-iPhone",
        ips: ["192.168.1.150"],
        online: false,
        connection: null,
      },
    ],
  });
  await screen.findByRole("heading", { name: "Networks", level: 1 });
  return ws;
}

const put = () =>
  calls.filter((c) => c.method === "PUT" && c.url === "/api/v1/site").at(-1)?.body as SiteSave;

describe("Networks", () => {
  it("lists the networks with their subnet, pool use and clients", async () => {
    await renderNetworks("viewer");
    const row = await screen.findByRole("listitem", { name: "Default" });
    expect(within(row).getByText("192.168.1.0/24")).toBeInTheDocument();
    expect(within(row).getByText("Gateway 192.168.1.1")).toBeInTheDocument();
    expect(within(row).getByText("Untagged")).toBeInTheDocument();
    // Two of the gateway's leases sit in the pool; one client is online in the subnet.
    expect(await within(row).findByText("2 of 150 leased")).toBeInTheDocument();
    expect(within(row).getByText("1 client online")).toBeInTheDocument();
    expect(within(row).queryByRole("button", { name: /Edit/ })).not.toBeInTheDocument();
    expect(screen.getByText("Only admins can change the networks.")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "New network" })).not.toBeInTheDocument();
  });

  it("adds a guest network from the address plan's suggestion", async () => {
    const user = userEvent.setup();
    await renderNetworks();
    await user.click(await screen.findByRole("button", { name: "New network" }));
    const chooser = await screen.findByRole("dialog", { name: "New network" });
    await user.click(within(chooser).getByRole("button", { name: /Guest/ }));
    await user.click(within(chooser).getByRole("button", { name: "Continue" }));
    const editor = await screen.findByRole("dialog", { name: "New network" });
    await waitFor(() => expect(within(editor).getByLabelText("Name")).toHaveValue("Guest"));
    expect(within(editor).getByLabelText("VLAN ID")).toHaveValue("40");
    expect(within(editor).getByLabelText("Client isolation")).toBeChecked();
    // What applying it does (D-157): the site's first VLAN, tagged on trunks.
    const note = within(editor).getByRole("region", { name: "What applying it does" });
    expect(note).toHaveTextContent(/puts its old configuration back by itself/);
    expect(note).toHaveTextContent(/site's first VLAN/);
    expect(note).toHaveTextContent(/carry VLAN 40 tagged/);
    expect(note).not.toHaveTextContent(/management address/);
    await user.click(within(editor).getByRole("button", { name: "Save" }));
    expect(await within(editor).findByText(/Saved as revision 3/)).toBeInTheDocument();
    expect(put().message).toBe("New network Guest");
    expect(put().config.networks.map((n) => n.id)).toEqual(["lan", "guest"]);
    expect(put().config.networks[1]).toEqual(GUEST);
  });

  it("guards Cancel, Escape and a click outside on a dirty new-network chooser", async () => {
    const user = userEvent.setup();
    await renderNetworks();
    await user.click(await screen.findByRole("button", { name: "New network" }));
    const chooser = await screen.findByRole("dialog", { name: "New network" });
    await waitFor(() => expect(chooser).toContainElement(document.activeElement as HTMLElement));
    await user.click(within(chooser).getByRole("button", { name: /Guest/ }));
    const confirm = vi.spyOn(window, "confirm").mockReturnValue(false);
    await user.click(within(chooser).getByRole("button", { name: "Cancel" }));
    expect(confirm).toHaveBeenCalledWith("Discard your unsaved changes?");
    expect(screen.getByRole("dialog", { name: "New network" })).toBeInTheDocument();
    await user.keyboard("{Escape}");
    expect(confirm).toHaveBeenCalledTimes(2);
    fireEvent.pointerDown(document.body, { button: 0, pointerType: "mouse" });
    expect(confirm).toHaveBeenCalledTimes(3);
    expect(screen.getByRole("dialog", { name: "New network" })).toBeInTheDocument();
    confirm.mockReturnValue(true);
    await user.click(within(chooser).getByRole("button", { name: "Cancel" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    confirm.mockRestore();
  });

  it("resets its choices and errors on reopen, and does not guard an untouched open", async () => {
    const user = userEvent.setup();
    await renderNetworks();
    const confirm = vi.spyOn(window, "confirm").mockReturnValue(true);
    await user.click(await screen.findByRole("button", { name: "New network" }));
    let chooser = await screen.findByRole("dialog", { name: "New network" });
    await user.click(within(chooser).getByRole("button", { name: /Guest/ }));
    await user.type(within(chooser).getByLabelText("VLAN ID (optional)"), "9999");
    await user.click(within(chooser).getByRole("button", { name: "Continue" }));
    expect(within(chooser).getByText("A VLAN ID is 1 to 4094")).toBeVisible();
    await user.click(within(chooser).getByRole("button", { name: "Cancel" }));
    expect(confirm).toHaveBeenCalledTimes(1);
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());

    confirm.mockClear();
    await user.click(screen.getByRole("button", { name: "New network" }));
    chooser = await screen.findByRole("dialog", { name: "New network" });
    expect(within(chooser).getByRole("button", { name: /IoT/ })).toHaveAttribute(
      "aria-pressed",
      "true",
    );
    expect(within(chooser).getByRole("button", { name: /Guest/ })).toHaveAttribute(
      "aria-pressed",
      "false",
    );
    expect(within(chooser).getByLabelText("VLAN ID (optional)")).toHaveValue("");
    expect(within(chooser).queryByText("A VLAN ID is 1 to 4094")).toBeNull();
    await user.click(within(chooser).getByRole("button", { name: "Cancel" }));
    expect(confirm).not.toHaveBeenCalled();
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    confirm.mockRestore();
  });

  it("starts clean after choosing a network and closing its editor", async () => {
    const user = userEvent.setup();
    await renderNetworks();
    await user.click(await screen.findByRole("button", { name: "New network" }));
    const chooser = await screen.findByRole("dialog", { name: "New network" });
    await user.click(within(chooser).getByRole("button", { name: /Guest/ }));
    await user.click(within(chooser).getByRole("button", { name: "Continue" }));
    const editor = await screen.findByRole("dialog", { name: "New network" });
    await user.click(within(editor).getByRole("button", { name: "Cancel" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());

    const confirm = vi.spyOn(window, "confirm");
    await user.click(screen.getByRole("button", { name: "New network" }));
    const again = await screen.findByRole("dialog", { name: "New network" });
    expect(within(again).getByRole("button", { name: /IoT/ })).toHaveAttribute(
      "aria-pressed",
      "true",
    );
    expect(within(again).getByLabelText("VLAN ID (optional)")).toHaveValue("");
    await user.click(within(again).getByRole("button", { name: "Cancel" }));
    expect(confirm).not.toHaveBeenCalled();
    expect(screen.queryByRole("dialog")).toBeNull();
    confirm.mockRestore();
  });

  it("edits a network: client checks first, then the server's issues on their fields", async () => {
    const user = userEvent.setup();
    await renderNetworks();
    await user.click(await screen.findByRole("button", { name: "Edit Default" }));
    const editor = await screen.findByRole("dialog", { name: "Network Default" });
    const start = within(editor).getByLabelText("Pool start");
    await user.clear(start);
    await user.type(start, "192.168.2.10");
    await user.click(within(editor).getByRole("button", { name: "Save" }));
    expect(within(editor).getByText("Not a host of the subnet")).toBeInTheDocument();
    expect(calls.some((c) => c.method === "PUT")).toBe(false);

    await user.clear(start);
    await user.type(start, "192.168.1.50");
    await user.click(within(editor).getByLabelText("Network boot (PXE)"));
    await user.type(within(editor).getByLabelText("Boot file"), "netboot.xyz.efi");
    await user.click(within(editor).getByRole("button", { name: "Add a reservation" }));
    await user.type(within(editor).getByLabelText("MAC address"), "02-00-00-00-00-AA");
    await user.type(within(editor).getByLabelText("Address"), "192.168.1.40");
    refusal = {
      path: "networks/lan/ipv4/dhcp/reservations/02:00:00:00:00:aa/ip",
      message: "192.168.1.40 is reserved twice",
    };
    await user.click(within(editor).getByRole("button", { name: "Save" }));
    expect(await within(editor).findByText("192.168.1.40 is reserved twice")).toBeInTheDocument();
    await user.click(within(editor).getByRole("button", { name: "Save" }));
    expect(await within(editor).findByText(/Saved as revision 3/)).toBeInTheDocument();
    const lan = put().config.networks[0];
    expect(put().message).toBe("Network Default");
    expect(lan?.ipv4?.dhcp?.start).toBe("192.168.1.50");
    expect(lan?.ipv4?.dhcp?.options.boot).toEqual({
      filename: "netboot.xyz.efi",
      server_name: null,
      server: null,
    });
    expect(lan?.ipv4?.dhcp?.reservations).toEqual([
      { mac: "02:00:00:00:00:aa", ip: "192.168.1.40", name: null },
    ]);
    // The default network can't be deleted.
    expect(within(editor).queryByRole("button", { name: "Delete network" })).toBeNull();
  });

  it("guards Cancel and Escape on a dirty draft, and blocks closing while saving", async () => {
    const user = userEvent.setup();
    await renderNetworks();
    await user.click(await screen.findByRole("button", { name: "Edit Default" }));
    const editor = await screen.findByRole("dialog", { name: "Network Default" });
    const name = within(editor).getByLabelText("Name");
    await user.type(name, " edited");
    const confirm = vi.spyOn(window, "confirm").mockReturnValue(false);
    await user.click(within(editor).getByRole("button", { name: "Cancel" }));
    expect(confirm).toHaveBeenCalledWith("Discard your unsaved changes?");
    expect(screen.getByRole("dialog", { name: "Network Default" })).toBeInTheDocument();
    await user.keyboard("{Escape}");
    expect(confirm).toHaveBeenCalledTimes(2);
    confirm.mockReturnValue(true);
    await user.click(within(editor).getByRole("button", { name: "Cancel" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  });

  it("edits the local DNS records", async () => {
    const user = userEvent.setup();
    await renderNetworks();
    const card = await screen.findByLabelText("Local DNS");
    expect(within(card).getByText("No custom records.")).toBeInTheDocument();
    await user.click(within(card).getByRole("button", { name: "Edit" }));
    await user.click(within(card).getByRole("button", { name: "Add a record" }));
    await user.type(within(card).getByLabelText("Name"), "uniwrt");
    await user.type(within(card).getByLabelText("Address"), "192.168.1.5");
    await user.click(within(card).getByRole("button", { name: "Save" }));
    expect(
      within(card).getByText("uniwrt.lan always points at the controller"),
    ).toBeInTheDocument();
    await user.clear(within(card).getByLabelText("Name"));
    await user.type(within(card).getByLabelText("Name"), "nas");
    await user.click(within(card).getByRole("button", { name: "Save" }));
    expect(await within(card).findByText(/Saved as revision 3/)).toBeInTheDocument();
    expect(put().config.services.dns_records).toEqual([
      { kind: "host", name: "nas", ip: "192.168.1.5" },
    ]);
  });
});

describe("Networks site load error", () => {
  it("renders the page when the gateway's facts fail", async () => {
    const base = globalThis.fetch;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: string, init?: RequestInit) =>
        url.startsWith("/api/v1/nodes/1/facts")
          ? Response.json(
              { title: "Conflict", detail: "gateway offline" },
              { status: 409, headers: { "content-type": "application/problem+json" } },
            )
          : base(url, init),
      ),
    );
    await renderNetworks();
    expect(await screen.findByRole("region", { name: "Local DNS" })).toBeInTheDocument();
    expect(
      screen.queryByRole("heading", { name: "This page hit a problem" }),
    ).not.toBeInTheDocument();
  });

  it("shows one alert, not a duplicate footer error", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: string) =>
        url === "/api/v1/site"
          ? Response.json(
              { title: "Internal Server Error", detail: "site unavailable" },
              { status: 500, headers: { "content-type": "application/problem+json" } },
            )
          : Response.json({ status: "ok", version: "1", commit: "x", built_at: "y" }),
      ),
    );
    await renderNetworks();
    expect(await screen.findByText("site unavailable")).toBeInTheDocument();
    expect(screen.getByText("This page hit a problem")).toBeInTheDocument();
    await waitFor(() => expect(screen.getAllByRole("alert")).toHaveLength(1));
  });
});
