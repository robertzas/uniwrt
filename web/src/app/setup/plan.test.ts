import { describe, expect, it } from "vitest";
import { DEFAULT_WAN } from "../../test/presets";
import { siteConfig } from "../../test/site";
import {
  CORE_PACKAGES,
  checkNetworks,
  checkWifi,
  defaultPool,
  mainOf,
  moves,
  type NetworksDraft,
  networksDraftOf,
  renumbers,
  routerOf,
  type WifiDraft,
  wifiDraftOf,
  wifiSecrets,
  withGateway,
  withMain,
  withNetworks,
  withSpace,
  withWan,
  withWifi,
  wlanBands,
} from "./plan";

const WIFI: WifiDraft = {
  enabled: true,
  ssid: "Maple Street",
  passphrase: "a long passphrase",
  country: "US",
};

describe("the networks step", () => {
  const draft = (): NetworksDraft => networksDraftOf(siteConfig());

  it("starts from the site's space and its main network, its pool following the address", () => {
    expect(draft()).toMatchObject({
      space: "192.168.0.0/16",
      anchor: "192.168.0.0/16",
      main: { id: "lan", address: "192.168.1.1/24", start: "192.168.1.100" },
      autoPool: true,
    });
  });

  it("offers a pool for any prefix from /16 to /30, never across the router", () => {
    expect(defaultPool("10.0.0.1/24")).toEqual({ start: "10.0.0.100", end: "10.0.0.249" });
    expect(defaultPool("10.0.0.1/22")).toEqual({ start: "10.0.0.100", end: "10.0.3.249" });
    expect(defaultPool("10.0.0.1/16")).toEqual({ start: "10.0.0.100", end: "10.0.255.249" });
    expect(defaultPool("10.0.0.150/24")).toEqual({ start: "10.0.0.151", end: "10.0.0.249" });
    expect(defaultPool("10.0.0.240/24")).toEqual({ start: "10.0.0.100", end: "10.0.0.239" });
    expect(defaultPool("10.0.0.1/27")).toEqual({ start: "10.0.0.16", end: "10.0.0.30" });
    expect(defaultPool("10.0.0.20/27")).toEqual({ start: "10.0.0.1", end: "10.0.0.15" });
    expect(defaultPool("10.0.0.1/30")).toEqual({ start: "10.0.0.2", end: "10.0.0.2" });
    expect(defaultPool("10.0.0.1/15")).toBeUndefined();
    expect(defaultPool("10.0.0.0/24")).toBeUndefined();
  });

  it("moves the pool with the address until the pool is edited", () => {
    const wider = withMain(draft(), { address: "192.168.0.1/22" });
    expect(wider.main).toMatchObject({ start: "192.168.0.100", end: "192.168.3.249" });
    const own = withMain(wider, { start: "192.168.2.1" });
    expect(own.autoPool).toBe(false);
    expect(withMain(own, { address: "192.168.0.1/24" }).main.start).toBe("192.168.2.1");
  });

  it("moves the main network along with the space", () => {
    const moved = withSpace(draft(), "10.0.0.0/16");
    expect(moved).toMatchObject({
      space: "10.0.0.0/16",
      anchor: "10.0.0.0/16",
      main: { address: "10.0.1.1/24", start: "10.0.1.100", end: "10.0.1.249" },
    });
    // Typing through a space that doesn't check out moves nothing; a wider one keeps it.
    expect(withSpace(draft(), "10.0.0.0/").main.address).toBe("192.168.1.1/24");
    expect(withSpace(draft(), "192.168.0.0/8").main.address).toBe("192.168.1.1/24");
    // A pool of its own moves by the same offset.
    const own = withMain(draft(), { start: "192.168.1.20" });
    expect(withSpace(own, "172.16.0.0/16").main).toMatchObject({
      address: "172.16.1.1/24",
      start: "172.16.1.20",
      end: "172.16.1.249",
    });
  });

  it("checks the space, the prefix and the editor's fields", () => {
    const config = siteConfig();
    const ok = checkNetworks(draft(), config);
    expect(ok.errors).toEqual({});
    expect(ok.network?.ipv4?.address).toBe("192.168.1.1/24");
    const on = (next: Partial<NetworksDraft>) => checkNetworks({ ...draft(), ...next }, config);
    expect(on({ space: "10.0.0.0" }).errors.space).toMatch(/CIDR/);
    expect(on({ space: "10.0.0.0/28" }).errors.space).toMatch(/\/8 and \/24/);
    expect(on({ space: "8.8.0.0/16" }).errors.space).toMatch(/private/);
    const main = (address: string) =>
      checkNetworks(withMain(draft(), { address }), config).errors.address;
    expect(main("192.168.1.1/15")).toMatch(/\/16 and \/30/);
    expect(main("192.168.1.1/31")).toMatch(/.+/);
    expect(main("10.0.0.1/24")).toMatch(/inside the address space 192.168.0.0\/16/);
    expect(main("192.168.0.1/30")).toBeUndefined();
    expect(checkNetworks(withMain(draft(), { start: "192.168.1.1" }), config).errors.start).toMatch(
      /.+/,
    );
    expect(checkNetworks(withMain(draft(), { name: "" }), config).network).toBeUndefined();
  });

  it("knows when the router moves, and when its network is renumbered", () => {
    expect(moves("192.168.1.1", "10.0.0.1/24")).toBe(true);
    expect(moves("10.0.0.5", "10.0.0.1/24")).toBe(true);
    expect(moves("10.0.0.1", "10.0.0.1/24")).toBe(false);
    expect(moves("router.lan", "10.0.0.1/24")).toBe(true);
    expect(renumbers("10.0.0.5", "10.0.0.1/24")).toBe(false);
    expect(renumbers("192.168.1.1", "10.0.0.1/24")).toBe(true);
    expect(routerOf("10.0.4.1/22")).toEqual({ router: "10.0.4.1", subnet: "10.0.4.0/22" });
  });
});

describe("the first Wi-Fi network", () => {
  it("needs a name, a passphrase and a country, unless it is left out", () => {
    expect(checkWifi(WIFI)).toEqual({});
    expect(
      Object.keys(checkWifi({ ...WIFI, ssid: " ", passphrase: "short", country: "" })),
    ).toEqual(["ssid", "passphrase", "country"]);
    expect(checkWifi({ ...WIFI, ssid: "é".repeat(17) }).ssid).toBeDefined();
    expect(checkWifi({ ...WIFI, country: "XX" }).country).toBeDefined();
    expect(checkWifi({ enabled: false, ssid: "", passphrase: "", country: "" })).toEqual({});
    // A passphrase in the vault already is kept by an empty field.
    expect(checkWifi({ ...WIFI, passphrase: "" }, true)).toEqual({});
    expect(checkWifi({ ...WIFI, passphrase: "short" }, true).passphrase).toBeDefined();
    // The server's rule: printable ASCII, counted in characters, or a 64-digit hex key.
    expect(checkWifi({ ...WIFI, passphrase: "\n".repeat(8) }).passphrase).toBeDefined();
    expect(checkWifi({ ...WIFI, passphrase: "😀😀😀😀abcd" }).passphrase).toBeDefined();
    expect(checkWifi({ ...WIFI, passphrase: "a1".repeat(32) })).toEqual({});
  });

  it("resumes from the WLAN the wizard saved", () => {
    const base = siteConfig();
    const home = base.wlans.find((w) => w.id === "home");
    expect(wifiDraftOf(base, "DE")).toEqual({
      enabled: true,
      ssid: home?.ssid,
      passphrase: "",
      country: base.site.country ?? "DE",
    });
    const other = { ...base, wlans: base.wlans.map((w) => ({ ...w, id: "own" })) };
    expect(wifiDraftOf(other, undefined).enabled).toBe(false);
    expect(wifiDraftOf({ ...base, wlans: [] }, undefined).enabled).toBe(true);
  });

  it("goes on 2.4 and 5 GHz only", () => {
    expect(wlanBands(["5g", "6g", "2g", "5g"])).toEqual(["2g", "5g"]);
    expect(wlanBands(["6g"])).toEqual([]);
  });
});

describe("what each step saves", () => {
  it("manages what a router needs on the gateway, and takes the time zone", () => {
    const base = siteConfig();
    const site = withGateway(base, 7, "America/Denver");
    // The gateway manages what a router needs; the feed packages wait.
    expect(site.nodes.find((n) => n.node === 7)?.managed).toEqual([...CORE_PACKAGES].sort());
    expect(site.site.timezone).toBe("America/Denver");
    expect(withGateway(base, 7, undefined).site).toEqual(base.site);
  });

  it("adds to what a node manages already", () => {
    const base = siteConfig();
    base.nodes = [
      {
        node: 7,
        hostname: "gw",
        managed: ["sqm"],
        radios: [],
        ports: [],
        raw: [],
        reboot: { kind: "site" as const },
        led_schedule: true,
        ssh: { key_only: false, management_only: false },
      },
    ];
    const site = withGateway(base, 7, undefined);
    expect(site.nodes).toHaveLength(1);
    expect(site.nodes[0]).toMatchObject({ hostname: "gw" });
    expect(site.nodes[0]?.managed).toEqual([
      "dhcp",
      "firewall",
      "network",
      "sqm",
      "system",
      "wireless",
    ]);
    // Saving the step again changes nothing.
    expect(withGateway(site, 7, undefined)).toEqual(site);
  });

  it("saves the internet settings", () => {
    const wan = { ...DEFAULT_WAN, preset: "us-lumen-ipoe" };
    expect(withWan(siteConfig(), wan).wan).toEqual(wan);
  });

  it("saves the space and the main network, leaving the other networks alone", () => {
    const base = siteConfig();
    base.networks.push({ ...mainOf(base), id: "guest", name: "Guest", purpose: "guest", vlan: 40 });
    const { network } = checkNetworks(withSpace(networksDraftOf(base), "10.0.0.0/16"), base);
    if (!network) throw new Error("the draft checks out");
    const site = withNetworks(base, "10.0.0.9/16", network);
    expect(site.addressing.ipv4).toBe("10.0.0.0/16");
    expect(site.networks.map((n) => n.id)).toEqual(["lan", "guest"]);
    expect(site.networks[0]?.ipv4?.address).toBe("10.0.1.1/24");
    expect(site.networks[0]?.ipv4?.dhcp).toMatchObject({ start: "10.0.1.100", end: "10.0.1.249" });
    expect(base.addressing.ipv4).toBe("192.168.0.0/16");
  });

  it("saves the wizard's WLAN and the country, keeping what the site set on it", () => {
    const base = siteConfig();
    const site = withWifi(base, WIFI, ["2g", "5g"]);
    expect(site.site.country).toBe("US");
    const home = site.wlans.filter((w) => w.id === "home");
    expect(home).toHaveLength(1);
    expect(home[0]).toMatchObject({
      ssid: "Maple Street",
      network: "lan",
      security: base.wlans[0]?.security,
      bands: ["2g", "5g"],
      passphrase: base.wlans[0]?.passphrase,
    });
  });

  it("drops the wizard's WLAN when Wi-Fi is left out, and nothing else", () => {
    const base = siteConfig();
    const own = { ...base.wlans[0], id: "own" } as (typeof base.wlans)[number];
    const site = withWifi({ ...base, wlans: [...base.wlans, own] }, undefined, ["2g"]);
    expect(site.wlans.map((w) => w.id)).toEqual(["own"]);
    expect(site.site).toEqual(base.site);
    expect(withWifi(base, { ...WIFI, enabled: false }, ["2g"]).wlans).toEqual([]);
  });

  it("sends a passphrase that was typed", () => {
    expect(wifiSecrets(undefined)).toBeUndefined();
    expect(wifiSecrets({ ...WIFI, passphrase: "" })).toBeUndefined();
    expect(wifiSecrets({ ...WIFI, enabled: false })).toBeUndefined();
    expect(wifiSecrets(WIFI)).toEqual({ "wlans/home/passphrase": "a long passphrase" });
  });
});
