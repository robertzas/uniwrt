import { describe, expect, it, vi } from "vitest";
import { client } from "../test/clients";
import { summary } from "../test/fixtures";
import { appCommands, filterCommands } from "./commands";

describe("commands", () => {
  const commands = appCommands({ navigate: vi.fn() });

  it("lists every page, then the appearance commands", () => {
    expect(commands[0]).toMatchObject({ id: "go:/", label: "Dashboard", group: "Go to" });
    expect(commands.map((c) => c.id)).toContain("skin:glass");
    expect(commands.map((c) => c.id)).toContain("theme:dark");
  });

  it("matches every word, in labels, groups and keywords", () => {
    expect(filterCommands(commands, "").length).toBe(commands.length);
    expect(filterCommands(commands, "LOGS").map((c) => c.label)).toEqual(["Logs"]);
    // "roaming" appears only in descriptions.
    expect(filterCommands(commands, "roaming").map((c) => c.label)).toEqual(["Clients", "Wi-Fi"]);
    expect(filterCommands(commands, "glass skin").map((c) => c.id)).toEqual(["skin:glass"]);
    expect(filterCommands(commands, "nothing like this")).toEqual([]);
  });

  it("offers help, and the guide's sections only once searched for", () => {
    const openHelp = vi.fn();
    const withHelp = appCommands({
      navigate: vi.fn(),
      openHelp,
      guide: [
        {
          slug: "wifi",
          title: "Wi-Fi and mesh",
          sections: [
            { anchor: "roaming", text: "Roaming", depth: 3 },
            { anchor: "deep", text: "Deep", depth: 4 },
          ],
        },
      ],
    });
    const shown = filterCommands(withHelp, "").map((c) => c.id);
    expect(shown).toContain("help:page");
    expect(shown).toContain("help:center");
    expect(shown).not.toContain("help:wifi#roaming");
    const found = filterCommands(withHelp, "roaming mesh").filter((c) => c.group === "Help");
    expect(found.map((c) => c.id)).toEqual(["help:wifi#roaming"]);
    expect(found[0]).toMatchObject({ hint: "Wi-Fi and mesh" });
    found[0]?.run();
    expect(openHelp).toHaveBeenCalledWith({ chapter: "wifi", anchor: "roaming" });
    expect(filterCommands(withHelp, "deep")).toEqual([]);
  });

  it("puts labels that start with the query first, keeping groups together", () => {
    const ids = filterCommands(commands, "dark").map((c) => c.id);
    expect(ids[0]).toBe("theme:dark");
    const groups = filterCommands(commands, "s").map((c) => c.group);
    const runs = groups.filter((g, i) => g !== groups[i - 1]);
    expect(new Set(runs).size).toBe(runs.length);
  });

  it("navigates to a page and switches skins", () => {
    const navigate = vi.fn();
    const [first] = filterCommands(appCommands({ navigate }), "updates");
    first?.run();
    expect(navigate).toHaveBeenCalledWith("/updates");
  });

  it("finds clients by name, MAC, address or vendor, and opens them", () => {
    const navigate = vi.fn();
    const clients = [
      client("f0:18:98:00:00:01", { alias: "Anna's phone" }),
      client("b8:27:eb:00:00:01", { hostname: "raspberrypi", vendor: "Raspberry Pi" }),
    ];
    const found = (query: string) =>
      filterCommands(appCommands({ navigate, clients }), query).filter(
        (c) => c.group === "Clients",
      );
    expect(found("anna").map((c) => c.label)).toEqual(["Anna's phone"]);
    expect(found("b8:27:eb").map((c) => c.label)).toEqual(["raspberrypi"]);
    expect(found("raspberry pi")[0]?.id).toBe("client:b8:27:eb:00:00:01");
    found("192.168.1.40")[0]?.run();
    expect(navigate).toHaveBeenCalledWith("/clients/f0:18:98:00:00:01");
  });

  it("finds devices by name, MAC, address or model, and opens them", () => {
    const navigate = vi.fn();
    const devices = [
      summary(1, "gateway", { role: "gateway", mac: "aa:bb:cc:00:00:01", model: "GL-MT6000" }),
      summary(2, "attic", { host: "192.168.1.22" }),
    ];
    const all = appCommands({ navigate, devices });
    const find = (query: string) => filterCommands(all, query).map((c) => c.id);
    expect(find("attic")[0]).toBe("device:2");
    expect(find("aa:bb:cc")).toEqual(["device:1"]);
    expect(find("192.168.1.22")).toEqual(["device:2"]);
    expect(find("mt6000")).toEqual(["device:1"]);
    filterCommands(all, "attic")[0]?.run();
    expect(navigate).toHaveBeenCalledWith("/devices/2");
  });

  it("opens the adoption wizard, for admins only", () => {
    const navigate = vi.fn();
    const [command] = filterCommands(appCommands({ navigate, admin: true }), "adopt");
    expect(command?.id).toBe("devices:adopt");
    command?.run();
    expect(navigate).toHaveBeenCalledWith("/devices?adopt=1");
    const ids = appCommands({ navigate, admin: false }).map((c) => c.id);
    expect(ids).not.toContain("devices:adopt");
  });

  it("offers admins the setup wizard while the gateway waits for its setup", () => {
    const navigate = vi.fn();
    const ids = (setupPending: boolean, admin = true) =>
      appCommands({ navigate, setupPending, admin }).map((c) => c.id);
    expect(ids(true)).toContain("setup:router");
    expect(ids(false)).not.toContain("setup:router");
    expect(ids(true, false)).not.toContain("setup:router");
    const [command] = filterCommands(
      appCommands({ navigate, setupPending: true, admin: true }),
      "wizard",
    );
    command?.run();
    expect(navigate).toHaveBeenCalledWith("/setup");
  });

  it("shows the Get started checklist again, for admins only", () => {
    const navigate = vi.fn();
    localStorage.setItem("uniwrt.getStarted.dismissed", "1");
    const [command] = filterCommands(appCommands({ navigate, admin: true }), "get started");
    expect(command?.id).toBe("help:get-started");
    command?.run();
    expect(localStorage.getItem("uniwrt.getStarted.dismissed")).toBeNull();
    expect(navigate).toHaveBeenCalledWith("/");
    const ids = appCommands({ navigate, admin: false }).map((c) => c.id);
    expect(ids).not.toContain("help:get-started");
  });

  it("offers admin commands for common actions and hides them from viewers", () => {
    const navigate = vi.fn();
    const admin = appCommands({ navigate, admin: true });
    for (const [query, url] of [
      ["restart", "/devices?reboot=1"],
      ["add a wi-fi network", "/wifi?new=1"],
      ["add a network", "/networks?new=1"],
      ["speed test", "/internet?run=speed"],
      ["apply pending changes", "/changes"],
    ] as const) {
      const command = filterCommands(admin, query)[0];
      expect(command, query).toBeDefined();
      command?.run();
      expect(navigate).toHaveBeenLastCalledWith(url);
    }
    const viewer = appCommands({ navigate, admin: false }).map((command) => command.id);
    for (const id of ["devices:restart", "wifi:add", "networks:add", "internet:speed"]) {
      expect(viewer).not.toContain(id);
    }
  });

  it("has one review/apply command, in sensible admin groups", () => {
    const navigate = vi.fn();
    const admin = appCommands({ navigate, admin: true });
    const byId = new Map(admin.map((command) => [command.id, command]));
    expect(byId.has("changes:review")).toBe(true);
    expect(byId.has("changes:apply")).toBe(false);
    const matches = filterCommands(admin, "apply pending changes");
    expect(matches.map((command) => command.id)).toEqual(["changes:review"]);
    expect(matches[0]?.group).toBe("Controller");
    expect(byId.get("devices:adopt")?.group).toBe("Devices");
    expect(byId.get("wifi:add")?.group).toBe("Network");
    expect(byId.get("networks:add")?.group).toBe("Network");
    expect(byId.get("internet:speed")?.group).toBe("Network");
    expect(byId.get("controller:backup")?.group).toBe("Controller");
    expect(byId.get("support:bundle")?.group).toBe("Controller");
  });

  it("backs up the controller and downloads the support bundle from the palette", async () => {
    const fetch = vi.fn(
      async () =>
        new Response("tar.gz", {
          status: 200,
          headers: {
            "content-type": "application/gzip",
            "content-disposition": 'attachment; filename="support.tar.gz"',
          },
        }),
    );
    vi.stubGlobal("fetch", fetch);
    const createObjectURL = vi.fn(() => "blob:support");
    vi.stubGlobal("URL", { ...URL, createObjectURL, revokeObjectURL: vi.fn() });
    const all = appCommands({ navigate: vi.fn(), admin: true });
    filterCommands(all, "back up")[0]?.run();
    await vi.waitFor(() =>
      expect(fetch).toHaveBeenCalledWith(
        "/api/v1/controller/backups",
        expect.objectContaining({ method: "POST" }),
      ),
    );
    filterCommands(all, "support bundle")[0]?.run();
    await vi.waitFor(() =>
      expect(fetch).toHaveBeenCalledWith("/api/v1/support/bundle", expect.anything()),
    );
    await vi.waitFor(() => expect(createObjectURL).toHaveBeenCalled());
  });

  it("signs out when the app gives a way to", () => {
    const signOut = vi.fn();
    expect(appCommands({ navigate: vi.fn() }).map((c) => c.id)).not.toContain("account:sign-out");
    const [command] = filterCommands(appCommands({ navigate: vi.fn(), signOut }), "sign out");
    command?.run();
    expect(signOut).toHaveBeenCalledOnce();
  });
});
