import { CircleCheck } from "lucide";
import { createEffect, createMemo, createSignal, For, Show } from "solid-js";
import type { BatchAdoptBody } from "../../api/gen/BatchAdoptBody";
import type { Discovered } from "../../api/gen/Discovered";
import type { Job } from "../../api/gen/Job";
import type { JobId } from "../../api/gen/JobId";
import type { NodeId } from "../../api/gen/NodeId";
import type { NodeRole } from "../../api/gen/NodeRole";
import type { NodeSummary } from "../../api/gen/NodeSummary";
import type { ZtpAdoptBody } from "../../api/gen/ZtpAdoptBody";
import { discoveredName } from "../../features/devices/adopt/BatchDialog";
import { pollDiscovered } from "../../features/devices/adopt/DiscoveredCard";
import { pollInbox } from "../../features/devices/ztp/ZtpCard";
import { api, errorText } from "../../lib/api";
import { type JobsState, sshTarget } from "../../lib/jobs";
import * as strings from "../../lib/strings";
import { Badge, StatusDot } from "../../ui/Badge";
import { Button } from "../../ui/Button";
import { RequestError } from "../../ui/JobOutcome";
import { TextField } from "../../ui/TextField";
import { type Candidate, type Progress, Row, type Started, StartedRow } from "./DeviceRows";
import { Note } from "./RouterStep";

const t = strings.setup.devices;
const d = strings.discovered;

/** Why a discovered device can't be adopted yet. */
function blockedOf(node: Discovered): string | undefined {
  if (node.ip === null) return d.noAddress;
  if (node.host_key !== null) return undefined;
  if (node.probe === "probing") return `${d.probing}…`;
  return node.probe === "unreachable" ? d.unreachable : d.noKey;
}

/**
 * The wizard's optional Devices step (adoption.md, Path E; D-159): the access points the gateway
 * discovered, those that called home to the adoption inbox (not the adoption port's, whose
 * adoption needs an applied gateway), and the adopted ones still in observe mode,
 * chosen with their roles, adopted in bulk and managed. Nothing is pushed to them: the review's
 * Apply carries the site to every managed node.
 */
export function DevicesStep(props: {
  nodes: readonly NodeSummary[];
  jobs: JobsState;
  addJobs: (jobs: readonly Job[]) => void;
  onBack: () => void;
  onNext: () => void;
}) {
  const report = pollDiscovered();
  const { inbox } = pollInbox();
  const [selected, setSelected] = createSignal<ReadonlySet<string>>(new Set());
  const [roles, setRoles] = createSignal<Readonly<Record<string, NodeRole>>>({});
  const [password, setPassword] = createSignal("");
  const [busy, setBusy] = createSignal(false);
  const [error, setError] = createSignal<string>();
  const [started, setStarted] = createSignal<readonly Started[]>([]);
  /** The devices whose management was asked for, so an effect's rerun asks once. */
  const requested = new Set<string>();

  const job = (id: JobId | undefined) => (id === undefined ? undefined : props.jobs.byId[id]);
  const progressOf = (entry: Started): Progress => {
    if (entry.error !== undefined) return "failed";
    if (entry.manage !== undefined) {
      const state = job(entry.manage)?.state;
      return state === "succeeded" ? "managed" : state === "failed" ? "failed" : "managing";
    }
    const state = job(entry.adopt)?.state;
    if (state === "failed") return "failed";
    return state === "succeeded" ? "managing" : "adopting";
  };
  /** The devices the step works on now: not offered again until they fail. */
  const busyKeys = createMemo(
    () => new Set(started().flatMap((s) => (progressOf(s) === "failed" ? [] : [s.key]))),
  );
  const running = () =>
    started().some((s) => progressOf(s) === "adopting" || progressOf(s) === "managing");

  const candidates = createMemo<Candidate[]>(() => {
    const out: Candidate[] = [];
    const macs = new Set<string>();
    for (const device of inbox()?.pending ?? []) {
      macs.add(device.mac);
      // The adoption port's Configure step needs the revision the gateway holds: after the
      // first apply, under Devices.
      if (device.source.kind === "port") continue;
      out.push({
        key: device.mac,
        name: device.hostname || device.model || device.mac,
        detail: [device.model, device.mac].filter(Boolean).join(" · "),
        address: device.address,
        fingerprint: device.fingerprint,
        role: device.role && device.role !== "gateway" ? device.role : "ap",
        locked: device.locked,
        blocked: undefined,
        source: { kind: "waiting", device },
      });
    }
    for (const node of report()?.nodes ?? []) {
      if (macs.has(node.mac)) continue;
      out.push({
        key: node.mac,
        name: discoveredName(node),
        detail: node.mac,
        address: node.ip,
        fingerprint: node.host_key?.fingerprint ?? null,
        role: "ap",
        locked: false,
        blocked: blockedOf(node),
        source: { kind: "discovered", node },
      });
    }
    for (const node of props.nodes) {
      if (node.role === "gateway" || node.mode !== "observe") continue;
      out.push({
        key: `node:${node.id}`,
        name: node.name,
        detail: [node.model, strings.devices.role[node.role]].filter(Boolean).join(" · "),
        address: node.host,
        fingerprint: null,
        role: node.role,
        locked: false,
        blocked: undefined,
        source: { kind: "observed", node },
      });
    }
    return out.filter((c) => !busyKeys().has(c.key));
  });
  const chosen = () => candidates().filter((c) => selected().has(c.key) && !c.blocked);
  const roleOf = (c: Candidate) => roles()[c.key] ?? c.role;
  const asksPassword = () =>
    chosen().some(
      (c) => c.source.kind === "discovered" || (c.source.kind === "waiting" && c.locked),
    );
  const managed = () =>
    props.nodes.filter((node) => node.role !== "gateway" && node.mode === "managed");

  const update = (key: string, patch: Partial<Started>) =>
    setStarted((list) => list.map((s) => (s.key === key ? { ...s, ...patch } : s)));
  const manage = async (key: string, node: NodeId) => {
    requested.add(key);
    try {
      const started = await api.nodes.manage(node, true);
      props.addJobs([started]);
      update(key, { manage: started.id });
    } catch (err) {
      update(key, { error: errorText(err) });
    }
  };
  // An adopted device is managed next, so the review's Apply carries the site to it.
  createEffect(
    () =>
      started().flatMap((s) => {
        const adopted = job(s.adopt);
        const node = adopted?.state === "succeeded" ? adopted.node : null;
        return node !== null && s.manage === undefined && s.error === undefined
          ? [[s.key, node] as const]
          : [];
      }),
    (ready) => {
      for (const [key, node] of ready) if (!requested.has(key)) void manage(key, node);
    },
  );

  /** Adopts and manages `list`; `anyway` overrides the release check (D-145). */
  const start = async (list: readonly Candidate[], anyway = false) => {
    if (busy() || list.length === 0) return;
    setBusy(true);
    setError(undefined);
    for (const c of list) requested.delete(c.key);
    const keys = new Set(list.map((c) => c.key));
    setStarted((before) => [
      ...before.filter((s) => !keys.has(s.key)),
      ...list.map((c) => ({
        key: c.key,
        name: c.name,
        discovered: c.source.kind === "discovered",
      })),
    ]);
    setSelected(new Set<string>());
    try {
      const found = list.flatMap((c) =>
        c.source.kind === "discovered" ? [{ c, node: c.source.node }] : [],
      );
      if (found.length > 0) {
        const body: BatchAdoptBody = {
          nodes: found.map(({ c, node }) => ({
            host: node.ip ?? "",
            host_key: node.host_key?.host_key ?? "",
            role: roleOf(c),
          })),
        };
        if (password()) body.password = password();
        if (anyway) body.allow_unsupported_release = true;
        try {
          const result = await api.adopt.batch(body);
          props.addJobs(result.jobs);
          for (const { c, node } of found) {
            const target = sshTarget(node.ip ?? "");
            const adopting = result.jobs.find((j) => j.target === target);
            const refused = result.refused.find((r) => sshTarget(r.host, r.port) === target);
            update(c.key, adopting ? { adopt: adopting.id } : { error: refused?.reason ?? "" });
          }
        } catch (err) {
          for (const { c } of found) update(c.key, { error: errorText(err) });
        }
      }
      for (const c of list) {
        if (c.source.kind === "waiting") {
          const body: ZtpAdoptBody = { role: roleOf(c) };
          if (c.locked && password()) body.password = password();
          try {
            const adopting = await api.ztp.adopt(c.source.device.mac, body);
            props.addJobs([adopting]);
            update(c.key, { adopt: adopting.id });
          } catch (err) {
            update(c.key, { error: errorText(err) });
          }
        } else if (c.source.kind === "observed") {
          await manage(c.key, c.source.node.id);
        }
      }
    } catch (err) {
      setError(errorText(err));
    } finally {
      setBusy(false);
    }
  };
  /** The discovered devices whose adoption failed on their release only. */
  const unsupported = () =>
    started().flatMap((s) => {
      if (!s.discovered || job(s.adopt)?.error?.code !== "unsupported_release") return [];
      const c = candidates().find((c) => c.key === s.key);
      return c ? [c] : [];
    });

  return (
    <div class="flex flex-col gap-5">
      <div>
        <h2 class="font-semibold text-lg tracking-tight">{t.heading}</h2>
        <p class="mt-1.5 text-fg-muted text-sm">{t.intro}</p>
      </div>

      <Show
        when={candidates().length > 0}
        fallback={
          <Show when={started().length === 0 && managed().length === 0}>
            <Show
              when={report() || inbox()}
              fallback={
                <p role="status" class="flex items-center gap-2 text-fg-muted text-sm">
                  <StatusDot tone="info" pulse />
                  {t.searching}
                </p>
              }
            >
              <Note tone="info" title={t.none} text={t.noneHint} />
            </Show>
          </Show>
        }
      >
        <section class="flex flex-col gap-3" aria-label={t.found}>
          <div class="flex flex-wrap items-baseline justify-between gap-3">
            <h3 class="font-semibold">{t.found}</h3>
            <Show when={report()?.scanning}>
              <span role="status" class="flex items-center gap-1.5 text-fg-muted text-xs">
                <StatusDot tone="info" pulse />
                {d.scanning}
              </span>
            </Show>
          </div>
          <p class="-mt-2 text-fg-muted text-sm">{t.foundHint}</p>
          <ul class="divide-y divide-edge rounded-control border border-edge">
            <For each={candidates()} keyed={(c) => c.key}>
              {(c) => (
                <Row
                  candidate={c()}
                  selected={selected().has(c().key)}
                  role={roleOf(c())}
                  onSelect={(on) =>
                    setSelected((now) => {
                      const next = new Set(now);
                      if (on) next.add(c().key);
                      else next.delete(c().key);
                      return next;
                    })
                  }
                  onRole={(role) => setRoles((now) => ({ ...now, [c().key]: role }))}
                />
              )}
            </For>
          </ul>
          <Show when={asksPassword()}>
            <TextField
              label={t.password}
              name="password"
              type="password"
              autocomplete="off"
              value={password()}
              onInput={setPassword}
              hint={t.passwordHint}
            />
          </Show>
          <div class="flex justify-end">
            <Button
              variant="secondary"
              disabled={busy() || chosen().length === 0}
              onClick={() => void start(chosen())}
            >
              {t.adopt(chosen().length)}
            </Button>
          </div>
        </section>
      </Show>

      <Show when={started().length > 0}>
        <ul class="flex flex-col gap-2" aria-label={t.adopting}>
          <For each={started()} keyed={(s) => s.key}>
            {(s) => <StartedRow entry={s()} progress={progressOf(s())} jobs={props.jobs} />}
          </For>
        </ul>
        <Show when={unsupported().length > 0}>
          <div class="flex flex-wrap items-center justify-end gap-3">
            <p class="mr-auto text-fg-muted text-sm">{t.anywayHint}</p>
            <Button
              variant="secondary"
              disabled={busy()}
              onClick={() => void start(unsupported(), true)}
            >
              {t.anyway(unsupported().length)}
            </Button>
          </div>
        </Show>
      </Show>

      <Show when={managed().length > 0}>
        <section class="flex flex-col gap-2" aria-label={t.carried}>
          <h3 class="font-semibold">{t.carried}</h3>
          <p class="-mt-1 text-fg-muted text-sm">{t.carriedHint}</p>
          <ul class="flex flex-wrap gap-2">
            <For each={managed()}>
              {(node) => (
                <li>
                  <Badge icon={CircleCheck} tone="ok">
                    {node.name} · {strings.devices.role[node.role]}
                  </Badge>
                </li>
              )}
            </For>
          </ul>
        </section>
      </Show>

      <RequestError text={error()} />
      <div class="flex flex-wrap items-center justify-end gap-2">
        <Show when={running()}>
          <p class="mr-auto text-fg-muted text-sm">{t.wait}</p>
        </Show>
        <Button variant="ghost" onClick={props.onBack}>
          {strings.setup.back}
        </Button>
        <Button variant="primary" disabled={running() || busy()} onClick={props.onNext}>
          {strings.setup.next}
        </Button>
      </div>
    </div>
  );
}
