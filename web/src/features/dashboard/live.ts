/** The dashboard's live client summary (the `dashboard` topic) and the names it labels events with. */
import { createStore } from "solid-js";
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

const shared = new WeakMap<Live, DashboardState>();

/** The dashboard summary, live, shared per session; subscribes to `dashboard` once. */
export function createDashboardView(live: Live): DashboardState {
  let state = shared.get(live);
  if (!state) {
    const [view, setView] = createStore<DashboardState>({ summary: null, names: [], ready: false });
    live.socket.subscribe("dashboard", (message) => {
      let applied = true;
      setView((draft) => {
        applied = applyDashboard(draft, message);
      });
      if (!applied) live.socket.resync("dashboard");
    });
    state = view;
    shared.set(live, state);
  }
  return state;
}
