import { createEffect, createSignal, For, onCleanup, Show } from "solid-js";
import type { Bss } from "../../api/gen/Bss";
import type { Scan } from "../../api/gen/Scan";
import type { ScanSummary } from "../../api/gen/ScanSummary";
import { api, errorText } from "../../lib/api";
import { formatDateTime, formatDbm } from "../../lib/format";
import * as strings from "../../lib/strings";
import { Button } from "../../ui/Button";
import { Dialog, DialogFooter } from "../../ui/Dialog";
import { RequestError } from "../../ui/JobOutcome";

const t = strings.rf.scanning;
const PAGE = 50;

/** The stored scans, newest first: each radio's captures, with what one heard on demand. */
export function ScanHistoryDialog(props: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  nodeName: (id: number) => string;
}) {
  const [scans, setScans] = createSignal<ScanSummary[]>([]);
  const [loading, setLoading] = createSignal(false);
  const [failed, setFailed] = createSignal<string>();
  const [more, setMore] = createSignal(false);
  const [expanded, setExpanded] = createSignal<number>();
  const [scan, setScan] = createSignal<Scan>();
  const [detailLoading, setDetailLoading] = createSignal(false);
  const [detailFailed, setDetailFailed] = createSignal<string>();
  let controller: AbortController | undefined;
  let detailController: AbortController | undefined;
  let detailRequest = 0;

  const cancelDetail = () => {
    detailRequest += 1;
    detailController?.abort();
    detailController = undefined;
    setDetailLoading(false);
  };

  const load = (before?: number) => {
    controller?.abort();
    const own = new AbortController();
    controller = own;
    setLoading(true);
    setFailed(undefined);
    api.rf
      .scans({ before, limit: PAGE }, own.signal)
      .then(
        (found) => {
          if (own.signal.aborted) return;
          const list = Array.isArray(found) ? found : [];
          setScans((now) => (before === undefined ? list : [...now, ...list]));
          setMore(list.length === PAGE);
        },
        (err: unknown) => {
          if (!own.signal.aborted) setFailed(errorText(err) ?? t.historyFailed);
        },
      )
      .finally(() => {
        if (controller === own) setLoading(false);
      });
  };

  createEffect(
    () => props.open,
    (open) => {
      cancelDetail();
      if (!open) return;
      setScans([]);
      setExpanded(undefined);
      setScan(undefined);
      setDetailFailed(undefined);
      load();
      onCleanup(() => {
        controller?.abort();
        detailController?.abort();
      });
    },
  );

  const toggle = (summary: ScanSummary) => {
    if (expanded() === summary.id) {
      cancelDetail();
      setExpanded(undefined);
      setScan(undefined);
      setDetailFailed(undefined);
      return;
    }
    cancelDetail();
    const token = detailRequest;
    const own = new AbortController();
    detailController = own;
    setExpanded(summary.id);
    setScan(undefined);
    setDetailFailed(undefined);
    setDetailLoading(true);
    api.rf.scanById(summary.id, own.signal).then(
      (found) => {
        if (token !== detailRequest || own.signal.aborted) return;
        setScan(found);
        setDetailLoading(false);
      },
      (err: unknown) => {
        if (token !== detailRequest || own.signal.aborted) return;
        setDetailFailed(errorText(err) ?? t.historyDetailFailed);
        setDetailLoading(false);
      },
    );
  };

  const name = (bss: Bss) =>
    bss.ssid ??
    (bss.mesh_id === null ? strings.rf.networks.hidden : strings.rf.networks.mesh(bss.mesh_id));

  return (
    <Dialog
      open={props.open}
      onOpenChange={props.onOpenChange}
      title={t.historyTitle}
      size="lg"
      class="max-h-[min(40rem,85vh)]"
    >
      <div class="flex flex-col gap-3 px-5 pb-4">
        <RequestError text={failed()} />
        <Show
          when={scans().length > 0}
          fallback={
            <Show when={!loading() && !failed()}>
              <p class="py-8 text-center text-fg-subtle text-sm">{t.historyEmpty}</p>
            </Show>
          }
        >
          <ul class="flex flex-col divide-y divide-edge rounded-control border border-edge">
            <For each={scans()}>
              {(summary) => (
                <li>
                  <button
                    type="button"
                    aria-expanded={expanded() === summary.id ? "true" : "false"}
                    onClick={() => toggle(summary)}
                    class="flex w-full flex-wrap items-center gap-x-3 gap-y-1 px-3 py-2 text-left text-sm hover:bg-raised focus-visible:outline-2 focus-visible:outline-accent"
                  >
                    <span class="min-w-0 flex-1">
                      <span class="font-medium">
                        {props.nodeName(summary.node)} · {summary.radio}
                      </span>
                      <span class="block text-fg-muted text-xs">
                        {formatDateTime(summary.at)} ·{" "}
                        {t.historyTrigger[summary.trigger] ?? summary.trigger} ·{" "}
                        {t.historyNetworks(summary.networks)}
                      </span>
                    </span>
                    <span class="font-mono text-fg-subtle text-xs">
                      {strings.bands[summary.band]}
                    </span>
                  </button>
                  <Show when={expanded() === summary.id}>
                    <div class="border-edge border-t px-3 py-2">
                      <Show when={detailFailed()}>
                        {(text) => <p class="text-crit-text text-xs">{text()}</p>}
                      </Show>
                      <Show when={detailLoading()}>
                        <p class="text-fg-subtle text-xs">{t.historyLoading}</p>
                      </Show>
                      <Show when={scan()}>
                        {(found) => (
                          <ul class="flex flex-col gap-1 text-xs">
                            <For each={found().bsss}>
                              {(bss) => (
                                <li class="flex items-center justify-between gap-3">
                                  <span class="truncate">{name(bss)}</span>
                                  <span class="shrink-0 font-mono text-fg-subtle tabular-nums">
                                    {bss.channel} · {formatDbm(bss.signal_dbm)}
                                  </span>
                                </li>
                              )}
                            </For>
                          </ul>
                        )}
                      </Show>
                    </div>
                  </Show>
                </li>
              )}
            </For>
          </ul>
          <Show when={more()}>
            <Button
              size="sm"
              variant="ghost"
              disabled={loading()}
              onClick={() => {
                const last = scans().at(-1);
                if (last) load(last.id);
              }}
            >
              {t.historyMore}
            </Button>
          </Show>
        </Show>
      </div>
      <DialogFooter class="px-5 pb-4">
        <Button size="sm" onClick={() => props.onOpenChange(false)}>
          {strings.common.close}
        </Button>
      </DialogFooter>
    </Dialog>
  );
}
