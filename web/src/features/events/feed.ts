/**
 * The page's events: stored pages from `GET v1/events`, newest first, and for a live range what
 * the WS topic `events` announces after them, new or folded (a fold replaces its record, which
 * keeps its place by when it first happened).
 */
import { createEffect, createMemo, createSignal } from "solid-js";
import type { EventRecord } from "../../api/gen/EventRecord";
import type { ServerMessage } from "../../api/gen/ServerMessage";
import { api } from "../../lib/api";
import { admits } from "../../lib/events";
import type { Live } from "../../lib/live";
import { type EventQuery, isLive, topicOf, windowOf } from "./query";

/** Events per page read. */
export const PAGE = 100;
/** The most events the page keeps; narrower filters reach further back. */
export const MAX_EVENTS = 5_000;
/** A failed reconnect read retries a few times with backoff, then waits for Retry. */
const RETRY_BASE_MS = 1_000;
const RETRY_MAX_MS = 30_000;
const RETRY_LIMIT = 5;

/** Newest first: by when it happened, then by when it was recorded. */
export function compareEvents(a: EventRecord, b: EventRecord): number {
  return b.at - a.at || b.id - a.id;
}

/** `incoming` merged into `current` (newest first): a known id is replaced, a new one placed. */
export function mergeEvents(
  current: readonly EventRecord[],
  incoming: readonly EventRecord[],
): EventRecord[] {
  if (incoming.length === 0) return current as EventRecord[];
  const unique = [...new Map(incoming.map((event) => [event.id, event])).values()];
  if (current.length === 0) return unique.sort(compareEvents);
  // The common live cases avoid rebuilding and sorting the whole list: all arrivals are newer
  // than what is shown, or they only fold existing records by id (which keeps their place).
  const first = current[0] as EventRecord;
  if (unique.every((event) => compareEvents(event, first) <= 0)) {
    // A fold of the newest event may still be among them.
    const byId = new Map(unique.map((event) => [event.id, event]));
    const next = new Array<EventRecord>(current.length);
    let changed = false;
    for (let i = 0; i < current.length; i++) {
      const event = current[i] as EventRecord;
      const update = byId.get(event.id);
      if (update) {
        byId.delete(event.id);
        next[i] = update;
        if (update !== event) changed = true;
      } else {
        next[i] = event;
      }
    }
    if (byId.size === 0) return changed ? next : (current as EventRecord[]);
    const fresh = [...byId.values()].sort(compareEvents);
    return [...fresh, ...next];
  }
  const knownIds = new Set(current.map((event) => event.id));
  if (unique.every((event) => knownIds.has(event.id))) {
    const byId = new Map(unique.map((event) => [event.id, event]));
    let changed = false;
    const next = current.map((event) => {
      const update = byId.get(event.id) ?? event;
      if (update !== event) changed = true;
      return update;
    });
    return changed ? next : (current as EventRecord[]);
  }
  const byId = new Map(current.map((event) => [event.id, event]));
  for (const event of unique) byId.set(event.id, event);
  return [...byId.values()].sort(compareEvents);
}

type Status = "loading" | "ready" | "failed";

interface FeedState {
  key: string;
  events: readonly EventRecord[];
  next: string | null;
  status: Status;
  stale: boolean;
  older: "idle" | "loading" | "failed";
}

export interface EventFeed {
  events(): readonly EventRecord[];
  status(): Status;
  hasOlder(): boolean;
  capped(): boolean;
  olderStatus(): "idle" | "loading" | "failed";
  loadOlder(): void;
  live(): boolean;
  /** The last reconnect read failed: what is shown may lag behind the controller. */
  stale(): boolean;
  retry(): void;
}

interface Session {
  key: string;
  controller: AbortController;
  query: EventQuery;
  window: { from: number; to: number | null };
  /** Arrivals before the first page came. */
  early: EventRecord[] | undefined;
  initialReading: boolean;
  /** The newest event shown before a reconnect, to tell whether the new page overlaps it. */
  reconnectNewest: EventRecord | undefined;
  snapshots: number;
  /** Live arrivals during a reconnect read, replayed after the page merges. */
  pending: EventRecord[] | undefined;
  refreshing: boolean;
  retryTimer: ReturnType<typeof setTimeout> | undefined;
  retryAttempt: number;
}

/** The events `query` finds, live while its range is, for as long as the caller lives. */
export function createEventFeed(live: Live, query: () => EventQuery): EventFeed {
  const key = createMemo(() => JSON.stringify(query()));
  const [state, setState] = createSignal<FeedState | undefined>();
  const [attempt, setAttempt] = createSignal(0);
  let session: Session | undefined;

  const current = () => {
    const value = state();
    return value?.key === key() ? value : undefined;
  };
  const patch = (s: Session, change: (state: FeedState) => Partial<FeedState>) => {
    if (session !== s || s.controller.signal.aborted) return;
    setState((prev) => {
      const base: FeedState =
        prev?.key === s.key
          ? prev
          : { key: s.key, events: [], next: null, status: "loading", stale: false, older: "idle" };
      return { ...base, ...change(base) };
    });
  };
  const filterOf = (s: Session) => ({ ...s.query.filter, ...s.window });
  const admitted = (s: Session, events: readonly EventRecord[]) =>
    events.filter((event) => admits(filterOf(s), event));

  const buffer = (list: EventRecord[], incoming: readonly EventRecord[]) => {
    list.push(...incoming);
    // Keep the buffer bounded: a failed read never lets live arrivals grow without end.
    if (list.length > MAX_EVENTS) list.splice(0, list.length - MAX_EVENTS);
  };
  const clearRetry = (s: Session) => {
    if (s.retryTimer !== undefined) {
      clearTimeout(s.retryTimer);
      s.retryTimer = undefined;
    }
  };
  const scheduleRetry = (s: Session) => {
    if (s.retryTimer !== undefined || s.retryAttempt >= RETRY_LIMIT) return;
    s.retryAttempt += 1;
    const delay = Math.min(RETRY_MAX_MS, RETRY_BASE_MS * 2 ** (s.retryAttempt - 1));
    s.retryTimer = setTimeout(() => {
      s.retryTimer = undefined;
      if (session === s && !s.controller.signal.aborted && !s.refreshing) void read(s, true);
    }, delay);
  };
  const arrive = (s: Session, incoming: readonly EventRecord[]) => {
    if (s.early !== undefined) {
      buffer(s.early, incoming);
      return;
    }
    if (incoming.length === 0) return;
    if (s.pending !== undefined) {
      buffer(s.pending, incoming);
      return;
    }
    patch(s, (st) => {
      const merged = mergeEvents(st.events, incoming);
      if (merged.length <= MAX_EVENTS) return { events: merged };
      const kept = merged.slice(0, MAX_EVENTS);
      const last = kept.at(-1);
      return { events: kept, next: last ? `${last.at}:${last.id}` : st.next };
    });
  };

  /** Reads the newest page: the first time, or again after a reconnect (which may miss some). */
  const read = async (s: Session, again: boolean) => {
    if (again) {
      if (s.refreshing) return;
      clearRetry(s);
      s.refreshing = true;
      s.pending = [];
    } else {
      if (s.initialReading) return;
      s.initialReading = true;
    }
    try {
      const page = await api.events.page(filterOf(s), null, PAGE, s.controller.signal);
      if (session !== s || s.controller.signal.aborted) return;
      if (again) {
        // Like the logs tail: a reconnect can miss more than the snapshot carries. When the
        // oldest event on the new page is still newer than the newest shown before the
        // reconnect, there is a gap: replace what is shown rather than silently leaving the
        // missing events out. Live arrivals buffered during the read are replayed after it, so
        // the older page never overwrites or drops them.
        clearRetry(s);
        s.retryAttempt = 0;
        const pending = s.pending ?? [];
        s.pending = undefined;
        const newest = s.reconnectNewest ?? current()?.events[0];
        s.reconnectNewest = undefined;
        const oldest = page.events.at(-1);
        const gap =
          page.next !== null &&
          newest !== undefined &&
          oldest !== undefined &&
          compareEvents(oldest, newest) < 0;
        if (gap) {
          patch(s, () => {
            const kept = page.events.slice(0, MAX_EVENTS);
            return { events: kept, next: page.next, stale: false };
          });
        } else {
          patch(s, () => ({ stale: false }));
          arrive(s, page.events);
        }
        if (pending.length > 0) arrive(s, pending);
        return;
      }
      const early = s.early ?? [];
      s.early = undefined;
      patch(s, () => ({
        events: page.events.slice(0, MAX_EVENTS),
        next: page.next,
        status: "ready",
        stale: false,
      }));
      arrive(s, early);
    } catch {
      if (session !== s || s.controller.signal.aborted) return;
      if (again) {
        patch(s, () => ({ stale: true }));
        scheduleRetry(s);
      } else {
        patch(s, () => ({ status: "failed" }));
      }
    } finally {
      if (again) {
        const pending = s.pending;
        s.pending = undefined;
        s.refreshing = false;
        if (session === s && !s.controller.signal.aborted && pending && pending.length > 0) {
          arrive(s, pending);
        }
      } else {
        s.initialReading = false;
      }
    }
  };

  createEffect(
    () => [key(), attempt()] as const,
    ([text]) => {
      const parsed = JSON.parse(text) as EventQuery;
      const s: Session = {
        key: text,
        controller: new AbortController(),
        query: parsed,
        window: windowOf(parsed.range, Date.now()),
        early: [],
        initialReading: false,
        reconnectNewest: undefined,
        snapshots: 0,
        pending: undefined,
        refreshing: false,
        retryTimer: undefined,
        retryAttempt: 0,
      };
      session = s;
      const onMessage = (message: ServerMessage) => {
        if (message.type === "events_snapshot") {
          s.snapshots += 1;
          if (s.snapshots > 1) {
            if (s.early === undefined) {
              // Remember the newest event before merging this snapshot: the API read below uses
              // it to recognise a gap that the snapshot's own newest events would hide.
              s.reconnectNewest = current()?.events[0] ?? s.reconnectNewest;
              s.retryAttempt = 0;
              void read(s, true);
            } else if (current()?.status === "failed") {
              // The initial read failed while the socket was up: a reconnect snapshot catches it
              // up, flushing the arrivals buffered in `early` once the first page lands.
              patch(s, () => ({ status: "loading" }));
              void read(s, false);
            }
          }
          arrive(s, admitted(s, message.events));
        } else if (message.type === "events_delta") {
          arrive(s, admitted(s, message.events));
        }
      };
      const unsubscribe = isLive(parsed.range)
        ? live.socket.subscribe(topicOf(parsed.filter), onMessage)
        : undefined;
      void read(s, false);
      return () => {
        clearRetry(s);
        s.controller.abort();
        unsubscribe?.();
        if (session === s) session = undefined;
      };
    },
  );

  return {
    events: () => current()?.events ?? [],
    status: () => current()?.status ?? "loading",
    hasOlder: () => {
      const st = current();
      return st !== undefined && st.next !== null && st.events.length < MAX_EVENTS;
    },
    capped: () => {
      const st = current();
      return st !== undefined && st.next !== null && st.events.length >= MAX_EVENTS;
    },
    stale: () => current()?.stale ?? false,
    olderStatus: () => current()?.older ?? "idle",
    loadOlder: () => {
      const s = session;
      const st = current();
      if (s === undefined || st === undefined || st.status !== "ready") return;
      if (st.next === null || st.older === "loading" || st.events.length >= MAX_EVENTS) return;
      const before = st.next;
      patch(s, () => ({ older: "loading" }));
      api.events.page(filterOf(s), before, PAGE, s.controller.signal).then(
        (page) =>
          patch(s, (now) =>
            now.next === before
              ? { events: mergeEvents(now.events, page.events), next: page.next, older: "idle" }
              : { older: "idle" },
          ),
        () => patch(s, () => ({ older: "failed" })),
      );
    },
    live: () => isLive(query().range),
    retry: () => {
      const s = session;
      const st = current();
      if (s && st?.status === "failed") {
        patch(s, () => ({ status: "loading" }));
        void read(s, false);
        return;
      }
      if (s && st?.stale) {
        s.retryAttempt = 0;
        clearRetry(s);
        void read(s, true);
        return;
      }
      setAttempt((n) => n + 1);
    },
  };
}
