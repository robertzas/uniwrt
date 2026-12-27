import type { JSX } from "@solidjs/web";
import {
  elementScroll,
  observeElementOffset,
  observeElementRect,
  type VirtualItem,
  Virtualizer,
} from "@tanstack/virtual-core";
import { createEffect, createMemo, createSignal, For, Show, untrack } from "solid-js";
import type { EventRecord } from "../../api/gen/EventRecord";
import * as strings from "../../lib/strings";

/** Above this many events the list renders only the rows in view (ui.md: 200). */
export const VIRTUALIZE_ABOVE = 200;

export interface EventDay {
  day: string;
  label: string;
  events: EventRecord[];
}

interface Item {
  key: string;
  day?: string;
  event?: EventRecord;
}

function flatten(days: readonly EventDay[]): Item[] {
  return days.flatMap((group) => [
    { key: `day:${group.day}`, day: group.label },
    ...group.events.map((event) => ({ key: `event:${event.id}`, event })),
  ]);
}

/**
 * Long event lists: day headings and event rows as one virtualized list, so a 5,000-event feed
 * keeps only the visible rows in the DOM while each event row keeps its identity.
 */
export function EventList(props: {
  days: readonly EventDay[];
  row: (event: EventRecord, ref?: (el: HTMLLIElement) => void) => JSX.Element;
}) {
  const items = createMemo(() => flatten(props.days));
  const [scroller, setScroller] = createSignal<HTMLDivElement>();
  const [virtualItems, setVirtualItems] = createSignal<VirtualItem[]>([]);
  const [total, setTotal] = createSignal(0);
  let scrollElement: HTMLDivElement | undefined;
  let keys: readonly string[] = untrack(() => items().map((item) => item.key));
  const sync = (instance: Virtualizer<HTMLDivElement, Element>) => {
    setVirtualItems(instance.getVirtualItems());
    setTotal(instance.getTotalSize());
  };
  const virtualizer = new Virtualizer<HTMLDivElement, Element>({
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
    () => items().map((item) => item.key),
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
  return (
    <div
      ref={setScroller}
      class="max-h-[70vh] overflow-auto overscroll-contain [overflow-anchor:none]"
    >
      <ul
        aria-label={strings.events.list}
        style={{ "padding-top": `${before()}px`, "padding-bottom": `${after()}px` }}
      >
        <For each={virtualItems()} keyed={(item) => item.key}>
          {(item) => {
            const current = createMemo(() => items()[item().index]);
            return (
              <Show when={current()} keyed>
                {(row) => (
                  <Show
                    when={row.day}
                    keyed
                    fallback={
                      <Show when={row.event} keyed>
                        {(event) => props.row(event, (el) => virtualizer.measureElement(el))}
                      </Show>
                    }
                  >
                    {(label) => (
                      <li
                        ref={(el) => virtualizer.measureElement(el)}
                        class="list-none border-edge/60 border-b bg-surface/95 px-4 py-1.5 font-medium text-fg-subtle text-xs uppercase tracking-wide"
                      >
                        <h2>{label}</h2>
                      </li>
                    )}
                  </Show>
                )}
              </Show>
            );
          }}
        </For>
      </ul>
    </div>
  );
}
