/**
 * The lightweight client summaries (`client-summaries` topic): names, addresses, online state
 * and where each client is, for pages that don't need the full client view.
 */
import { createStore, onCleanup, reconcile } from "solid-js";
import type { ClientSummary } from "../api/gen/ClientSummary";
import type { ServerMessage } from "../api/gen/ServerMessage";
import { compareClients } from "./clientList";
import { clientName } from "./clients";
import type { Live } from "./live";

/** The topic the controller sends client summaries on. */
export const TOPIC = "client-summaries";

/** Every summarized client, in the order of `compareClients`. */
export interface ClientSummariesState {
  clients: ClientSummary[];
  /** The first snapshot arrived. */
  ready: boolean;
}

/** Whether an update could change a summary's place in the sorted list. */
function orderKey(client: ClientSummary): string {
  return `${Number(client.online)}|${Number(client.alias != null || client.hostname != null)}|${clientName(client)}`;
}

/** Index to insert `client` at to keep `clients` sorted by `compareClients`. */
function insertionIndex(clients: readonly ClientSummary[], client: ClientSummary): number {
  let low = 0;
  let high = clients.length;
  while (low < high) {
    const mid = (low + high) >>> 1;
    if (compareClients(clients[mid] as ClientSummary, client) <= 0) low = mid + 1;
    else high = mid;
  }
  return low;
}

/** Merges a snapshot into the list in place, keeping the objects already listed in step. */
function mergeSnapshot(state: ClientSummariesState, clients: readonly ClientSummary[]) {
  const incoming = new Map(clients.map((client) => [client.mac, client]));
  const next: ClientSummary[] = [];
  for (const client of state.clients) {
    const update = incoming.get(client.mac);
    if (update) {
      reconcile(update)(client);
      incoming.delete(client.mac);
      next.push(client);
    }
  }
  next.push(...incoming.values());
  next.sort(compareClients);
  if (next.length !== state.clients.length || next.some((c, i) => c !== state.clients[i])) {
    state.clients.splice(0, state.clients.length, ...next);
  }
}

/** Applies a delta incrementally: updates keep their place unless their order changed. */
function mergeDelta(
  state: ClientSummariesState,
  message: Extract<ServerMessage, { type: "client_summaries_delta" }>,
) {
  const removed = new Set(message.removed);
  if (removed.size > 0) {
    const kept = state.clients.filter((client) => !removed.has(client.mac));
    if (kept.length !== state.clients.length) {
      state.clients.splice(0, state.clients.length, ...kept);
    }
  }
  if (message.clients.length === 0) return;
  const byMac = new Map<string, ClientSummary>();
  for (const client of state.clients) byMac.set(client.mac, client);
  const added: ClientSummary[] = [];
  let resort = false;
  for (const update of message.clients) {
    const existing = byMac.get(update.mac);
    if (existing) {
      const before = orderKey(existing);
      reconcile(update)(existing);
      if (orderKey(existing) !== before) resort = true;
    } else {
      added.push(update);
      byMac.set(update.mac, update);
    }
  }
  if (added.length === 0 && !resort) return;
  if (resort) {
    const next = [...state.clients, ...added].sort(compareClients);
    state.clients.splice(0, state.clients.length, ...next);
    return;
  }
  for (const update of added) {
    state.clients.splice(insertionIndex(state.clients, update), 0, update);
  }
}

/** Applies a `client-summaries` message to the state (a store draft or a plain object). */
export function applyClientSummaries(state: ClientSummariesState, message: ServerMessage) {
  if (message.type === "client_summaries_snapshot") {
    mergeSnapshot(state, message.clients);
    state.ready = true;
  } else if (message.type === "client_summaries_delta") {
    mergeDelta(state, message);
  }
}

interface SharedSummaries {
  state: ClientSummariesState;
  consumers: number;
  unsubscribe: () => void;
}

const shared = new WeakMap<Live, SharedSummaries>();

/**
 * Every client's lightweight summary, live, shared per session while any calling component
 * lives. The topic is subscribed while at least one consumer is mounted and released when the
 * last unmounts.
 */
export function createClientSummariesView(live: Live): ClientSummariesState {
  let entry = shared.get(live);
  if (!entry) {
    const [clients, setClients] = createStore<ClientSummariesState>({ clients: [], ready: false });
    const unsubscribe = live.socket.subscribe(TOPIC, (message) => {
      setClients((draft) => applyClientSummaries(draft, message));
    });
    entry = { state: clients, consumers: 0, unsubscribe };
    shared.set(live, entry);
  }
  const owned = entry;
  owned.consumers += 1;
  onCleanup(() => {
    owned.consumers -= 1;
    if (owned.consumers > 0) return;
    owned.unsubscribe();
    if (shared.get(live) === owned) shared.delete(live);
  });
  return owned.state;
}
