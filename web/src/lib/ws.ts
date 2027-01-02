import { type Accessor, createSignal } from "solid-js";
import type { ClientMessage } from "../api/gen/ClientMessage";
import type { ServerMessage } from "../api/gen/ServerMessage";
import * as strings from "./strings";

/** `connecting` until the first open, then `open`, or `reconnecting` after a drop. */
export type SocketState = "connecting" | "open" | "reconnecting";

export type MessageHandler = (message: ServerMessage) => void;

/** A protocol or topic error the hub reported, or that the client refused locally. */
export interface SocketError {
  /** The topic it concerns, or `null` for a connection-level error. */
  topic: string | null;
  message: string;
}

export interface LiveSocketOptions {
  /** Defaults to `/api/v1/ws` on this page's host. */
  url?: string;
  /** The server closed the socket with 4401: the session ended (D-041). */
  onSessionEnded?: () => void;
  /** Runs `flush` once before the next frame; tests pass a synchronous one. */
  schedule?: (flush: () => void) => void;
  /** A protocol or topic error arrived (or a subscribe hit the topic cap). */
  onError?: (error: SocketError) => void;
}

/** The close code the hub sends when the session behind a socket ends. */
export const SESSION_ENDED = 4401;
/** The most topics the hub keeps on one connection (`crates/api/src/ws/subs.rs`). */
export const MAX_TOPICS = 32;
/** The most messages replayed to a handler joining an already subscribed topic. */
export const REPLAY_CAP = 512;
/** The most replay payload kept per topic: 512 log deltas of 1,000 entries would be huge. */
export const REPLAY_BYTES = 256 * 1024;
/** Failed reconnect attempts before probing `/api/v1/auth` for a session that ended. */
export const AUTH_PROBE_AFTER = 3;
const NORMAL = 1000;
const MAX_BACKOFF_MS = 30_000;

/**
 * The next animation frame, or a second later at the latest: a hidden tab gets no frames, and its
 * messages must not pile up.
 */
function nextFrame(flush: () => void) {
  let done = false;
  const run = () => {
    if (done) return;
    done = true;
    cancelAnimationFrame(frame);
    clearTimeout(timer);
    flush();
  };
  const frame = requestAnimationFrame(run);
  const timer = setTimeout(run, 1000);
}

function defaultUrl() {
  const scheme = location.protocol === "https:" ? "wss" : "ws";
  return `${scheme}://${location.host}/api/v1/ws`;
}

/** A message that replaces the whole state of a topic (rather than patching it). */
function isSnapshot(message: ServerMessage): boolean {
  return message.type.endsWith("_snapshot") || message.type === "rf" || message.type === "config";
}

interface Replayed {
  message: ServerMessage;
  /** Its JSON payload length, to bound the replay's memory. */
  bytes: number;
}

interface TopicEntry {
  handlers: Set<MessageHandler>;
  /** The snapshot last seen for the topic and the messages since, replayed to late handlers. */
  replay: Replayed[];
  replayBytes: number;
  /** More arrived than the replay caps, or a frame was too big: a joining handler needs a snapshot. */
  overflow: boolean;
}

/**
 * The one WebSocket to the hub (D-041). Components subscribe to topics; the socket tells the hub
 * the whole set whenever it changes, reconnects with jittered backoff after a drop (the hub then
 * sends every snapshot again), and hands the messages that arrived to their topic's handlers once
 * per animation frame, so a burst of deltas costs one render.
 *
 * Topics are reference counted: a second handler joins the open topic and receives the cached
 * snapshot and deltas instead of a drop-and-readd resync. A topic is only released when its last
 * handler leaves, and the new topic set goes out immediately so an unsubscribe followed by a
 * subscribe in the same tick is seen by the hub in order.
 */
export class LiveSocket {
  readonly state: Accessor<SocketState>;
  readonly #setState: (state: SocketState) => void;
  /** The last protocol or topic error, for the shell to surface. */
  readonly lastError: Accessor<SocketError | null>;
  readonly #setError: (error: SocketError | null) => void;
  readonly #url: string;
  readonly #options: LiveSocketOptions;
  readonly #schedule: (flush: () => void) => void;
  readonly #topics = new Map<string, TopicEntry>();
  #ws: WebSocket | undefined;
  #queue: Replayed[] = [];
  #flushing = false;
  #subPending = false;
  #attempt = 0;
  #retry: ReturnType<typeof setTimeout> | undefined;
  #closed = false;
  #probing = false;

  constructor(options: LiveSocketOptions = {}) {
    const [state, setState] = createSignal<SocketState>("connecting");
    this.state = state;
    this.#setState = setState;
    const [lastError, setError] = createSignal<SocketError | null>(null);
    this.lastError = lastError;
    this.#setError = setError;
    this.#options = options;
    this.#url = options.url ?? defaultUrl();
    this.#schedule = options.schedule ?? nextFrame;
    this.#connect();
  }

  /** Receives the topic's messages, a snapshot first. Returns the function that unsubscribes. */
  subscribe(topic: string, handler: MessageHandler): () => void {
    let entry = this.#topics.get(topic);
    if (!entry) {
      if (this.#topics.size >= MAX_TOPICS) {
        // Never exceed the hub's cap: surface it instead of losing every topic on the server's 400.
        const error = { topic, message: strings.live.topicsCap(MAX_TOPICS) };
        queueMicrotask(() => this.#reportError(error));
        return () => {};
      }
      entry = { handlers: new Set(), replay: [], replayBytes: 0, overflow: false };
      this.#topics.set(topic, entry);
      entry.handlers.add(handler);
      // Additions are batched within a tick (one topic set when a page mounts); removals below
      // go out synchronously so an unsubscribe and resubscribe in one tick is never coalesced.
      this.#sendTopicsSoon();
      return () => this.#unsubscribe(topic, handler);
    }
    entry.handlers.add(handler);
    if (entry.overflow) this.resync(topic);
    else if (entry.replay.length > 0) {
      for (const { message } of [...entry.replay]) handler(message);
    }
    return () => this.#unsubscribe(topic, handler);
  }

  /** Asks the hub for a fresh snapshot of `topic`: a delta could not be applied. */
  resync(topic: string) {
    const entry = this.#topics.get(topic);
    if (!entry || this.#ws?.readyState !== WebSocket.OPEN) return;
    entry.replay = [];
    entry.replayBytes = 0;
    entry.overflow = false;
    this.#send({ sub: [...this.#topics.keys()].filter((t) => t !== topic) });
    this.#send({ sub: [...this.#topics.keys()] });
  }

  /** Clears the last protocol error after the shell showed it. */
  clearError() {
    this.#setError(null);
  }

  close() {
    this.#closed = true;
    clearTimeout(this.#retry);
    this.#ws?.close(NORMAL);
    this.#ws = undefined;
  }

  #unsubscribe(topic: string, handler: MessageHandler) {
    const entry = this.#topics.get(topic);
    if (!entry?.handlers.delete(handler) || entry.handlers.size > 0) return;
    this.#topics.delete(topic);
    // Sent immediately: a subscribe in the same tick then makes the hub resend its snapshot.
    this.#syncTopics();
  }

  #connect() {
    const ws = new WebSocket(this.#url);
    this.#ws = ws;
    ws.onopen = () => {
      this.#attempt = 0;
      this.#setState("open");
      this.#syncTopics();
    };
    ws.onmessage = (event) => {
      if (typeof event.data !== "string") return;
      this.#queue.push({
        message: JSON.parse(event.data) as ServerMessage,
        bytes: event.data.length,
      });
      if (!this.#flushing) {
        this.#flushing = true;
        this.#schedule(() => this.#flush());
      }
    };
    ws.onclose = (event) => {
      if (this.#ws !== ws || this.#closed) return;
      this.#ws = undefined;
      if (event.code === SESSION_ENDED) {
        this.#closed = true;
        this.#options.onSessionEnded?.();
        return;
      }
      this.#setState("reconnecting");
      // 1 s, 2 s, 4 s … up to 30 s, each between half and all of it.
      const failures = this.#attempt;
      const backoff = Math.min(MAX_BACKOFF_MS, 1000 * 2 ** this.#attempt);
      this.#attempt += 1;
      // Repeated handshake failures can mean the session expired while the controller was
      // unreachable: a socket close never carries a 401, so ask the auth endpoint.
      if (failures >= AUTH_PROBE_AFTER) void this.#probeSession();
      this.#retry = setTimeout(() => this.#connect(), backoff * (0.5 + Math.random() / 2));
    };
  }

  /** After repeated failed reconnects, end the session when `/api/v1/auth` says it is gone. */
  async #probeSession() {
    if (this.#probing || this.#closed) return;
    this.#probing = true;
    try {
      const response = await fetch("/api/v1/auth", {
        credentials: "same-origin",
        headers: { accept: "application/json" },
      });
      if (this.#closed) return;
      let ended = response.status === 401;
      if (!ended && response.ok) {
        const state = (await response.json().catch(() => undefined)) as
          | { user?: unknown }
          | undefined;
        if (state?.user === null) ended = true;
      }
      if (ended) {
        this.#closed = true;
        clearTimeout(this.#retry);
        const ws = this.#ws;
        this.#ws = undefined;
        ws?.close(NORMAL);
        this.#options.onSessionEnded?.();
      }
    } catch {
      // Offline or an interrupted probe: reconnecting keeps trying.
    } finally {
      this.#probing = false;
    }
  }

  #flush() {
    this.#flushing = false;
    const messages = this.#queue;
    this.#queue = [];
    for (const { message, bytes } of messages) {
      if (message.type === "error") {
        this.#reportError({ topic: message.topic, message: message.message });
        if (message.topic === null) continue;
      }
      if (message.topic === null) continue;
      const entry = this.#topics.get(message.topic);
      if (!entry) continue;
      if (message.type !== "error") {
        if (isSnapshot(message) || (entry.replay.length === 0 && !entry.overflow)) {
          if (bytes > REPLAY_BYTES) {
            entry.replay = [];
            entry.replayBytes = 0;
            entry.overflow = true;
          } else {
            entry.replay = [{ message, bytes }];
            entry.replayBytes = bytes;
            entry.overflow = false;
          }
        } else if (entry.overflow) {
          // Already too large to replay: the next handler asks for a fresh snapshot instead.
        } else if (entry.replay.length < REPLAY_CAP && entry.replayBytes + bytes <= REPLAY_BYTES) {
          entry.replay.push({ message, bytes });
          entry.replayBytes += bytes;
        } else {
          // Release the cached payload now: a joining handler will resync instead.
          entry.replay = [];
          entry.replayBytes = 0;
          entry.overflow = true;
        }
      }
      for (const handler of entry.handlers) handler(message);
    }
  }

  #reportError(error: SocketError) {
    this.#setError(error);
    this.#options.onError?.(error);
  }

  /** Sends the current topic set at once if the socket is open. */
  #syncTopics() {
    if (this.#ws?.readyState === WebSocket.OPEN) this.#send({ sub: [...this.#topics.keys()] });
  }

  /** Batches additions in one microtask so a page's mount sends one topic set, not one per topic. */
  #sendTopicsSoon() {
    if (this.#subPending) return;
    this.#subPending = true;
    queueMicrotask(() => {
      this.#subPending = false;
      this.#syncTopics();
    });
  }

  #send(message: ClientMessage) {
    this.#ws?.send(JSON.stringify(message));
  }
}
