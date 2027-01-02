/**
 * The alert history: stored pages from `GET v1/alerts`, newest first by start, and what the WS
 * topic `alerts` announces after them (an alert opened, changed, acknowledged or resolved replaces
 * its record by id).
 */
import { createEffect, createMemo, createSignal } from "solid-js";
import type { AlertRecord } from "../../api/gen/AlertRecord";
import type { EventLevel } from "../../api/gen/EventLevel";
import type { ServerMessage } from "../../api/gen/ServerMessage";
import { compareAlerts, TOPIC } from "../../lib/alerts";
import { type AlertFilter, api } from "../../lib/api";
import { isLevel, LEVELS } from "../../lib/events";
import type { Live } from "../../lib/live";

/** Alerts per page read. */
export const PAGE = 100;
/** The most alerts the tab keeps; narrower filters reach further back. */
export const MAX_ALERTS = 500;
/** A failed reconnect read retries a few times with backoff, then waits for Retry. */
const RETRY_BASE_MS = 1_000;
const RETRY_MAX_MS = 30_000;
const RETRY_LIMIT = 5;

/** The older of two `started_at:id` page cursors; `null` (the end of history) is the oldest. */
export function olderAlertsCursor(current: string | null, incoming: string | null): string | null {
  if (current === null || incoming === null) return null;
  const value = (cursor: string): [number, number] | undefined => {
    const [at, id] = cursor.split(":").map(Number);
    return at !== undefined && id !== undefined && Number.isFinite(at) && Number.isFinite(id)
      ? [at, id]
      : undefined;
  };
  const was = value(current);
  const next = value(incoming);
  if (was === undefined || next === undefined) return current;
  return was[0] < next[0] || (was[0] === next[0] && was[1] <= next[1]) ? current : incoming;
}

/** Whether a refreshed page shares any alert with what is already loaded. */
function overlapsLoaded(current: readonly AlertRecord[], page: readonly AlertRecord[]): boolean {
  if (current.length === 0 || page.length === 0) return false;
  const ids = new Set(current.map((alert) => alert.id));
  return page.some((alert) => ids.has(alert.id));
}

export const RANGES = ["24h", "7d", "30d", "90d"] as const;
export type HistoryRange = (typeof RANGES)[number];
const RANGE_MS: Record<HistoryRange, number> = {
  "24h": 86_400_000,
  "7d": 7 * 86_400_000,
  "30d": 30 * 86_400_000,
  "90d": 90 * 86_400_000,
};

/** What the history shows: the least level, one device or all, and how far back they started. */
export interface HistoryQuery {
  min: EventLevel | null;
  node: number | null;
  range: HistoryRange;
}

/** The URL's parameters (`?tab=history&min=warning&node=3&range=30d`) as a query. */
export function parseHistory(params: {
  min?: string | undefined;
  node?: string | undefined;
  range?: string | undefined;
}): HistoryQuery {
  const node = Number(params.node);
  return {
    min: isLevel(params.min) ? params.min : null,
    node: Number.isInteger(node) && node > 0 ? node : null,
    range: (RANGES as readonly string[]).includes(params.range ?? "")
      ? (params.range as HistoryRange)
      : "7d",
  };
}

/** The filter `GET v1/alerts` takes for `query`, as of `now`. */
export function filterOf(query: HistoryQuery, now: number): AlertFilter {
  return {
    active: false,
    min: query.min,
    nodes: query.node === null ? [] : [query.node],
    rules: [],
    from: now - RANGE_MS[query.range],
    to: null,
  };
}

/** Whether `alert` passes `filter`, as the store decides (`AlertFilter::admits`). */
export function admits(filter: AlertFilter, alert: AlertRecord): boolean {
  const rank = (level: EventLevel) => LEVELS.indexOf(level);
  return (
    (!filter.active || alert.resolved_at === null) &&
    (filter.min === null || rank(alert.level) <= rank(filter.min)) &&
    (filter.nodes.length === 0 || (alert.node !== null && filter.nodes.includes(alert.node))) &&
    (filter.rules.length === 0 || filter.rules.includes(alert.rule)) &&
    (filter.from === null || alert.started_at >= filter.from) &&
    (filter.to === null || alert.started_at < filter.to)
  );
}

/** `incoming` merged into `current` (newest first): a known id is replaced, a new one placed. */
export function mergeAlerts(
  current: readonly AlertRecord[],
  incoming: readonly AlertRecord[],
): AlertRecord[] {
  if (incoming.length === 0) return current as AlertRecord[];
  const byId = new Map(current.map((alert) => [alert.id, alert]));
  for (const alert of incoming) byId.set(alert.id, alert);
  return [...byId.values()].sort(compareAlerts);
}

type Status = "loading" | "ready" | "failed";

interface HistoryState {
  key: string;
  alerts: readonly AlertRecord[];
  next: string | null;
  status: Status;
  stale: boolean;
  older: "idle" | "loading" | "failed";
}

export interface AlertHistory {
  alerts(): readonly AlertRecord[];
  status(): Status;
  hasOlder(): boolean;
  capped(): boolean;
  olderStatus(): "idle" | "loading" | "failed";
  /** The last reconnect read failed: what is shown may lag behind the controller. */
  stale(): boolean;
  loadOlder(): void;
  retry(): void;
}

interface Session {
  key: string;
  controller: AbortController;
  filter: AlertFilter;
  /** Arrivals before the first page came. */
  early: AlertRecord[] | undefined;
  initialReading: boolean;
  /** Snapshots seen; a later one means the socket reconnected and some alerts may have resolved. */
  snapshots: number;
  /** Active alert ids from the latest snapshot, while a refresh is pending. */
  active: Set<number> | undefined;
  refreshing: boolean;
  /** Live arrivals during a reconnect refresh, replayed after the page merges. */
  pending: AlertRecord[] | undefined;
  retryTimer: ReturnType<typeof setTimeout> | undefined;
  retryAttempt: number;
}

/** The alerts `query` finds, kept current by the `alerts` topic, while the caller lives. */
export function createAlertHistory(live: Live, query: () => HistoryQuery): AlertHistory {
  const key = createMemo(() => JSON.stringify(query()));
  const [state, setState] = createSignal<HistoryState | undefined>();
  const [attempt, setAttempt] = createSignal(0);
  let session: Session | undefined;

  const current = () => {
    const value = state();
    return value?.key === key() ? value : undefined;
  };
  const patch = (s: Session, change: (state: HistoryState) => Partial<HistoryState>) => {
    if (session !== s || s.controller.signal.aborted) return;
    setState((prev) => {
      const base: HistoryState =
        prev?.key === s.key
          ? prev
          : { key: s.key, alerts: [], next: null, status: "loading", stale: false, older: "idle" };
      return { ...base, ...change(base) };
    });
  };
  const buffer = (list: AlertRecord[], incoming: readonly AlertRecord[]) => {
    list.push(...incoming);
    if (list.length > MAX_ALERTS) list.splice(0, list.length - MAX_ALERTS);
  };
  const clearRetry = (s: Session) => {
    if (s.retryTimer !== undefined) {
      clearTimeout(s.retryTimer);
      s.retryTimer = undefined;
    }
  };
  const arrive = (s: Session, incoming: readonly AlertRecord[]) => {
    const admitted = incoming.filter((alert) => admits(s.filter, alert));
    if (s.early !== undefined) {
      buffer(s.early, admitted);
      return;
    }
    if (admitted.length === 0) return;
    if (s.pending !== undefined) {
      buffer(s.pending, admitted);
      return;
    }
    patch(s, (st) => ({ alerts: mergeAlerts(st.alerts, admitted).slice(0, MAX_ALERTS) }));
  };

  /**
   * Reads the newest page again after a reconnect. A snapshot carries only the alerts still
   * firing, so alerts that resolved while the socket was away would otherwise stay firing here:
   * merging the new page replaces them with their resolved records, and any unresolved record the
   * full active snapshot no longer names is dropped (the page did not cover it). Live arrivals
   * during the read are buffered and replayed afterwards, so the older page and the snapshot's
   * active set never overwrite or drop them.
   */
  const scheduleRetry = (s: Session) => {
    if (s.retryTimer !== undefined || s.retryAttempt >= RETRY_LIMIT) return;
    s.retryAttempt += 1;
    const delay = Math.min(RETRY_MAX_MS, RETRY_BASE_MS * 2 ** (s.retryAttempt - 1));
    s.retryTimer = setTimeout(() => {
      s.retryTimer = undefined;
      if (session === s && !s.controller.signal.aborted && !s.refreshing) void refresh(s);
    }, delay);
  };

  const readInitial = async (s: Session) => {
    if (s.initialReading) return;
    s.initialReading = true;
    try {
      const page = await api.alerts.page(s.filter, null, PAGE, s.controller.signal);
      if (session !== s || s.controller.signal.aborted) return;
      const early = s.early ?? [];
      s.early = undefined;
      const reconciled =
        s.active === undefined
          ? page.alerts
          : page.alerts.filter(
              (alert) => alert.resolved_at !== null || s.active?.has(alert.id) !== false,
            );
      patch(s, () => ({
        alerts: reconciled.slice(0, MAX_ALERTS),
        next: page.next,
        status: "ready",
        stale: false,
      }));
      arrive(s, early);
    } catch {
      if (session !== s || s.controller.signal.aborted) return;
      patch(s, () => ({ status: "failed" }));
    } finally {
      s.initialReading = false;
    }
  };

  const refresh = async (s: Session) => {
    if (s.refreshing) return;
    clearRetry(s);
    s.refreshing = true;
    s.pending = [];
    try {
      const page = await api.alerts.page(s.filter, null, PAGE, s.controller.signal);
      if (session !== s || s.controller.signal.aborted) return;
      clearRetry(s);
      s.retryAttempt = 0;
      const pending = s.pending ?? [];
      s.pending = undefined;
      const active = s.active;
      patch(s, (now) => {
        const merged = mergeAlerts(now.alerts, page.alerts);
        const reconciled =
          active === undefined
            ? merged
            : merged.filter((alert) => alert.resolved_at !== null || active.has(alert.id));
        let next: string | null;
        if (page.alerts.length === 0) {
          next = now.next;
        } else if (now.alerts.length === 0) {
          next = page.next;
        } else if (overlapsLoaded(now.alerts, page.alerts)) {
          next = olderAlertsCursor(now.next, page.next);
        } else {
          // The refreshed page starts above everything loaded: alerts between its oldest and
          // what is shown may be missing, so older reads must start at the page's cursor
          // (deduplicating what is already loaded) rather than skipping the gap.
          next = page.next;
        }
        return {
          alerts: reconciled.slice(0, MAX_ALERTS),
          next,
          stale: false,
        };
      });
      if (pending.length > 0) arrive(s, pending);
    } catch {
      if (session !== s || s.controller.signal.aborted) return;
      // Keep what is shown, mark it stale, and retry a few times with backoff.
      patch(s, () => ({ stale: true }));
      scheduleRetry(s);
    } finally {
      const pending = s.pending;
      s.pending = undefined;
      s.refreshing = false;
      if (session === s && !s.controller.signal.aborted && pending && pending.length > 0) {
        arrive(s, pending);
      }
    }
  };

  createEffect(
    () => [key(), attempt()] as const,
    ([text]) => {
      const s: Session = {
        key: text,
        controller: new AbortController(),
        filter: filterOf(JSON.parse(text) as HistoryQuery, Date.now()),
        early: [],
        initialReading: false,
        snapshots: 0,
        active: undefined,
        refreshing: false,
        pending: undefined,
        retryTimer: undefined,
        retryAttempt: 0,
      };
      session = s;
      const unsubscribe = live.socket.subscribe(TOPIC, (message: ServerMessage) => {
        if (message.type === "alerts_snapshot") {
          s.snapshots += 1;
          s.active = new Set(message.alerts.map((alert) => alert.id));
          // The first snapshot answers the initial subscription; after a reconnect, read the
          // stored page again to reconcile alerts whose state changed while disconnected.
          if (s.snapshots > 1) {
            if (s.early === undefined) {
              s.retryAttempt = 0;
              void refresh(s);
            } else if (current()?.status === "failed") {
              // The initial read failed while the socket stayed up: a reconnect snapshot catches
              // it up, flushing the arrivals buffered in `early` once the first page lands.
              patch(s, () => ({ status: "loading" }));
              void readInitial(s);
            }
          }
          arrive(s, message.alerts);
        } else if (message.type === "alerts_delta") {
          arrive(s, message.alerts);
        }
      });
      void readInitial(s);
      return () => {
        clearRetry(s);
        s.controller.abort();
        unsubscribe();
        if (session === s) session = undefined;
      };
    },
  );

  return {
    alerts: () => current()?.alerts ?? [],
    status: () => current()?.status ?? "loading",
    hasOlder: () => {
      const st = current();
      return st !== undefined && st.next !== null && st.alerts.length < MAX_ALERTS;
    },
    capped: () => {
      const st = current();
      return st !== undefined && st.next !== null && st.alerts.length >= MAX_ALERTS;
    },
    stale: () => current()?.stale ?? false,
    olderStatus: () => current()?.older ?? "idle",
    loadOlder: () => {
      const s = session;
      const st = current();
      if (s === undefined || st === undefined || st.status !== "ready") return;
      if (st.next === null || st.older === "loading" || st.alerts.length >= MAX_ALERTS) return;
      const before = st.next;
      patch(s, () => ({ older: "loading" }));
      api.alerts.page(s.filter, before, PAGE, s.controller.signal).then(
        (page) =>
          patch(s, (now) =>
            now.next === before
              ? {
                  alerts: mergeAlerts(now.alerts, page.alerts).slice(0, MAX_ALERTS),
                  next: page.next,
                  older: "idle",
                }
              : { older: "idle" },
          ),
        () => patch(s, () => ({ older: "failed" })),
      );
    },
    retry: () => {
      const s = session;
      const st = current();
      if (s && st?.status === "failed") {
        patch(s, () => ({ status: "loading" }));
        void readInitial(s);
        return;
      }
      if (s && st?.stale) {
        s.retryAttempt = 0;
        clearRetry(s);
        void refresh(s);
        return;
      }
      setAttempt((n) => n + 1);
    },
  };
}
