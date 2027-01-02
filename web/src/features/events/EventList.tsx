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
  Show,
  untrack,
} from "solid-js";
import type { EventRecord } from "../../api/gen/EventRecord";
import * as strings from "../../lib/strings";
import { scrollListByKey } from "../../ui/virtualScroll";

/** Above this many events the list renders only the rows in view (ui.md: 200). */
export const VIRTUALIZE_ABOVE = 200;
/** Estimated height of one row, for keyboard scrolling. */
const ROW_ESTIMATE = 52;

export interface EventDay {
  day: string;
  label: string;
  events: EventRecord[];
}

/** The keyed list of one day heading and its events, in order. */
function keysOf(days: readonly EventDay[]): string[] {
  return days.flatMap((group) => [
    `day:${group.day}`,
    ...group.events.map((event) => `event:${event.id}`),
  ]);
}

/**
 * A stable view of one event, so a keyed row keeps its DOM and focus across updates: every field
 * read looks up the latest record of that id, so a folded repeat (same id, new count and
 * `last_at`) refreshes the row's reactive contents in place.
 */
function liveEvent(read: () => EventRecord | undefined): EventRecord {
  return new Proxy({} as EventRecord, {
    get(_target, property) {
      const current = read();
      if (!current) return undefined;
      const value = Reflect.get(current, property);
      return typeof value === "function" ? value.bind(current) : value;
    },
  });
}

/**
 * Long event lists: day headings and event rows as one virtualized list, so a 5,000-event feed
 * keeps only the visible rows in the DOM while each event row keeps its identity.
 */
export function EventList(props: {
  days: readonly EventDay[];
  row: (event: EventRecord, ref?: (el: HTMLLIElement) => void) => JSX.Element;
}) {
  const itemKeys = createMemo(() => keysOf(props.days));
  const dayLabels = createMemo<Map<string, string>>(
    () => new Map(props.days.map((group) => [`day:${group.day}`, group.label] as const)),
  );
  const events = createMemo<Map<string, EventRecord>>(
    () =>
      new Map(
        props.days.flatMap((group) =>
          group.events.map((event) => [`event:${event.id}`, event] as const),
        ),
      ),
  );
  const [scroller, setScroller] = createSignal<HTMLElement>();
  const [virtualItems, setVirtualItems] = createSignal<VirtualItem[]>([]);
  const [total, setTotal] = createSignal(0);
  let scrollElement: HTMLElement | undefined;
  let keys: readonly string[] = untrack(() => itemKeys());
  const sync = (instance: Virtualizer<HTMLElement, Element>) => {
    setVirtualItems(instance.getVirtualItems());
    setTotal(instance.getTotalSize());
  };
  const virtualizer = new Virtualizer<HTMLElement, Element>({
    count: keys.length,
    getScrollElement: () => scrollElement ?? null,
    estimateSize: () => 52,
    getItemKey: (index) => keys[index] ?? index,
    overscan: 12,
    observeElementRect,
    observeElementOffset,
    scrollToFn: elementScroll,
    onChange: sync,
  });
  createEffect(scroller, (element) => {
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
    () => itemKeys(),
    (next) => {
      if (next.length === keys.length && next.every((key, i) => key === keys[i])) return;
      keys = next;
      virtualizer.setOptions({ ...virtualizer.options, count: next.length });
      virtualizer._willUpdate();
      sync(virtualizer);
    },
    { defer: true },
  );
  const before = () => virtualItems()[0]?.start ?? 0;
  const after = () => total() - (virtualItems().at(-1)?.end ?? 0);
  const hintId = createUniqueId();
  return (
    <>
      <section
        ref={setScroller}
        aria-label={strings.events.list}
        aria-describedby={hintId}
        // biome-ignore lint/a11y/noNoninteractiveTabindex: a virtualized list must be scrollable by keyboard (WCAG 2.1.1).
        tabindex={0}
        onKeyDown={(event) => scrollListByKey(event, ROW_ESTIMATE)}
        class="max-h-[70vh] overflow-auto overscroll-contain [overflow-anchor:none] focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-accent"
      >
        <ul
          aria-label={strings.events.list}
          style={{ "padding-top": `${before()}px`, "padding-bottom": `${after()}px` }}
        >
          <For each={virtualItems()} keyed={(item) => item.key}>
            {(item) => {
              const key = untrack(() => String(item().key));
              if (key.startsWith("day:")) {
                const label = createMemo(() => dayLabels().get(key));
                return (
                  <Show when={label()}>
                    {(text) => (
                      <li
                        data-index={item().index}
                        aria-setsize={itemKeys().length}
                        aria-posinset={item().index + 1}
                        ref={(el) => virtualizer.measureElement(el)}
                        class="list-none border-edge/60 border-b bg-surface/95 px-4 py-1.5 font-medium text-fg-subtle text-xs uppercase tracking-wide"
                      >
                        <h2>{text()}</h2>
                      </li>
                    )}
                  </Show>
                );
              }
              const event = createMemo(() => events().get(key));
              const live = liveEvent(event);
              const [row, setRow] = createSignal<HTMLLIElement>();
              const measure = (el: HTMLLIElement | undefined) => setRow(el);
              let measuredIndex: number | undefined;
              createEffect(
                () => [row(), item().index, itemKeys().length] as const,
                ([element, index, size]) => {
                  if (!element) return;
                  element.setAttribute("aria-setsize", String(size));
                  element.setAttribute("aria-posinset", String(index + 1));
                  if (measuredIndex === index) return;
                  measuredIndex = index;
                  element.dataset.index = String(index);
                  virtualizer.measureElement(element);
                },
              );
              // Show's callback parameter keeps the row untracked: the stable `live` view
              // refreshes its reactive contents in place instead of replacing the row.
              return <Show when={event()}>{(_found) => <>{props.row(live, measure)}</>}</Show>;
            }}
          </For>
        </ul>
      </section>
      <p id={hintId} class="sr-only">
        {strings.events.scrollHint}
      </p>
    </>
  );
}
