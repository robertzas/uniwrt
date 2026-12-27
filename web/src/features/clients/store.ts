import { createEffect, createStore, reconcile } from "solid-js";
import type { Client } from "../../api/gen/Client";
import type { ClientDetail } from "../../api/gen/ClientDetail";
import type { ClientSample } from "../../api/gen/ClientSample";
import type { ClientSession } from "../../api/gen/ClientSession";
import type { ServerMessage } from "../../api/gen/ServerMessage";
import type { Live } from "../../lib/live";

/** One client as the `client:<mac>` topic keeps it. */
export interface ClientViewState {
  detail: ClientDetail | null;
  ready: boolean;
  /** The hub knows no such client, or forgot it. */
  missing: boolean;
}

export function emptyClientView(): ClientViewState {
  return { detail: null, ready: false, missing: false };
}

/** How far back the samples go, as on the server. */
const SAMPLES_MS = 3_600_000;

/** Replaces each session with the same start, or adds it; oldest first. */
export function mergeSessions(sessions: ClientSession[], changed: readonly ClientSession[]) {
  if (changed.length === 0) {
    sessions.sort((a, b) => a.start - b.start);
    return;
  }
  const byStart = new Map<number, number>();
  for (let i = 0; i < sessions.length; i++) byStart.set((sessions[i] as ClientSession).start, i);
  for (const session of changed) {
    const index = byStart.get(session.start);
    if (index !== undefined) sessions[index] = session;
    else {
      byStart.set(session.start, sessions.length);
      sessions.push(session);
    }
  }
  sessions.sort((a, b) => a.start - b.start);
}

/**
 * Applies a `client:<mac>` message to the state (a store draft or a plain object). Returns false
 * when a delta carries only telemetry for a detail this state no longer has: the caller asks the
 * hub for a fresh snapshot.
 */
export function applyClient(state: ClientViewState, message: ServerMessage): boolean {
  switch (message.type) {
    case "client_snapshot":
      state.detail = message.client;
      state.ready = true;
      state.missing = false;
      return true;
    case "error":
      state.ready = true;
      state.missing = true;
      state.detail = null;
      return true;
    case "client_delta": {
      const incoming = message.client;
      if (!state.detail) {
        if (!incoming) {
          if (message.removed) {
            state.ready = true;
            state.missing = true;
            return true;
          }
          return false;
        }
        // A client that reappears (or a combined delta after missing) rebuilds the detail from
        // the client it carries; a later snapshot replaces the telemetry it lacks.
        state.detail = { client: incoming, samples: [], sessions: [] };
        state.ready = true;
        state.missing = false;
      } else if (incoming) {
        reconcile(incoming)(state.detail.client);
        state.missing = false;
      } else if (message.removed) {
        state.missing = true;
        state.detail = null;
        state.ready = true;
        return true;
      }
      const detail = state.detail;
      if (!detail) return true;
      if (message.samples.length > 0) {
        detail.samples.push(...message.samples);
        const newest = detail.samples[detail.samples.length - 1]?.at ?? 0;
        const cutoff = newest - SAMPLES_MS;
        let low = 0;
        let high = detail.samples.length;
        while (low < high) {
          const mid = (low + high) >>> 1;
          if ((detail.samples[mid] as ClientSample).at < cutoff) low = mid + 1;
          else high = mid;
        }
        if (low > 0) detail.samples.splice(0, low);
      }
      if (message.sessions.length > 0) mergeSessions(detail.sessions, message.sessions);
      return true;
    }
    default:
      return true;
  }
}

/**
 * One client, live: subscribes to `client:<mac>` while the calling component lives (which makes
 * the engine collect its access point more often) and follows `mac` when it changes.
 */
export function createClientView(live: Live, mac: () => string): ClientViewState {
  const [view, setView] = createStore<ClientViewState>(emptyClientView());
  createEffect(mac, (address) => {
    const topic = `client:${address}`;
    setView(() => emptyClientView());
    return live.socket.subscribe(topic, (message) => {
      let applied = true;
      setView((draft) => {
        applied = applyClient(draft, message);
      });
      if (!applied) live.socket.resync(topic);
    });
  });
  return view;
}

/** A row of the list: a client, and the other addresses of the same device (randomized ones). */
export interface ClientRow {
  client: Client;
  others: Client[];
}

/**
 * The list's rows: randomized addresses of one device (the same `group`) share a row, led by the
 * one online or seen last. Keeps the order of `clients`, at each row's leader.
 */
export function groupClients(clients: readonly Client[]): ClientRow[] {
  const groups = new Map<string, Client[]>();
  for (const client of clients) {
    if (!client.group) continue;
    const members = groups.get(client.group);
    if (members) members.push(client);
    else groups.set(client.group, [client]);
  }
  const better = (c: Client, best: Client) =>
    c.online !== best.online ? c.online : c.last_seen > best.last_seen;
  // Each group's leader is picked once, then each client only checks whether it leads.
  const leaders = new Map<string, Client>();
  for (const [group, members] of groups) {
    let best = members[0] as Client;
    for (let i = 1; i < members.length; i++) {
      const member = members[i] as Client;
      if (better(member, best)) best = member;
    }
    leaders.set(group, best);
  }
  const rows: ClientRow[] = [];
  for (const client of clients) {
    if (!client.group) {
      rows.push({ client, others: [] });
      continue;
    }
    if (leaders.get(client.group) !== client) continue;
    const others: Client[] = [];
    for (const member of groups.get(client.group) ?? [client]) {
      if (member !== client) others.push(member);
    }
    rows.push({ client, others });
  }
  return rows;
}
