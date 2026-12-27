/** The live list of clients (the `clients` topic) and what it adds up to. */
import { createStore, reconcile } from "solid-js";
import type { Client } from "../api/gen/Client";
import type { ServerMessage } from "../api/gen/ServerMessage";
import { clientName } from "./clients";
import type { Live } from "./live";

/** Every client as the `clients` topic keeps it, in the order of `compareClients`. */
export interface ClientsState {
  clients: Client[];
  /** The first snapshot arrived. */
  ready: boolean;
}

/** Online clients first, then those with a name (before bare MAC addresses), then by name. */
export function compareClients(a: Client, b: Client): number {
  const named = (client: Client) => Number(client.alias != null || client.hostname != null);
  return (
    Number(b.online) - Number(a.online) ||
    named(b) - named(a) ||
    clientName(a).localeCompare(clientName(b)) ||
    a.mac.localeCompare(b.mac)
  );
}

/** Whether an update could change a client's place in the sorted list. */
function orderKey(client: Client): string {
  return `${Number(client.online)}|${Number(client.alias != null || client.hostname != null)}|${clientName(client)}`;
}

function sortInPlace(clients: Client[]) {
  const sorted = [...clients].sort(compareClients);
  clients.splice(0, clients.length, ...sorted);
}

/** Index to insert `client` at to keep `clients` sorted by `compareClients`. */
function insertionIndex(clients: readonly Client[], client: Client): number {
  let low = 0;
  let high = clients.length;
  while (low < high) {
    const mid = (low + high) >>> 1;
    if (compareClients(clients[mid] as Client, client) <= 0) low = mid + 1;
    else high = mid;
  }
  return low;
}

/**
 * Merges a snapshot into the list in place: a client already listed keeps its object, so rows
 * re-render only the cells that changed.
 */
function mergeSnapshot(state: ClientsState, clients: readonly Client[]) {
  const incoming = new Map(clients.map((client) => [client.mac, client]));
  const next: Client[] = [];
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
  state: ClientsState,
  message: Extract<ServerMessage, { type: "clients_delta" }>,
) {
  const removed = new Set(message.removed);
  if (removed.size > 0) {
    const kept = state.clients.filter((client) => !removed.has(client.mac));
    if (kept.length !== state.clients.length) {
      state.clients.splice(0, state.clients.length, ...kept);
    }
  }
  let resort = false;
  for (const update of message.clients) {
    const index = state.clients.findIndex((client) => client.mac === update.mac);
    if (index >= 0) {
      const existing = state.clients[index] as Client;
      const before = orderKey(existing);
      reconcile(update)(existing);
      if (orderKey(existing) !== before) resort = true;
    } else {
      state.clients.splice(insertionIndex(state.clients, update), 0, update);
    }
  }
  if (resort) sortInPlace(state.clients);
}

/** Applies a `clients` message to the state (a store draft or a plain object). */
export function applyClients(state: ClientsState, message: ServerMessage) {
  if (message.type === "clients_snapshot") {
    mergeSnapshot(state, message.clients);
    state.ready = true;
  } else if (message.type === "clients_delta") {
    mergeDelta(state, message);
  }
}

const shared = new WeakMap<Live, ClientsState>();

/** Every client, live, while the calling component lives (one shared store per session). */
export function createClientsView(live: Live): ClientsState {
  let state = shared.get(live);
  if (!state) {
    const [clients, setClients] = createStore<ClientsState>({ clients: [], ready: false });
    live.socket.subscribe("clients", (message) => {
      setClients((draft) => applyClients(draft, message));
    });
    state = clients;
    shared.set(live, state);
  }
  return state;
}

/** The mean score of the online Wi-Fi clients with one, and how many there are. */
export function averageScore(clients: readonly Client[]): { score: number | null; count: number } {
  const scores = clients
    .filter((client) => client.online)
    .map((client) => client.experience?.score)
    .filter((score): score is number => score != null);
  if (scores.length === 0) return { score: null, count: 0 };
  return {
    score: Math.round(scores.reduce((sum, score) => sum + score, 0) / scores.length),
    count: scores.length,
  };
}

/** The experience per access point: each node's online Wi-Fi clients, averaged; worst first. */
export function scoresByNode(
  clients: readonly Client[],
): { node: number; score: number; count: number }[] {
  const byNode = new Map<number, Client[]>();
  for (const client of clients) {
    const node = client.connection?.node;
    if (client.online && node != null && client.experience) {
      const list = byNode.get(node);
      if (list) list.push(client);
      else byNode.set(node, [client]);
    }
  }
  return [...byNode]
    .map(([node, members]) => {
      const { score, count } = averageScore(members);
      return { node, score: score ?? 0, count };
    })
    .sort((a, b) => a.score - b.score || a.node - b.node);
}
