import type { Band } from "../../api/gen/Band";
import type { ManagedPackage } from "../../api/gen/ManagedPackage";
import type { NodeId } from "../../api/gen/NodeId";
import type { SiteConfig } from "../../api/gen/SiteConfig";
import type { WanConfig } from "../../api/gen/WanConfig";
import { isCountry } from "../../lib/countries";
import { cidr, formatIpv4, ipv4, isHost, isPrivate, subnetText } from "../../lib/ipv4";
import { withNode } from "../../lib/site";
import { strings } from "../../lib/strings";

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
/** The DHCP pool's host numbers in the main network, a /24. */
const POOL = { start: 100, end: 249 } as const;

/** The address plan as typed: the site's space and the router's address in the main network. */
export interface AddressDraft {
  space: string;
  router: string;
}

export type AddressErrors = Partial<Record<keyof AddressDraft, string>>;

export function addressDraftOf(config: SiteConfig): AddressDraft {
  const main = config.networks.find((n) => n.purpose === "default");
  return {
    space: config.addressing.ipv4,
    router: main?.ipv4?.address.split("/")[0] ?? "",
  };
}

export function checkAddresses(draft: AddressDraft): AddressErrors {
  const errors: AddressErrors = {};
  const space = cidr(draft.space);
  if (!space) errors.space = e.space;
  else if (space.len < 8 || space.len > 24) errors.space = e.spaceSize;
  else if (!isPrivate(space.network)) errors.space = e.spacePrivate;
  const router = ipv4(draft.router.trim());
  if (router === undefined) {
    errors.router = e.router;
  } else if (space && !errors.space) {
    const host = router % 256;
    if (router < space.network || router > space.broadcast) {
      errors.router = e.routerOutside(subnetText(space));
    } else if (host === 0 || host === 255) {
      errors.router = e.routerHost;
    } else if (host >= POOL.start && host <= POOL.end) {
      errors.router = e.routerInPool(POOL.start, POOL.end);
    }
  }
  return errors;
}

/** The main network of a checked draft: a /24 around the router, with its DHCP pool. */
export function mainNetwork(draft: AddressDraft): {
  space: string;
  address: string;
  subnet: string;
  start: string;
  end: string;
} {
  const router = ipv4(draft.router.trim()) ?? 0;
  const base = router - (router % 256);
  const space = cidr(draft.space);
  return {
    space: space ? subnetText(space) : draft.space.trim(),
    address: `${formatIpv4(router)}/24`,
    subnet: `${formatIpv4(base)}/24`,
    start: formatIpv4(base + POOL.start),
    end: formatIpv4(base + POOL.end),
  };
}

/** Whether a host at `from` has to move to reach the main network `draft` describes. */
export function moves(from: string, draft: AddressDraft): boolean {
  const now = ipv4(from);
  const lan = cidr(mainNetwork(draft).address);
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
  if (!kept && (draft.passphrase.length < 8 || draft.passphrase.length > 63)) {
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
 * The Addresses step's save: the site's space, and the main network around the router with
 * its pool; reservations left outside it are dropped.
 */
export function withAddresses(config: SiteConfig, draft: AddressDraft): SiteConfig {
  const lan = mainNetwork(draft);
  const inLan = cidr(lan.address);
  const main = config.networks.find((n) => n.purpose === "default");
  const networks = config.networks.map((network) =>
    network !== main || !network.ipv4
      ? network
      : {
          ...network,
          ipv4: {
            ...network.ipv4,
            address: lan.address,
            dhcp: network.ipv4.dhcp && {
              ...network.ipv4.dhcp,
              start: lan.start,
              end: lan.end,
              reservations: network.ipv4.dhcp.reservations.filter((r) => {
                const ip = ipv4(r.ip);
                return ip !== undefined && inLan !== undefined && isHost(inLan, ip);
              }),
            },
          },
        },
  );
  return { ...config, addressing: { ...config.addressing, ipv4: lan.space }, networks };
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
  const main = config.networks.find((n) => n.purpose === "default");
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
        network: main?.id ?? "lan",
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
