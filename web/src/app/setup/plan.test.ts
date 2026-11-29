import { describe, expect, it } from "vitest";
import { DEFAULT_WAN } from "../../test/presets";
import { siteConfig } from "../../test/site";
import {
  addressDraftOf,
  CORE_PACKAGES,
  checkAddresses,
  checkWifi,
  mainNetwork,
  moves,
  type WifiDraft,
  wifiDraftOf,
  wifiSecrets,
  withAddresses,
  withGateway,
  withWan,
  withWifi,
  wlanBands,
} from "./plan";

const PLAN = { space: "10.0.0.0/16", router: "10.0.0.1" };
const WIFI: WifiDraft = {
  enabled: true,
  ssid: "Maple Street",
  passphrase: "a long passphrase",
  country: "US",
};

describe("the address plan", () => {
  it("starts from the site's space and its main network", () => {
    expect(addressDraftOf(siteConfig())).toEqual({
      space: "192.168.0.0/16",
      router: "192.168.1.1",
    });
  });

  it("takes a private space and a router address inside it, outside the pool", () => {
    expect(checkAddresses(PLAN)).toEqual({});
    expect(checkAddresses({ space: "10.0.0.0", router: "10.0.0.1" }).space).toMatch(/CIDR/);
    expect(checkAddresses({ space: "10.0.0.0/28", router: "10.0.0.1" }).space).toMatch(
      /\/8 and \/24/,
    );
    expect(checkAddresses({ space: "8.8.0.0/16", router: "8.8.0.1" }).space).toMatch(/private/);
    expect(checkAddresses({ ...PLAN, router: "router" }).router).toMatch(/IPv4/);
    expect(checkAddresses({ ...PLAN, router: "10.1.0.1" }).router).toMatch(/inside 10.0.0.0\/16/);
    expect(checkAddresses({ ...PLAN, router: "10.0.3.0" }).router).toMatch(/\.0 or \.255/);
    expect(checkAddresses({ ...PLAN, router: "10.0.0.120" }).router).toMatch(/DHCP pool/);
    expect(checkAddresses({ ...PLAN, router: "10.0.7.254" })).toEqual({});
  });

  it("makes the main network the /24 around the router", () => {
    expect(mainNetwork({ space: "10.20.0.9/16", router: "10.20.7.254" })).toEqual({
      space: "10.20.0.0/16",
      address: "10.20.7.254/24",
      subnet: "10.20.7.0/24",
      start: "10.20.7.100",
      end: "10.20.7.249",
    });
  });

  it("knows when the router has to move", () => {
    expect(moves("192.168.1.1", PLAN)).toBe(true);
    expect(moves("10.0.0.1", PLAN)).toBe(false);
    expect(moves("router.lan", PLAN)).toBe(true);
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

  it("saves the address plan, dropping reservations left outside", () => {
    const base = siteConfig();
    base.networks[0]?.ipv4?.dhcp?.reservations.push({
      mac: "02:00:00:00:00:01",
      ip: "192.168.1.20",
      name: null,
    });
    const site = withAddresses(base, PLAN);
    expect(site.addressing.ipv4).toBe("10.0.0.0/16");
    const lan = site.networks.find((n) => n.purpose === "default");
    expect(lan?.ipv4?.address).toBe("10.0.0.1/24");
    expect(lan?.ipv4?.dhcp).toMatchObject({ start: "10.0.0.100", end: "10.0.0.249" });
    expect(lan?.ipv4?.dhcp?.reservations).toEqual([]);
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
