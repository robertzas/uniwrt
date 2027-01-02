/** The dashboard's live client summary (the `dashboard` topic) and the names it labels events with. */
import { createStore, onCleanup } from "solid-js";
import type { DashboardClientName } from "../../api/gen/DashboardClientName";
import type { DashboardSummary } from "../../api/gen/DashboardSummary";
import type { ServerMessage } from "../../api/gen/ServerMessage";
import type { Live } from "../../lib/live";

export interface DashboardState {
  /** Computed server-side over every client; `null` until the snapshot arrives. */
  summary: DashboardSummary | null;
  /** Clients with an alias or hostname, by MAC, so events and alerts can name them. */
  names: DashboardClientName[];
  ready: boolean;
}

/** Applies a `dashboard` message to the state (a store draft or a plain object). */
export function applyDashboard(state: DashboardState, message: ServerMessage): boolean {
  if (message.type === "dashboard_snapshot") {
    state.summary = message.summary;
    state.names = message.names;
    state.ready = true;
    return true;
  }
  if (message.type === "dashboard_delta") {
    if (message.summary) state.summary = message.summary;
    if (message.names) state.names = message.names;
    return state.ready;
  }
  return true;
}

interface SharedDashboard {
  state: DashboardState;
  consumers: number;
  unsubscribe: () => void;
}

const shared = new WeakMap<Live, SharedDashboard>();

/**
 * The dashboard summary, live, shared per session while any calling component lives; the
 * `dashboard` topic is released when the last consumer unmounts.
 */
export function createDashboardView(live: Live): DashboardState {
  let entry = shared.get(live);
  if (!entry) {
    const [view, setView] = createStore<DashboardState>({ summary: null, names: [], ready: false });
    const unsubscribe = live.socket.subscribe("dashboard", (message) => {
      let applied = true;
      setView((draft) => {
        applied = applyDashboard(draft, message);
      });
      if (!applied) live.socket.resync("dashboard");
    });
    entry = { state: view, consumers: 0, unsubscribe };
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
