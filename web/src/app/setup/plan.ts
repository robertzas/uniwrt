import type { Band } from "../../api/gen/Band";
import type { ManagedPackage } from "../../api/gen/ManagedPackage";
import type { Network } from "../../api/gen/Network";
import type { NodeId } from "../../api/gen/NodeId";
import type { SiteConfig } from "../../api/gen/SiteConfig";
import type { WanConfig } from "../../api/gen/WanConfig";
import {
  type DraftErrors,
  draftOf,
  type NetworkDraft,
  networkOf,
  withNetwork,
} from "../../features/networks/draft";
import { passphraseOk } from "../../features/wifi/draft";
import { isCountry } from "../../lib/countries";
import { type Cidr, cidr, formatIpv4, ipv4, isHost, isPrivate, subnetText } from "../../lib/ipv4";
import { withNode } from "../../lib/site";
import * as strings from "../../lib/strings";

const e = strings.setup.errors;

/**
 * The packages the wizard manages on the gateway: what a router needs to route. The feed
 * packages (SQM, failover, UPnP) wait for the device page, since installing them needs the
 * internet the wizard is only setting up.
 */
export const CORE_PACKAGES: readonly ManagedPackage[] = [
  "system",
  "network",
  "wireless",
  "dhcp",
  "firewall",
];

/** The WLAN the wizard makes. */
export const WLAN_ID = "home";
/** The address plan's bounds for the main network's prefix (D-159). */
const PREFIX = { min: 16, max: 30 } as const;

/** The site's network without a VLAN, or a blank one where a site has none (validation needs one). */
export function mainOf(config: SiteConfig): Network {
  return (
    config.networks.find((n) => n.purpose === "default") ?? {
      id: "lan",
      name: "Default",
      purpose: "default",
      vlan: null,
      ipv4: {
        address: "10.0.0.1/24",
        dhcp: {
          start: "10.0.0.100",
          end: "10.0.0.249",
          lease_time_s: 43200,
          reservations: [],
          options: { dns: [], ntp: [], domain: null, boot: null, custom: [] },
        },
      },
      ipv6: "delegated",
      ipv6_clients: "slaac_stateless",
      isolation: false,
      mdns: true,
      igmp_snooping: false,
    }
  );
}

/** The Networks step as typed: the site's space and the main network in the editor's form. */
export interface NetworksDraft {
  space: string;
  /** The last space that checked out: the main network moves along when the space moves. */
  anchor: string;
  main: NetworkDraft;
  /** The pool follows the main network's address until the pool itself is edited. */
  autoPool: boolean;
}

export function networksDraftOf(config: SiteConfig): NetworksDraft {
  const main = draftOf(mainOf(config));
  const pool = defaultPool(main.address);
  return {
    space: config.addressing.ipv4,
    anchor: config.addressing.ipv4,
    main,
    autoPool: pool?.start === main.start && pool.end === main.end,
  };
}

/** What is wrong with the site's space, if anything. */
function spaceError(text: string): string | undefined {
  const space = cidr(text);
  if (!space) return e.space;
  if (space.len < 8 || space.len > 24) return e.spaceSize;
  if (!isPrivate(space.network)) return e.spacePrivate;
  return undefined;
}

function validSpace(text: string): Cidr | undefined {
  return spaceError(text) === undefined ? cidr(text) : undefined;
}

function within(inner: Cidr, outer: Cidr): boolean {
  return inner.network >= outer.network && inner.broadcast <= outer.broadcast;
}

/**
 * The pool a main network at `address` starts with: from .100 to six before the end on a /24
 * or wider (.100–.249 on a /24), the upper half on a smaller one, never across the router.
 */
export function defaultPool(address: string): { start: string; end: string } | undefined {
  const net = cidr(address);
  if (!net || net.len < PREFIX.min || net.len > PREFIX.max || !isHost(net, net.addr)) {
    return undefined;
  }
  const router = net.addr;
  let start: number;
  let end: number;
  if (net.len <= 24) {
    start = net.network + 100;
    end = net.broadcast - 6;
    if (router >= start && router <= end) {
      if (end - router >= router - start) start = router + 1;
      else end = router - 1;
    }
  } else {
    const half = (net.broadcast - net.network + 1) / 2;
    start = net.network + half;
    end = net.broadcast - 1;
    if (router >= start) {
      start = net.network + 1;
      end = net.network + half - 1;
    }
  }
  return { start: formatIpv4(start), end: formatIpv4(end) };
}

/** The draft with the main network's fields edited; its pool follows its address while automatic. */
export function withMain(draft: NetworksDraft, next: Partial<NetworkDraft>): NetworksDraft {
  const autoPool = draft.autoPool && next.start === undefined && next.end === undefined;
  let main = { ...draft.main, ...next };
  const pool = autoPool && next.address !== undefined ? defaultPool(next.address) : undefined;
  if (pool) main = { ...main, ...pool };
  return { ...draft, main, autoPool };
}

/**
 * The draft with another space: a main network that sat inside the last good space and is
 * outside the new one moves with it, at the same place, its pool too.
 */
export function withSpace(draft: NetworksDraft, space: string): NetworksDraft {
  const to = validSpace(space);
  if (!to) return { ...draft, space };
  const next = { ...draft, space, anchor: space };
  const from = validSpace(draft.anchor);
  const lan = cidr(draft.main.address);
  if (!from || !lan || within(lan, to) || !within(lan, from)) return next;
  if (lan.broadcast - from.network > to.broadcast - to.network) return next;
  const shift = (text: string) => {
    const ip = ipv4(text);
    return ip === undefined || ip < from.network || ip > from.broadcast
      ? text
      : formatIpv4(ip - from.network + to.network);
  };
  const address = `${shift(formatIpv4(lan.addr))}/${lan.len}`;
  const pool = draft.autoPool ? defaultPool(address) : undefined;
  return {
    ...next,
    main: {
      ...draft.main,
      address,
      start: pool?.start ?? shift(draft.main.start),
      end: pool?.end ?? shift(draft.main.end),
    },
  };
}

/**
 * The main network to save, or what is wrong with the step: the editor's checks, a private
 * space, and the network at a prefix from /16 to /30 inside it. `config` is the latest saved
 * site: its other networks and the mesh's backhaul VLAN.
 */
export function checkNetworks(
  draft: NetworksDraft,
  config: SiteConfig,
): { network?: Network; errors: DraftErrors } {
  const others = config.networks.filter((n) => n.id !== draft.main.id);
  const backhaul = config.mesh.enabled ? config.mesh.wired_vlan : undefined;
  const { network, errors } = networkOf({ ...draft.main, ipv4: true }, others, false, backhaul);
  const bad = spaceError(draft.space);
  if (bad) errors.space = bad;
  const lan = cidr(draft.main.address);
  if (lan && !errors.address) {
    const space = validSpace(draft.space);
    if (lan.len < PREFIX.min || lan.len > PREFIX.max) errors.address = e.mainSize;
    else if (space && !within(lan, space)) errors.address = e.mainOutside(subnetText(space));
  }
  return Object.keys(errors).length > 0 ? { errors } : { network, errors };
}

/** The Networks step's save: the site's space and its main network. */
export function withNetworks(config: SiteConfig, space: string, main: Network): SiteConfig {
  const range = cidr(space);
  const next = withNetwork(config, main);
  return range ? { ...next, addressing: { ...next.addressing, ipv4: subnetText(range) } } : next;
}

/** The router's address in the main network `address`, and its subnet. */
export function routerOf(address: string): { router: string; subnet: string } | undefined {
  const lan = cidr(address);
  return lan ? { router: formatIpv4(lan.addr), subnet: subnetText(lan) } : undefined;
}

/** Whether the router, at `from` now, takes another address with the main network `address`. */
export function moves(from: string, address: string): boolean {
  const now = ipv4(from);
  const lan = cidr(address);
  return now === undefined || !lan || now !== lan.addr;
}

/** Whether the main network `address` renumbers the one the router at `from` serves now. */
export function renumbers(from: string, address: string): boolean {
  const now = ipv4(from);
  const lan = cidr(address);
  return now === undefined || !lan || !isHost(lan, now);
}

/** The first Wi-Fi network as typed. */
export interface WifiDraft {
  enabled: boolean;
  ssid: string;
  passphrase: string;
  country: string;
}

export type WifiErrors = Partial<Record<"ssid" | "passphrase" | "country", string>>;

/**
 * The Wi-Fi draft a saved site resumes with: the wizard's WLAN as saved (its passphrase stays
 * the vault's until a new one is typed), or a blank one on a site without Wi-Fi.
 */
export function wifiDraftOf(config: SiteConfig, locale: string | undefined): WifiDraft {
  const known = config.wlans.find((wlan) => wlan.id === WLAN_ID);
  return {
    enabled: known !== undefined || config.wlans.length === 0,
    ssid: known?.ssid ?? "",
    passphrase: "",
    country: config.site.country ?? locale ?? "",
  };
}

/** `stored`: the WLAN's passphrase is in the vault already, so an empty field keeps it. */
export function checkWifi(draft: WifiDraft, stored = false): WifiErrors {
  if (!draft.enabled) return {};
  const errors: WifiErrors = {};
  const bytes = new TextEncoder().encode(draft.ssid).length;
  if (draft.ssid.trim() === "" || bytes > 32) errors.ssid = e.ssid;
  const kept = stored && draft.passphrase === "";
  if (!kept && !passphraseOk(draft.passphrase)) {
    errors.passphrase = e.passphrase;
  }
  if (!isCountry(draft.country)) errors.country = e.country;
  return errors;
}

/**
 * The bands the wizard's WLAN goes on: the router's 2.4 and 5 GHz radios. 6 GHz needs WPA3
 * alone, which older devices can't join, so it waits for the Wi-Fi editor.
 */
export function wlanBands(radios: readonly Band[]): Band[] {
  return (["2g", "5g"] as const).filter((band) => radios.includes(band));
}

/**
 * The gateway managing what a router needs, added to what it manages already, and the site
 * taking the browser's time zone when one is given: the Router step's save.
 */
export function withGateway(
  config: SiteConfig,
  gateway: NodeId,
  timezone: string | undefined,
): SiteConfig {
  const next = withNode(config, gateway, (entry) => ({
    ...entry,
    managed: [...new Set([...entry.managed, ...CORE_PACKAGES])].sort(),
  }));
  return timezone ? { ...next, site: { ...next.site, timezone } } : next;
}

/** The Internet step's save. */
export function withWan(config: SiteConfig, wan: WanConfig): SiteConfig {
  return { ...config, wan };
}

/**
 * The Wi-Fi step's save: the wizard's WLAN on `bands` in the main network and the country, or,
 * with Wi-Fi left out, no WLAN of the wizard's (one saved on an earlier pass goes).
 */
export function withWifi(
  config: SiteConfig,
  wifi: WifiDraft | undefined,
  bands: readonly Band[],
): SiteConfig {
  const others = config.wlans.filter((wlan) => wlan.id !== WLAN_ID);
  if (!wifi?.enabled) return { ...config, wlans: others };
  const main = mainOf(config);
  const known = config.wlans.find((wlan) => wlan.id === WLAN_ID);
  return {
    ...config,
    site: { ...config.site, country: wifi.country },
    wlans: [
      ...others,
      {
        id: WLAN_ID,
        ssid: wifi.ssid,
        enabled: true,
        network: main.id,
        security: known?.security ?? ("wpa2_wpa3" as const),
        band_security: known?.band_security ?? {},
        // The save sets the secret; its reference is the server's to make.
        passphrase: known?.passphrase ?? null,
        bands: [...bands],
        nodes: known?.nodes ?? { scope: "all" as const },
        hidden: known?.hidden ?? false,
        isolation: known?.isolation ?? false,
        max_clients: known?.max_clients ?? null,
        schedule: known?.schedule ?? null,
        roaming: known?.roaming ?? { fast: null, hints: true, steer: true },
        multicast_to_unicast: known?.multicast_to_unicast ?? true,
      },
    ],
  };
}

/** The Wi-Fi step's secret: a passphrase that was typed (an empty one keeps the vault's). */
export function wifiSecrets(wifi: WifiDraft | undefined): Record<string, string> | undefined {
  return wifi?.enabled && wifi.passphrase !== ""
    ? { [`wlans/${WLAN_ID}/passphrase`]: wifi.passphrase }
    : undefined;
}
