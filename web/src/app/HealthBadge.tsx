import { useQuery } from "@tanstack/solid-query";
import { Loading, Match, Show, Switch } from "solid-js";
import { api } from "../lib/api";
import * as strings from "../lib/strings";
import type { SocketState } from "../lib/ws";

type State = "checking" | "online" | "degraded" | "offline" | "reconnecting";

const dot: Record<State, string> = {
  checking: "bg-fg-subtle animate-pulse",
  online: "bg-ok",
  degraded: "bg-warn",
  offline: "bg-crit",
  reconnecting: "bg-warn animate-pulse",
};

/**
 * Whether the controller answers, and which build it runs. Polls while the live socket is
 * reconnecting or its first status is unknown; once the socket and health are good, the socket
 * itself proves the controller answers. Branches on the status flags: solid-query 6.0.0-rc.5
 * resolves the data of a failed first fetch to undefined instead of throwing to an <Errored>
 * boundary (D-045). Data is read only once the query succeeded, and <Loading> keeps the badge
 * visible while a poll revalidates it.
 */
export function HealthBadge(props: { socket?: SocketState }) {
  const health = useQuery(() => ({
    queryKey: ["health"],
    queryFn: ({ signal }) => api.health(signal),
    refetchInterval: 15_000,
    retry: false,
  }));

  const badge = (state: State, title: string | undefined, version: string | undefined) => (
    <Badge state={state} version={version} title={title} />
  );
  const degraded = () =>
    health.data !== undefined && (health.data.ready === false || health.data.status !== "ok");
  const failedChecks = () =>
    (health.data?.checks ?? [])
      .filter((check) => !check.ok)
      .map((check) => check.name)
      .join(", ");
  return (
    <Switch fallback={<Badge state="checking" />}>
      <Match when={health.isError}>
        <Badge state="offline" title={strings.health.unreachable} />
      </Match>
      <Match when={health.isSuccess}>
        <Loading fallback={<Badge state="checking" />}>
          <Switch
            fallback={badge(
              "online",
              health.data && strings.health.details(health.data.commit, health.data.built_at),
              health.data?.version,
            )}
          >
            <Match when={degraded()}>
              {badge(
                "degraded",
                strings.health.degradedTitle(failedChecks()),
                health.data?.version,
              )}
            </Match>
            <Match when={props.socket === "reconnecting"}>
              {badge("reconnecting", strings.health.reconnectingTitle, health.data?.version)}
            </Match>
          </Switch>
        </Loading>
      </Match>
    </Switch>
  );
}

function Badge(props: { state: State; version?: string; title?: string }) {
  return (
    <div
      role="status"
      title={props.title}
      class="inline-flex h-7 items-center gap-2 whitespace-nowrap rounded-full border border-edge bg-surface px-2.5 text-xs"
    >
      <span class={["size-2 rounded-full", dot[props.state]]} aria-hidden="true" />
      <span class="font-medium">{strings.health[props.state]}</span>
      <Show when={props.version}>
        {(version) => (
          <span class="font-mono text-fg-subtle tabular-nums max-sm:hidden">
            {strings.health.version(version())}
          </span>
        )}
      </Show>
    </div>
  );
}
