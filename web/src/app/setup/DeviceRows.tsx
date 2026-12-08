import { CircleCheck, Fingerprint, LoaderCircle, Lock } from "lucide";
import { For, Match, Show, Switch } from "solid-js";
import type { Discovered } from "../../api/gen/Discovered";
import type { JobId } from "../../api/gen/JobId";
import type { NodeRole } from "../../api/gen/NodeRole";
import type { NodeSummary } from "../../api/gen/NodeSummary";
import type { PendingDevice } from "../../api/gen/PendingDevice";
import { shortFingerprint } from "../../features/devices/ztp/ZtpCard";
import type { JobsState } from "../../lib/jobs";
import * as strings from "../../lib/strings";
import { Badge } from "../../ui/Badge";
import { Checkbox } from "../../ui/Checkbox";
import { SELECT } from "../../ui/FormField";
import { Icon } from "../../ui/Icon";
import { JobErrorNote, RequestError } from "../../ui/JobOutcome";

/** The Devices step's rows (D-159): a device to choose, and one the step adopts and manages. */

const t = strings.setup.devices;
const ROLES: readonly NodeRole[] = ["ap", "bridge"];

export /** A device the step can adopt and manage, or manage only (adopted already, in observe mode). */
interface Candidate {
  /** Its MAC, or `node:<id>` for an adopted one. */
  key: string;
  name: string;
  detail: string;
  address: string | null;
  fingerprint: string | null;
  /** The role it starts with; an adopted one keeps its own. */
  role: NodeRole;
  locked: boolean;
  /** Why it can't be chosen yet. */
  blocked: string | undefined;
  source:
    | { kind: "discovered"; node: Discovered }
    | { kind: "waiting"; device: PendingDevice }
    | { kind: "observed"; node: NodeSummary };
}

/** What the step started for a device: its adoption, then its management. */
export interface Started {
  key: string;
  name: string;
  discovered: boolean;
  adopt?: JobId;
  manage?: JobId;
  error?: string;
}
export type Progress = "adopting" | "managing" | "managed" | "failed";

export function Row(props: {
  candidate: Candidate;
  selected: boolean;
  role: NodeRole;
  onSelect: (on: boolean) => void;
  onRole: (role: NodeRole) => void;
}) {
  const c = () => props.candidate;
  const kind = () => c().source.kind;
  return (
    <li class="flex flex-wrap items-center gap-x-4 gap-y-2 px-3.5 py-2.5" aria-label={c().name}>
      <Checkbox
        label={t.choose(c().name)}
        hideLabel
        checked={props.selected && !c().blocked}
        disabled={c().blocked !== undefined}
        onChange={props.onSelect}
      />
      <div class="min-w-44 flex-1">
        <p class="flex flex-wrap items-center gap-2 text-sm">
          <span class="truncate font-medium">{c().name}</span>
          <Badge tone="neutral">{t[kind()]}</Badge>
          <Show when={c().locked}>
            <Badge icon={Lock} tone="warn">
              {t.locked}
            </Badge>
          </Show>
        </p>
        <p class="mt-0.5 truncate text-fg-subtle text-xs">
          <span class="font-mono">{c().detail}</span>
          <Show when={c().address}>
            {(address) => <span class="font-mono"> · {address()}</span>}
          </Show>
        </p>
      </div>
      <div class="flex w-52 min-w-0 items-center gap-1.5 text-xs">
        <Switch>
          <Match when={c().fingerprint}>
            {(fingerprint) => (
              <>
                <Icon icon={Fingerprint} class="size-3.5 shrink-0 text-fg-subtle" />
                <span class="truncate font-mono" title={fingerprint()}>
                  {shortFingerprint(fingerprint())}
                </span>
              </>
            )}
          </Match>
          <Match when={c().blocked}>{(why) => <span class="text-fg-subtle">{why()}</span>}</Match>
        </Switch>
      </div>
      <div class="w-36">
        <Show
          when={kind() !== "observed"}
          fallback={<span class="text-fg-muted text-sm">{strings.devices.role[c().role]}</span>}
        >
          <select
            aria-label={t.role(c().name)}
            value={props.role}
            onChange={(event) => props.onRole(event.currentTarget.value as NodeRole)}
            class={SELECT}
          >
            <For each={ROLES}>
              {(role) => <option value={role}>{strings.devices.role[role]}</option>}
            </For>
          </select>
        </Show>
      </div>
    </li>
  );
}

export function StartedRow(props: { entry: Started; progress: Progress; jobs: JobsState }) {
  const failure = () => {
    const id = props.entry.manage ?? props.entry.adopt;
    return id === undefined ? undefined : (props.jobs.byId[id]?.error ?? undefined);
  };
  return (
    <li class="rounded-control border border-edge px-3.5 py-2.5" aria-label={props.entry.name}>
      <div class="flex items-center justify-between gap-3 text-sm">
        <span class="truncate font-medium">{props.entry.name}</span>
        <Switch>
          <Match when={props.progress === "managed"}>
            <Badge icon={CircleCheck} tone="ok">
              {t.managed}
            </Badge>
          </Match>
          <Match when={props.progress === "failed"}>
            <Badge tone="crit">{t.failed}</Badge>
          </Match>
          <Match when={true}>
            <Badge icon={LoaderCircle} tone="info">
              {props.progress === "managing" ? t.managing : t.adopting}
            </Badge>
          </Match>
        </Switch>
      </div>
      <Show when={props.progress === "failed"}>
        <div class="mt-2">
          <Show when={failure()} fallback={<RequestError text={props.entry.error} />}>
            {(error) => <JobErrorNote error={error()} compact />}
          </Show>
        </div>
      </Show>
    </li>
  );
}
