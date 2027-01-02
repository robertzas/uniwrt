import * as Popover from "@kobalte/core/popover";
import { useQuery } from "@tanstack/solid-query";
import { Check, CircleAlert, HardDrive } from "lucide";
import { createEffect, createSignal, For, Loading, Match, Show, Switch, untrack } from "solid-js";
import type { Health } from "../api/gen/Health";
import { api } from "../lib/api";
import * as strings from "../lib/strings";
import type { SocketState } from "../lib/ws";
import { Icon } from "../ui/Icon";
import { CONTROL_BORDER } from "../ui/tokens";

type State = "checking" | "online" | "degraded" | "offline" | "reconnecting";

const dot: Record<State, string> = {
  checking: "bg-fg-subtle animate-pulse",
  online: "bg-ok",
  degraded: "bg-warn",
  offline: "bg-crit",
  reconnecting: "bg-warn animate-pulse",
};

const t = strings.health;

/** How often health is read while the socket is reconnecting or health is not healthy. */
const POLL_MS = 15_000;
/** Health is still read while the socket is open and healthy, so readiness and storage changes show. */
const HEALTHY_POLL_MS = 60_000;

/**
 * Whether the controller answers, and which build it runs. Polls while the live socket is
 * reconnecting or its first status is unknown; once the socket and health are good it keeps a
 * slower poll, because readiness checks and storage change server-side with no live topic to say
 * so. Branches on the status flags: solid-query 6.0.0-rc.5 resolves the data of a failed first
 * fetch to undefined instead of throwing to an <Errored> boundary (D-045). Data is read only once
 * the query succeeded, and <Loading> keeps the badge visible while a poll revalidates it. The
 * badge is a button that opens a popover with the failed checks, commit and build date, and
 * storage/database usage (health API).
 */
export function HealthBadge(props: { socket?: SocketState }) {
  const health = useQuery(() => {
    // Reading the socket here makes the options (and so the poll) update when it changes.
    const socket = props.socket;
    return {
      queryKey: ["health"],
      queryFn: ({ signal }) => api.health(signal),
      refetchInterval: (query) => {
        const data = query.state.data;
        const healthy = data !== undefined && data.ready !== false && data.status === "ok";
        return socket === "open" && healthy ? HEALTHY_POLL_MS : POLL_MS;
      },
      retry: false,
    };
  });
  // When the socket leaves "open", read at once so a stale or failed poll recovers promptly;
  // the interval above then resumes at the faster cadence until the socket is open and healthy.
  let lastSocket = untrack(() => props.socket);
  createEffect(
    () => props.socket,
    (socket) => {
      if (socket === lastSocket) return;
      lastSocket = socket;
      if (socket !== "open") void health.refetch();
    },
  );

  const badge = (state: State, data: Health | undefined) => <Badge state={state} data={data} />;
  const degraded = () =>
    health.data !== undefined && (health.data.ready === false || health.data.status !== "ok");
  const state = (): State => {
    if (health.isError) return "offline";
    if (!health.isSuccess) return "checking";
    if (degraded()) return "degraded";
    if (props.socket === "reconnecting") return "reconnecting";
    return "online";
  };
  return (
    <>
      <span role="status" aria-live="polite" class="sr-only">
        {t[state()]}
      </span>
      <Switch fallback={<Badge state="checking" />}>
        <Match when={health.isError}>
          <Badge state="offline" />
        </Match>
        <Match when={health.isSuccess}>
          <Loading fallback={<Badge state="checking" />}>
            <Switch fallback={badge("online", health.data)}>
              <Match when={degraded()}>{badge("degraded", health.data)}</Match>
              <Match when={props.socket === "reconnecting"}>
                {badge("reconnecting", health.data)}
              </Match>
            </Switch>
          </Loading>
        </Match>
      </Switch>
    </>
  );
}

function Badge(props: { state: State; data?: Health | undefined }) {
  const [open, setOpen] = createSignal(false);
  const version = () => props.data?.version;
  const failed = () =>
    (props.data?.checks ?? []).filter((check) => !check.ok).map((check) => check.name);
  const label = () => strings.health[props.state];
  return (
    <Popover.Root open={open()} onOpenChange={setOpen} placement="bottom-end" gutter={8}>
      <Popover.Trigger
        aria-label={t.trigger(label(), version())}
        class={[
          "inline-flex h-7 items-center gap-2 whitespace-nowrap rounded-full border bg-surface px-2.5 text-xs max-sm:w-8 max-sm:justify-center max-sm:px-0",
          CONTROL_BORDER,
        ]}
      >
        <span class={["size-2 shrink-0 rounded-full", dot[props.state]]} aria-hidden="true" />
        <span class="font-medium max-sm:sr-only">{label()}</span>
        <Show when={version()}>
          {(v) => (
            <span class="font-mono text-fg-subtle tabular-nums max-sm:hidden">
              {t.version(v())}
            </span>
          )}
        </Show>
      </Popover.Trigger>
      <Popover.Portal>
        <Popover.Content class="z-50 flex max-h-[min(34rem,75vh)] w-[min(22rem,calc(100vw-2rem))] flex-col rounded-card border border-edge bg-surface shadow-overlay outline-none glass:backdrop-blur-panel data-expanded:animate-pop-in data-closed:animate-pop-out">
          <div class="border-edge border-b px-4 py-3">
            <Popover.Title class="font-semibold text-sm">{t.popover.title}</Popover.Title>
            <p class="mt-1 flex items-center gap-2 text-fg-muted text-sm">
              <span class={["size-2 shrink-0 rounded-full", dot[props.state]]} aria-hidden="true" />
              {label()}
              <Show when={version()}>
                {(v) => <span class="font-mono text-fg-subtle text-xs">{t.version(v())}</span>}
              </Show>
            </p>
          </div>
          <div class="flex min-h-0 flex-col gap-3 overflow-y-auto px-4 py-3 text-sm">
            <Show when={props.state === "offline"}>
              <p class="text-fg-muted">{t.unreachable}</p>
            </Show>
            <Show when={props.state === "reconnecting"}>
              <p class="text-fg-muted">{t.reconnectingTitle}</p>
            </Show>
            <Show when={props.data}>
              {(data) => (
                <>
                  <dl class="grid grid-cols-[auto_minmax(0,1fr)] gap-x-3 gap-y-1 text-xs">
                    <dt class="text-fg-subtle">{t.popover.commit}</dt>
                    <dd class="font-mono tabular-nums">{data().commit}</dd>
                    <dt class="text-fg-subtle">{t.popover.built}</dt>
                    <dd class="font-mono tabular-nums">{data().built_at}</dd>
                  </dl>
                  <Show
                    when={failed().length > 0}
                    fallback={
                      <p class="flex items-center gap-2 text-fg-muted text-xs">
                        <Icon icon={Check} class="size-3.5 text-ok-text" />
                        {t.popover.allChecksOk}
                      </p>
                    }
                  >
                    <div>
                      <p class="mb-1 flex items-center gap-1.5 font-medium text-crit-text text-xs">
                        <Icon icon={CircleAlert} class="size-3.5" />
                        {t.popover.failedChecks}
                      </p>
                      <ul class="flex flex-wrap gap-1.5" aria-label={t.popover.failedChecks}>
                        <For each={failed()}>
                          {(check) => (
                            <li class="rounded-full border border-crit/40 bg-crit/10 px-2 py-0.5 font-mono text-crit-text text-xs">
                              {check}
                            </li>
                          )}
                        </For>
                      </ul>
                    </div>
                  </Show>
                  <div class="border-edge border-t pt-3">
                    <Show
                      when={data().storage}
                      fallback={<p class="text-fg-subtle text-xs">{t.popover.noStorage}</p>}
                    >
                      {(storage) => (
                        <div class="flex flex-col gap-1 text-xs">
                          <p class="flex items-center gap-1.5">
                            <Icon icon={HardDrive} class="size-3.5 text-fg-subtle" />
                            <span class="text-fg-subtle">{t.popover.storage}</span>
                            <span
                              class={[
                                "font-medium",
                                storage().low ? "text-warn-text" : "text-fg-muted",
                              ]}
                            >
                              {storage().low ? t.popover.storageLow : t.popover.storageOk}
                            </span>
                          </p>
                          <p class="text-fg-subtle">{t.popover.storageNote}</p>
                        </div>
                      )}
                    </Show>
                  </div>
                </>
              )}
            </Show>
          </div>
        </Popover.Content>
      </Popover.Portal>
    </Popover.Root>
  );
}
