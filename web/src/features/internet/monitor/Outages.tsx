import { useQuery } from "@tanstack/solid-query";
import { createMemo, For, Show } from "solid-js";
import { api, errorText } from "../../../lib/api";
import { formatDateTime, formatDuration } from "../../../lib/format";
import * as strings from "../../../lib/strings";
import { Badge } from "../../../ui/Badge";
import { QueryError } from "../../../ui/QueryError";
import { outagesOf } from "./monitor";

const t = strings.internet.monitor.outages;
const SPAN_MS = 30 * 24 * 3600 * 1000;
const SHOWN = 20;

/** The outages the monitor found in the last 30 days, newest first (`wan_outage` → `wan_restored`). */
export function Outages(props: { now: number }) {
  const events = useQuery(() => {
    // A stable key keeps the outage list on screen while each minute's refresh runs; the
    // tracked minute is captured here so the query function uses the latest window on refetch.
    const end = Math.floor(props.now / 60_000) * 60_000;
    return {
      queryKey: ["wan-outages"],
      queryFn: ({ signal }) =>
        api.events.page(
          {
            categories: ["wan"],
            min: null,
            nodes: [],
            clients: [],
            from: end - SPAN_MS,
            to: null,
          },
          null,
          500,
          signal,
        ),
      refetchInterval: 60_000,
    };
  });
  const list = createMemo(() => outagesOf(events.isSuccess ? (events.data?.events ?? []) : []));
  return (
    <section aria-label={t.title} class="flex flex-col gap-2">
      <div>
        <h3 class="font-medium text-sm">{t.title}</h3>
        <p class="text-fg-subtle text-xs">{t.description}</p>
      </div>
      <Show
        when={events.isSuccess}
        fallback={
          <Show
            when={events.isError}
            fallback={
              <p role="status" class="text-fg-subtle text-sm">
                {t.loading}…
              </p>
            }
          >
            <QueryError
              compact
              description={errorText(events.error) ?? t.failed}
              onRetry={() => void events.refetch()}
            />
          </Show>
        }
      >
        <Show when={list().length === 0}>
          <p class="text-fg-muted text-sm">{t.none}</p>
        </Show>
        <ul class="flex flex-col gap-1 text-sm">
          <For each={list().slice(0, SHOWN)}>
            {(outage) => (
              <li class="flex flex-wrap items-baseline gap-x-3">
                <span class="w-36 shrink-0 text-fg-subtle tabular-nums">
                  {formatDateTime(outage.start)}
                </span>
                <span class="min-w-0 flex-1">
                  {t.fault[outage.fault]}
                  <Show when={outage.lastHop}>
                    {(hop) => <span class="text-fg-muted"> · {t.lastHop(hop())}</span>}
                  </Show>
                </span>
                <Show when={outage.end} fallback={<Badge tone="crit">{t.ongoing}</Badge>}>
                  {(end) => (
                    <span class="text-fg-muted tabular-nums">
                      {t.lasted(formatDuration((end() - outage.start) / 1000))}
                    </span>
                  )}
                </Show>
              </li>
            )}
          </For>
        </ul>
      </Show>
    </section>
  );
}
