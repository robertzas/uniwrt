import type { JSX } from "@solidjs/web";
import {
  elementScroll,
  observeElementOffset,
  observeElementRect,
  type VirtualItem,
  Virtualizer,
} from "@tanstack/virtual-core";
import { ArrowDown, ArrowUp, ChevronsUpDown } from "lucide";
import {
  createEffect,
  createMemo,
  createSignal,
  createUniqueId,
  For,
  Show,
  untrack,
} from "solid-js";
import { Icon } from "./Icon";

export interface Column<T> {
  id: string;
  header: string;
  cell: (row: T) => JSX.Element;
  /** "end" right-aligns the column and sets tabular digits, for numbers. */
  align?: "start" | "end";
  /** Width and other classes for the column's cells, e.g. "w-40". */
  class?: string;
  /** Makes the column sortable from its header: the rows' ascending order. */
  sort?: (a: T, b: T) => number;
  /**
   * Its place in the card each row becomes below `md` (D-148): "title" heads the card (the first
   * column unless one is named), "aside" sits right of the title (a status, a row action), "hide"
   * leaves it out; the rest are lines of the header and the value.
   */
  card?: "title" | "aside" | "hide";
}

/** Where a column's cells go in a row's card. */
type Place = "title" | "aside" | "hide" | "line";

/**
 * The phone layout's classes (`max-md:`; D-148): a row is a grid whose first line holds the title
 * and the aside, and whose other lines each show a column's header (CSS generated content with
 * empty alt text, as the cell's header names it already) and its value. Width classes of the
 * columns give way, and long values wrap.
 */
const CARD_CELL =
  "max-md:w-auto max-md:min-w-0 max-md:max-w-none max-md:whitespace-normal max-md:px-0 max-md:[overflow-wrap:anywhere]";
const PLACE: Record<Place, string> = {
  title: "max-md:col-start-1 max-md:row-start-1 max-md:block max-md:font-medium max-md:text-left",
  aside: "max-md:col-start-2 max-md:row-start-1 max-md:block max-md:justify-self-end",
  hide: "max-md:hidden",
  line: "max-md:col-span-2 max-md:flex max-md:items-center max-md:justify-between max-md:gap-4 max-md:text-right max-md:before:shrink-0 max-md:before:text-left max-md:before:text-fg-subtle max-md:before:text-xs max-md:before:content-[attr(data-label)_/_'']",
};

/** Each column's place in the card, by column id. */
function placesOf<T>(columns: readonly Column<T>[]): ReadonlyMap<string, Place> {
  const title = (columns.find((column) => column.card === "title") ?? columns.find((c) => !c.card))
    ?.id;
  return new Map(
    columns.map((column) => [
      column.id,
      column.id === title ? "title" : column.card === "title" ? "line" : (column.card ?? "line"),
    ]),
  );
}

/** The column the rows are sorted by, and which way. */
export interface SortOrder {
  column: string;
  desc?: boolean;
}

export interface TableProps<T> {
  /** The table's accessible name. */
  label: string;
  columns: readonly Column<T>[];
  rows: readonly T[];
  rowKey: (row: T) => string;
  /** Makes rows clickable and keyboard-activatable (Enter, Space). */
  onRowClick?: (row: T) => void;
  /** Whether `onRowClick` rows are tab stops themselves. Set false when a cell holds a real
   * button or link (the row stays clickable for the pointer). */
  rowFocusable?: boolean;
  /** Gives each row a real link in its primary cell (stretched over the row); takes precedence
   * over `onRowClick` for keyboard and screen-reader users. */
  rowHref?: (row: T) => string;
  /** Shown instead of the body when there are no rows. */
  empty?: JSX.Element;
  /** Virtualizes the body above this many rows (ui.md: 200). */
  virtualizeAbove?: number;
  /** The order at first (a column with `sort`); the rows' own order without one. */
  sortBy?: SortOrder;
  class?: string;
}

const VIRTUALIZE_ABOVE = 200;
const ROW_ESTIMATE = 36;
const TEXT = {
  scrollHint:
    "Scroll the table with the arrow keys, Page Up, Page Down, Home or End. Show all rows to browse them without scrolling.",
  showAll: (count: number) => `Show all ${count.toLocaleString()} rows`,
  showFewer: "Show fewer rows",
};
/** A data table with a sticky header; long tables render only the rows in view. */
export function Table<T>(props: TableProps<T>) {
  const hintId = createUniqueId();
  const [plain, setPlain] = createSignal(false);
  const long = () => props.rows.length > (props.virtualizeAbove ?? VIRTUALIZE_ABOVE);
  const virtual = () => long() && !plain();
  const [order, setOrder] = createSignal<SortOrder | undefined>(untrack(() => props.sortBy));
  const rows = createMemo(() => {
    const by = order();
    const compare = by && props.columns.find((column) => column.id === by.column)?.sort;
    if (!by || !compare) return props.rows;
    return [...props.rows].sort(by.desc ? (a, b) => compare(b, a) : compare);
  });
  const rowCount = () => (props.rows.length === 0 ? 2 : rows().length + 1);
  const sorted = (column: Column<T>) => {
    const by = order();
    if (by?.column !== column.id) return "none";
    return by.desc ? "descending" : "ascending";
  };
  const toggle = (column: Column<T>) =>
    setOrder((by) => ({ column: column.id, desc: by?.column === column.id && !by.desc }));
  const places = createMemo(() => placesOf(props.columns));
  const aside = createMemo(() => [...places().values()].includes("aside"));
  const sortable = createMemo(() => props.columns.some((column) => column.sort));
  const layout = (): Layout => ({ places: places(), aside: aside() });
  // Explicit roles keep the table's semantics where the phone layout changes its display.
  return (
    <>
      <section
        data-table-scroll=""
        // Long tables scroll by keyboard as well as pointer; focus stays on the scroller.
        tabindex={virtual() ? 0 : undefined}
        aria-label={virtual() ? props.label : undefined}
        aria-describedby={virtual() ? hintId : undefined}
        class={[
          "relative overflow-auto",
          virtual() &&
            "focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-accent",
          { "max-h-[70vh] overscroll-contain": virtual() },
          props.class,
        ]}
      >
        <table
          // biome-ignore lint/a11y/noRedundantRoles: kept where the phone layout's display drops it.
          role="table"
          aria-label={props.label}
          aria-rowcount={rowCount()}
          class="w-full border-collapse text-sm max-md:block"
        >
          {/* biome-ignore lint/a11y/noRedundantRoles: kept where the phone layout's display drops it. */}
          <thead role="rowgroup" class={sortable() ? "max-md:block" : "max-md:sr-only"}>
            <tr
              // biome-ignore lint/a11y/noRedundantRoles: kept where the phone layout's display drops it.
              role="row"
              aria-rowindex={1}
              class="max-md:flex max-md:flex-wrap max-md:items-center max-md:gap-x-4 max-md:gap-y-1 max-md:border-edge max-md:border-b max-md:px-4 max-md:py-1"
            >
              <For each={props.columns}>
                {(column) => (
                  <th
                    // biome-ignore lint/a11y/noRedundantRoles: kept where the phone layout's display drops it.
                    role="columnheader"
                    scope="col"
                    aria-sort={column.sort ? sorted(column) : undefined}
                    class={[
                      "sticky top-0 z-[1] h-8 whitespace-nowrap border-edge border-b bg-surface px-4 font-medium text-fg-subtle text-xs glass:backdrop-blur-panel",
                      column.align === "end" ? "text-right" : "text-left",
                      column.class,
                      column.sort
                        ? "max-md:static max-md:w-auto max-md:min-w-0 max-md:max-w-none max-md:border-0 max-md:bg-transparent max-md:px-0 max-md:backdrop-blur-none"
                        : "max-md:sr-only",
                    ]}
                  >
                    <Show when={column.sort} fallback={column.header}>
                      <button
                        type="button"
                        onClick={() => toggle(column)}
                        class={[
                          "inline-flex items-center gap-1 rounded-control hover:text-fg focus-visible:outline-2 focus-visible:outline-accent",
                          { "flex-row-reverse": column.align === "end" },
                        ]}
                      >
                        {column.header}
                        <Icon
                          icon={
                            sorted(column) === "ascending"
                              ? ArrowUp
                              : sorted(column) === "descending"
                                ? ArrowDown
                                : ChevronsUpDown
                          }
                          class={["size-3", { "opacity-40": sorted(column) === "none" }]}
                        />
                      </button>
                    </Show>
                  </th>
                )}
              </For>
            </tr>
          </thead>
          <Show
            when={props.rows.length > 0}
            fallback={
              <tbody>
                <tr aria-rowindex={2}>
                  <td colspan={props.columns.length} class="px-4 py-10 text-center text-fg-subtle">
                    {props.empty}
                  </td>
                </tr>
              </tbody>
            }
          >
            <Show
              when={virtual()}
              fallback={<PlainBody table={props} layout={layout()} rows={rows()} />}
            >
              <VirtualBody table={props} layout={layout()} rows={rows()} />
            </Show>
          </Show>
        </table>
      </section>
      <Show when={long()}>
        <button
          type="button"
          class="mt-1 self-start rounded-control text-accent text-xs hover:underline focus-visible:outline-2 focus-visible:outline-accent"
          onClick={() => setPlain((all) => !all)}
        >
          {plain() ? TEXT.showFewer : TEXT.showAll(rows().length)}
        </button>
      </Show>
      <Show when={virtual()}>
        <p id={hintId} class="sr-only">
          {TEXT.scrollHint}
        </p>
      </Show>
    </>
  );
}

/** The columns' places in a row's card, and whether one sits aside the title. */
interface Layout {
  places: ReadonlyMap<string, Place>;
  aside: boolean;
}

/** A body's rows, in the order shown, and the table they belong to. */
interface BodyProps<T> {
  table: TableProps<T>;
  layout: Layout;
  rows: readonly T[];
}

function PlainBody<T>(props: BodyProps<T>) {
  return (
    // biome-ignore lint/a11y/noRedundantRoles: kept where the phone layout's display drops it.
    <tbody role="rowgroup" class="max-md:block">
      <For each={props.rows} keyed={props.table.rowKey}>
        {(row, index) => (
          <Row table={props.table} layout={props.layout} row={row()} rowIndex={index() + 2} />
        )}
      </For>
    </tbody>
  );
}

function VirtualBody<T>(props: BodyProps<T>) {
  const [body, setBody] = createSignal<HTMLTableSectionElement>();
  const [items, setItems] = createSignal<VirtualItem[]>([]);
  const [total, setTotal] = createSignal(0);
  const sync = (instance: Virtualizer<HTMLElement, HTMLTableRowElement>) => {
    setItems(instance.getVirtualItems());
    setTotal(instance.getTotalSize());
  };
  // The rows' keys as the virtualizer last saw them: it asks for them outside tracking, so the
  // effect below hands it each new list (the first is read once, as the virtualizer starts).
  let keys: readonly string[] = untrack(() => props.rows.map((row) => props.table.rowKey(row)));
  const virtualizer = new Virtualizer<HTMLElement, HTMLTableRowElement>({
    count: keys.length,
    getScrollElement: () => untrack(body)?.closest<HTMLElement>("[data-table-scroll]") ?? null,
    estimateSize: () => ROW_ESTIMATE,
    getItemKey: (index) => keys[index] ?? index,
    overscan: 10,
    observeElementRect,
    observeElementOffset,
    scrollToFn: elementScroll,
    onChange: sync,
  });
  // Mount once the body is in the DOM: onSettled can run before refs are set (D-045).
  createEffect(body, (element) => {
    if (!element) return;
    const cleanup = virtualizer._didMount();
    virtualizer._willUpdate();
    sync(virtualizer);
    const scroll = element.closest<HTMLElement>("[data-table-scroll]");
    const onKey = (event: KeyboardEvent) => {
      if (!scroll || event.target !== scroll) return;
      if (event.defaultPrevented || event.altKey || event.ctrlKey || event.metaKey) return;
      const viewport = scroll.clientHeight || 400;
      const page = Math.max(ROW_ESTIMATE, viewport - ROW_ESTIMATE);
      const max = Math.max(0, virtualizer.getTotalSize() - viewport);
      let next: number;
      switch (event.key) {
        case "ArrowDown":
          next = scroll.scrollTop + ROW_ESTIMATE;
          break;
        case "ArrowUp":
          next = scroll.scrollTop - ROW_ESTIMATE;
          break;
        case "PageDown":
          next = scroll.scrollTop + page;
          break;
        case "PageUp":
          next = scroll.scrollTop - page;
          break;
        case "Home":
          next = 0;
          break;
        case "End":
          next = max;
          break;
        default:
          return;
      }
      event.preventDefault();
      scroll.scrollTop = Math.min(max, Math.max(0, next));
      scroll.dispatchEvent(new Event("scroll"));
    };
    scroll?.addEventListener("keydown", onKey);
    return () => {
      scroll?.removeEventListener("keydown", onKey);
      cleanup?.();
    };
  });
  createEffect(
    () => props.rows.map((row) => props.table.rowKey(row)),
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
    // biome-ignore lint/a11y/noRedundantRoles: kept where the phone layout's display drops it.
    <tbody ref={setBody} role="rowgroup" class="max-md:block">
      <Show when={before() > 0}>
        {/* biome-ignore lint/a11y/noAriaHiddenOnFocusable: a spacer row; Biome counts every tr as interactive. */}
        <tr aria-hidden="true" style={{ height: `${before()}px` }} />
      </Show>
      <For each={items()} keyed={(item) => item.key}>
        {(item) => (
          <Show when={props.rows[item().index]}>
            {(row) => (
              <Row
                table={props.table}
                layout={props.layout}
                row={row()}
                index={item().index}
                rowIndex={item().index + 2}
                ref={(el) => virtualizer.measureElement(el)}
              />
            )}
          </Show>
        )}
      </For>
      <Show when={after() > 0}>
        {/* biome-ignore lint/a11y/noAriaHiddenOnFocusable: a spacer row; Biome counts every tr as interactive. */}
        <tr aria-hidden="true" style={{ height: `${after()}px` }} />
      </Show>
    </tbody>
  );
}

function Row<T>(props: {
  table: TableProps<T>;
  layout: Layout;
  row: T;
  index?: number;
  rowIndex: number;
  ref?: (el: HTMLTableRowElement) => void;
}) {
  const clickable = () => props.table.onRowClick !== undefined && props.table.rowHref === undefined;
  const focusable = () => clickable() && props.table.rowFocusable !== false;
  const activate = (event: KeyboardEvent) => {
    if (event.key === "Enter" || event.key === " ") {
      event.preventDefault();
      props.table.onRowClick?.(props.row);
    }
  };
  return (
    <tr
      // biome-ignore lint/a11y/noRedundantRoles: kept where the phone layout's display drops it.
      role="row"
      aria-rowindex={props.rowIndex}
      ref={props.ref}
      data-index={props.index}
      tabindex={focusable() ? 0 : undefined}
      onClick={() => clickable() && props.table.onRowClick?.(props.row)}
      onKeyDown={(event) => (focusable() ? activate(event) : undefined)}
      class={[
        "group h-row border-edge border-b last:border-b-0",
        "max-md:grid max-md:h-auto max-md:grid-cols-[minmax(0,1fr)_auto] max-md:items-center max-md:gap-x-3 max-md:gap-y-1 max-md:px-4 max-md:py-3",
        {
          "relative cursor-pointer outline-none hover:bg-raised/60 focus-visible:bg-raised focus-within:bg-raised/60 focus-within:outline-2 focus-within:-outline-offset-2 focus-within:outline-accent":
            props.table.onRowClick !== undefined || props.table.rowHref !== undefined,
        },
      ]}
    >
      <For each={props.table.columns}>
        {(column) => {
          const place = () => props.layout.places.get(column.id) ?? "line";
          const href = () => (place() === "title" ? props.table.rowHref?.(props.row) : undefined);
          return (
            <td
              // biome-ignore lint/a11y/noRedundantRoles: kept where the phone layout's display drops it.
              role="cell"
              data-label={column.header}
              class={[
                "whitespace-nowrap px-4",
                column.align === "end" ? "text-right tabular-nums" : "text-left",
                column.class,
                CARD_CELL,
                PLACE[place()],
                { "max-md:col-span-2": place() === "title" && !props.layout.aside },
              ]}
            >
              <Show when={href()} fallback={column.cell(props.row)}>
                {(link) => (
                  <a
                    href={link()}
                    class="rounded-control after:absolute after:inset-0 focus-visible:outline-none"
                  >
                    {column.cell(props.row)}
                  </a>
                )}
              </Show>
            </td>
          );
        }}
      </For>
    </tr>
  );
}
