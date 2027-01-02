import type { JSX } from "@solidjs/web";
import {
  elementScroll,
  observeElementOffset,
  observeElementRect,
  type VirtualItem,
  Virtualizer,
} from "@tanstack/virtual-core";
import {
  createEffect,
  createMemo,
  createSignal,
  createUniqueId,
  For,
  onSettled,
  Show,
  untrack,
} from "solid-js";
import type { LogRecord } from "../../api/gen/LogRecord";
import { scrollListByKey } from "../../ui/virtualScroll";
import * as strings from "./strings";

/** Above this many entries only those in view are rendered (ui.md: 200). */
const VIRTUALIZE_ABOVE = 200;
/** Estimated height of one row, for keyboard scrolling. */
const ROW_ESTIMATE = 31;
/** Within this many pixels of the top, the reader follows new entries. */
const TOP = 8;

export interface LogListProps {
  records: readonly LogRecord[];
  row: (record: LogRecord) => JSX.Element;
  /** The reader scrolled to the newest entries (`true`) or away from them. */
  onFollow: (following: boolean) => void;
  /** The end of the list came into view: read older entries. */
  onEnd: () => void;
  /** Hands the page a way to scroll back to the newest entries. */
  controls?: (controls: { toTop: () => void }) => void;
  /** What follows the last entry: loading, the end, or a button for more. */
  footer: JSX.Element;
  empty: JSX.Element;
}

/**
 * The entries, newest first, in a scroll box of their own. Scrolling down stops following the
 * newest; the end of the list asks for older entries.
 */
export function LogList(props: LogListProps) {
  const [scroller, setScroller] = createSignal<HTMLElement>();
  const [sentinel, setSentinel] = createSignal<HTMLDivElement>();
  const virtual = () => props.records.length > VIRTUALIZE_ABOVE;

  onSettled(() => {
    untrack(() => props.controls)?.({
      toTop: () => {
        const element = scroller();
        if (element) element.scrollTop = 0;
      },
    });
  });
  createEffect(
    () => [sentinel(), scroller()] as const,
    ([element, root]) => {
      if (!element || !root || typeof IntersectionObserver === "undefined") return;
      const observer = new IntersectionObserver(
        (entries) => {
          if (entries.some((entry) => entry.isIntersecting)) props.onEnd();
        },
        { root, rootMargin: "400px 0px" },
      );
      observer.observe(element);
      return () => observer.disconnect();
    },
  );

  const hintId = createUniqueId();
  return (
    <>
      <section
        ref={setScroller}
        aria-label={virtual() ? strings.logs.list : undefined}
        aria-describedby={virtual() ? hintId : undefined}
        tabindex={virtual() ? 0 : undefined}
        onKeyDown={(event) => {
          if (virtual()) scrollListByKey(event, ROW_ESTIMATE);
        }}
        onScroll={(event) => props.onFollow(event.currentTarget.scrollTop <= TOP)}
        class={[
          "relative h-[max(24rem,calc(100dvh-24rem))] overflow-auto overscroll-contain [overflow-anchor:none]",
          virtual() &&
            "focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-accent",
        ]}
      >
        <Show when={props.records.length > 0} fallback={props.empty}>
          <Show when={virtual()} fallback={<PlainRows {...props} />}>
            <VirtualRows {...props} scroller={scroller} />
          </Show>
          <div ref={setSentinel}>{props.footer}</div>
        </Show>
      </section>
      <Show when={virtual()}>
        <p id={hintId} class="sr-only">
          {strings.logs.scrollHint}
        </p>
      </Show>
    </>
  );
}

function PlainRows(props: LogListProps) {
  return (
    <ul aria-label={strings.logs.list}>
      <For each={props.records} keyed={(record) => record.id}>
        {(record) => <li>{props.row(record())}</li>}
      </For>
    </ul>
  );
}

function VirtualRows(props: LogListProps & { scroller: () => HTMLElement | undefined }) {
  const [items, setItems] = createSignal<VirtualItem[]>([]);
  const [total, setTotal] = createSignal(0);
  /** The record each keyed virtual item shows, looked up by id rather than its shifting index. */
  const byId = createMemo(() => new Map(props.records.map((record) => [record.id, record])));
  let scrollElement: HTMLElement | undefined;
  let keys: readonly number[] = untrack(() => props.records.map((record) => record.id));
  const sync = (instance: Virtualizer<HTMLElement, HTMLLIElement>) => {
    setItems(instance.getVirtualItems());
    setTotal(instance.getTotalSize());
  };
  const virtualizer = new Virtualizer<HTMLElement, HTMLLIElement>({
    count: keys.length,
    getScrollElement: () => scrollElement ?? null,
    estimateSize: () => 31,
    getItemKey: (index) => keys[index] ?? index,
    overscan: 15,
    observeElementRect,
    observeElementOffset,
    scrollToFn: elementScroll,
    onChange: sync,
  });
  // Mount once the scroll box is in the DOM: onSettled can run before refs are set (D-045).
  createEffect(props.scroller, (element) => {
    scrollElement = element;
    if (!element) return;
    const cleanup = virtualizer._didMount();
    virtualizer._willUpdate();
    sync(virtualizer);
    return () => {
      scrollElement = undefined;
      cleanup?.();
    };
  });
  createEffect(
    () => props.records.map((record) => record.id),
    (next) => {
      if (next.length === keys.length && next.every((key, i) => key === keys[i])) return;
      keys = next;
      virtualizer.setOptions({ ...virtualizer.options, count: next.length });
      virtualizer._willUpdate();
      sync(virtualizer);
    },
    { defer: true },
  );
  const before = () => items()[0]?.start ?? 0;
  const after = () => total() - (items().at(-1)?.end ?? 0);
  return (
    <ul
      aria-label={strings.logs.list}
      style={{ "padding-top": `${before()}px`, "padding-bottom": `${after()}px` }}
    >
      <For each={items()} keyed={(item) => item.key}>
        {(item) => {
          const record = createMemo(() => byId().get(item().key as number));
          return (
            <Show when={record()}>
              {(found) => (
                <li
                  data-index={item().index}
                  aria-setsize={props.records.length}
                  aria-posinset={item().index + 1}
                  ref={(el) => virtualizer.measureElement(el)}
                >
                  {props.row(found())}
                </li>
              )}
            </Show>
          );
        }}
      </For>
    </ul>
  );
}
