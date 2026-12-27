import {
  keepPreviousData,
  type QueryClient,
  useQuery,
  useQueryClient,
} from "@tanstack/solid-query";
import { useContext } from "solid-js";
import type { Network } from "../api/gen/Network";
import type { NodeConfig } from "../api/gen/NodeConfig";
import type { SiteConfig } from "../api/gen/SiteConfig";
import type { SiteView } from "../api/gen/SiteView";
import { ApiError, api } from "./api";
import { LiveContext } from "./live";

/** Views returned by `saveSite`, keyed by the revision they became; read once by `useSite`. */
const savedViews = new Map<number, SiteView>();
/** The query client of the mounted app, so a save can seed its cache at once. */
let siteClient: QueryClient | undefined;

function remember(view: SiteView) {
  savedViews.set(view.revision.id, view);
  while (savedViews.size > 16) {
    const oldest = savedViews.keys().next().value;
    if (oldest === undefined) break;
    savedViews.delete(oldest);
  }
  siteClient?.setQueryData(["site", view.revision.id], view);
}

/**
 * Saves the site's next revision: `edit` applied to the latest document, read just before, so
 * that the save builds on what another tab may have saved. Once another save wins the race
 * (409), it reads and edits again. A refused document throws its 422 with the issues. The saved
 * view seeds the site query's cache, so the page updates without waiting for the socket or a read.
 */
export async function saveSite(
  edit: (config: SiteConfig) => SiteConfig,
  message: string,
  secrets?: Record<string, string | null>,
): Promise<SiteView> {
  const once = async () => {
    const latest = await api.site.get();
    return api.site.save({
      base: latest.revision.id,
      message,
      config: edit(latest.config),
      ...(secrets && { secrets }),
    });
  };
  const view = await once().catch((err) => {
    if (err instanceof ApiError && err.status === 409) return once();
    throw err;
  });
  remember(view);
  return view;
}

/**
 * The site's latest document, shared by every page and card: keyed by the head revision from the
 * `config` topic, kept previous while the next revision loads (so open forms and drafts stay
 * mounted), and only fetched once the live config is ready. Pass `enabled` to hold it until some
 * other condition (a dialog's data, a hidden card) also holds.
 */
export function useSite(options?: { enabled?: () => boolean }) {
  const live = useContext(LiveContext);
  const client = useQueryClient();
  siteClient = client;
  const active = () => live.config.ready && (options?.enabled?.() ?? true);
  const query = useQuery(() => ({
    queryKey: ["site", live.config.head?.id] as const,
    queryFn: ({ queryKey, signal }) => {
      const id = queryKey[1];
      const seeded = id === undefined ? undefined : savedViews.get(id);
      if (id !== undefined && seeded) {
        savedViews.delete(id);
        return Promise.resolve(seeded);
      }
      return api.site.get(signal);
    },
    enabled: active(),
    placeholderData: keepPreviousData,
  }));
  // While the live config is not ready the query is disabled: its pending async data would
  // suspend a Loading boundary forever. Read as an ordinary not-yet-loaded query instead.
  return new Proxy(query, {
    get(target, property, receiver) {
      if (!active()) {
        if (property === "data") return undefined;
        if (property === "error") return null;
        if (property === "isSuccess" || property === "isError") return false;
        if (property === "isLoading" || property === "isPending") return true;
        if (property === "isFetching") return false;
        if (property === "refetch") return () => Promise.resolve();
      }
      // solid-query reports the new key as pending while the previous revision's data is still
      // displayed (its keepPreviousData placeholder is not seen by the Solid adapter's status
      // check). Keep the previous view successful so consumers stay mounted across a head change.
      if (property === "isSuccess") {
        if (target.isError) return false;
        return target.isSuccess || target.data !== undefined;
      }
      if (property === "isPending" || property === "isLoading") {
        if (!Reflect.get(target, property, target ?? receiver)) return false;
        if (target.isError) return true;
        return target.data === undefined;
      }
      // solid-query's data getter throws for an errored query in Solid 2: read as absent instead
      // so pages and cards reach their QueryError fallback.
      if (property === "data" && target.isError) return undefined;
      return Reflect.get(target, property, target ?? receiver);
    },
  });
}

/** A node's entry with no overrides and nothing managed, as `NodeConfig::new` makes it. */
export function blankNode(node: number): NodeConfig {
  return {
    node,
    hostname: null,
    managed: [],
    radios: [],
    ports: [],
    raw: [],
    reboot: { kind: "site" },
    led_schedule: true,
    ssh: { key_only: false, management_only: false },
  };
}

/** `config` with the node's entry edited; a node without one gets a blank one first. */
export function withNode(
  config: SiteConfig,
  node: number,
  edit: (entry: NodeConfig) => NodeConfig,
): SiteConfig {
  const known = config.nodes.some((entry) => entry.node === node);
  const nodes = known ? config.nodes : [...config.nodes, blankNode(node)];
  return { ...config, nodes: nodes.map((entry) => (entry.node === node ? edit(entry) : entry)) };
}

/** The networks in the list's order: the default one first, then by VLAN, untagged ones last. */
export function sortNetworks(networks: readonly Network[]): Network[] {
  const rank = (n: Network) => (n.purpose === "default" ? -1 : (n.vlan ?? 5000));
  return [...networks].sort((a, b) => rank(a) - rank(b) || a.name.localeCompare(b.name));
}
