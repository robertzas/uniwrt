import type { JSX } from "@solidjs/web";
import { createSignal, For, Match, Show, Switch, untrack } from "solid-js";
import type { AdoptBody } from "../../../api/gen/AdoptBody";
import type { Job } from "../../../api/gen/Job";
import type { JobErrorCode } from "../../../api/gen/JobErrorCode";
import type { JobId } from "../../../api/gen/JobId";
import type { NodeId } from "../../../api/gen/NodeId";
import type { NodeRole } from "../../../api/gen/NodeRole";
import type { ProbeResult } from "../../../api/gen/ProbeResult";
import { ApiError, api } from "../../../lib/api";
import type { JobsState } from "../../../lib/jobs";
import { Button } from "../../../ui/Button";
import { Checkbox } from "../../../ui/Checkbox";
import { confirmDiscard, Dialog, DialogFooter } from "../../../ui/Dialog";
import { createStepFocus } from "../../../ui/focus";
import { JobErrorNote, JobSuccessNote, RequestError } from "../../../ui/JobOutcome";
import { JobSteps } from "../../../ui/JobSteps";
import { TextField } from "../../../ui/TextField";
import { CONTROL_BORDER } from "../../../ui/tokens";
import * as strings from "../strings";
import { formatAddress, parseAddress } from "./address";
import { HostKey } from "./HostKey";

const s = strings.adopt;

export interface AdoptDialogProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  /** The address to start with, such as a discovered device's. */
  host?: string | undefined;
  jobs: JobsState;
  /** Adds the job a request answered with, before the `jobs` topic reports it. */
  addJobs: (jobs: readonly Job[]) => void;
  onOpenDevice: (id: NodeId) => void;
  /** Whether `id` is a gateway that waits for its setup: the dialog then leads to the wizard. */
  newGateway?: (id: NodeId) => boolean;
}

/** The adoption wizard: the address and password, the fingerprint to confirm, the job live. */
export function AdoptDialog(props: AdoptDialogProps) {
  let canClose = () => true;
  return (
    <Dialog
      open={props.open}
      onOpenChange={props.onOpenChange}
      confirmClose={() => canClose()}
      title={s.title}
      initialFocus={() =>
        document.querySelector<HTMLElement>("[data-autofocus] input") ?? undefined
      }
    >
      <Wizard
        {...props}
        registerClose={(close) => {
          canClose = close;
        }}
      />
    </Dialog>
  );
}

type Stage =
  | { kind: "address" }
  | { kind: "confirm"; probe: ProbeResult }
  | { kind: "progress"; probe: ProbeResult; job: JobId };

function requestError(error: unknown): string {
  return error instanceof ApiError ? error.message : strings.auth.unreachable.title;
}

/** The dialog's body; Kobalte mounts it on open, so every adoption starts afresh. */
function Wizard(props: AdoptDialogProps & { registerClose?: (close: () => boolean) => void }) {
  const [stage, setStage] = createSignal<Stage>({ kind: "address" });
  const initialHost = untrack(() => props.host ?? "");
  const [address, setAddress] = createSignal(initialHost);
  const [addressError, setAddressError] = createSignal<string>();
  const [password, setPassword] = createSignal("");
  const [remember, setRemember] = createSignal(false);
  const [name, setName] = createSignal("");
  const [role, setRole] = createSignal<NodeRole>();
  const [pending, setPending] = createSignal(false);
  const [error, setError] = createSignal<string>();
  const focus = createStepFocus(
    () => stage().kind,
    () => {
      const current = stage();
      if (current.kind === "confirm") return s.confirm.title;
      if (current.kind === "progress") {
        return s.progress.title(formatAddress(current.probe.host, current.probe.port));
      }
      return s.title;
    },
  );
  const dirty = () => {
    if (stage().kind === "progress") return false;
    return (
      address() !== initialHost ||
      password() !== "" ||
      remember() ||
      name() !== "" ||
      role() !== undefined
    );
  };
  const canClose = () =>
    confirmDiscard({ busy: pending(), dirty: dirty(), message: strings.common.discard });
  props.registerClose?.(canClose);
  const close = () => {
    if (canClose()) props.onOpenChange(false);
  };

  const run = async (work: () => Promise<void>) => {
    if (pending()) return;
    setPending(true);
    setError(undefined);
    try {
      await work();
    } catch (e) {
      setError(requestError(e));
    } finally {
      setPending(false);
    }
  };

  const readKey = () =>
    run(async () => {
      const target = parseAddress(address());
      if (!target) {
        setAddressError(s.addressInvalid);
        return;
      }
      setAddressError(undefined);
      setStage({ kind: "confirm", probe: await api.adopt.probe(target) });
    });

  /** Starts the adoption; `anyway` overrides the release check (D-145). */
  const adopt = (probe: ProbeResult, anyway = false) =>
    run(async () => {
      const body: AdoptBody = { host: probe.host, host_key: probe.host_key };
      if (anyway) body.allow_unsupported_release = true;
      if (probe.port !== 22) body.port = probe.port;
      if (password()) {
        body.password = password();
        if (remember()) body.remember_password = true;
      }
      const display = name().trim();
      if (display) body.name = display;
      const chosen = role();
      if (chosen) body.role = chosen;
      const job = await api.adopt.start(body);
      props.addJobs([job]);
      setStage({ kind: "progress", probe, job: job.id });
    });

  /** What a failure's action does: go back to the step whose input it concerns, or retry. */
  const recover = (code: JobErrorCode, probed: ProbeResult) => {
    switch (code) {
      case "auth_rejected":
        setPassword("");
        setStage({ kind: "address" });
        break;
      case "host_key_mismatch":
        setStage({ kind: "address" });
        void readKey();
        break;
      case "already_adopted":
      case "identity_mismatch":
        props.onOpenChange(false);
        break;
      case "unreachable":
      case "unsupported":
        setStage({ kind: "address" });
        break;
      case "unsupported_release":
        void adopt(probed, true);
        break;
      default:
        void adopt(probed);
    }
  };

  const confirming = () => {
    const current = stage();
    return current.kind === "confirm" ? current : undefined;
  };
  const progressing = () => {
    const current = stage();
    return current.kind === "progress" ? current : undefined;
  };

  const reset = () => {
    setAddress("");
    setPassword("");
    setRemember(false);
    setName("");
    setRole(undefined);
    setError(undefined);
    setStage({ kind: "address" });
  };

  return (
    <div class="px-5 pt-1 pb-5">
      <p role="status" aria-live="polite" class="sr-only">
        {focus.announcement()}
      </p>
      <div ref={focus.ref} tabindex="-1" class="outline-none">
        <Switch>
          <Match when={stage().kind === "address"}>
            <form
              class="flex flex-col gap-4"
              onSubmit={(event) => {
                event.preventDefault();
                void readKey();
              }}
            >
              <p class="text-fg-muted text-sm">{s.description}</p>
              <RequestError text={error()} />
              <div data-autofocus>
                <TextField
                  label={s.address}
                  name="address"
                  value={address()}
                  onInput={setAddress}
                  hint={s.addressHint}
                  error={addressError()}
                  autocomplete="off"
                  required
                />
              </div>
              <TextField
                label={s.password}
                name="password"
                type="password"
                autocomplete="off"
                value={password()}
                onInput={(value) => {
                  setPassword(value);
                  if (!value) setRemember(false);
                }}
                hint={s.passwordHint}
              />
              <Checkbox
                label={s.remember}
                hint={s.rememberHint}
                checked={remember()}
                onChange={setRemember}
                disabled={!password()}
              />
              <Footer>
                <Button onClick={() => close()}>{s.cancel}</Button>
                <Button type="submit" variant="primary" disabled={pending()}>
                  {pending() ? s.probing : s.next}
                </Button>
              </Footer>
            </form>
          </Match>
          <Match when={confirming()}>
            {(confirm) => (
              <Confirm
                probe={confirm().probe}
                name={name()}
                onName={setName}
                role={role()}
                onRole={setRole}
                error={error()}
                pending={pending()}
                onBack={() => {
                  setError(undefined);
                  setStage({ kind: "address" });
                }}
                onAdopt={(probe) => void adopt(probe)}
              />
            )}
          </Match>
          <Match when={progressing() && props.jobs.byId[progressing()?.job ?? -1]}>
            {(job) => (
              <Progress
                job={job()}
                address={formatAddress(progressing()?.probe.host ?? "", progressing()?.probe.port)}
                pending={pending()}
                error={error()}
                onRecover={(code) => {
                  const current = progressing();
                  if (current) recover(code, current.probe);
                }}
                onOpenDevice={props.onOpenDevice}
                newGateway={props.newGateway}
                onAnother={reset}
                onClose={() => close()}
              />
            )}
          </Match>
        </Switch>
      </div>
    </div>
  );
}

function Footer(props: { children: JSX.Element }) {
  return <DialogFooter class="mt-2">{props.children}</DialogFooter>;
}

const roles: { value: NodeRole | undefined; label: string }[] = [
  { value: undefined, label: s.confirm.roleAuto },
  { value: "gateway", label: strings.devices.role.gateway },
  { value: "ap", label: strings.devices.role.ap },
  { value: "bridge", label: strings.devices.role.bridge },
];

function Confirm(props: {
  probe: ProbeResult;
  name: string;
  onName: (name: string) => void;
  role: NodeRole | undefined;
  onRole: (role: NodeRole | undefined) => void;
  error: string | undefined;
  pending: boolean;
  onBack: () => void;
  onAdopt: (probe: ProbeResult) => void;
}) {
  return (
    <form
      class="flex flex-col gap-4"
      onSubmit={(event) => {
        event.preventDefault();
        props.onAdopt(props.probe);
      }}
    >
      <div>
        <h3 class="font-medium text-sm">{s.confirm.title}</h3>
        <p class="mt-1 text-fg-muted text-sm">{s.confirm.description}</p>
      </div>
      <RequestError text={props.error} />
      <HostKey probe={props.probe} />
      <TextField
        label={s.confirm.name}
        name="name"
        value={props.name}
        onInput={props.onName}
        hint={s.confirm.nameHint}
        autocomplete="off"
      />
      <fieldset>
        <legend class="font-medium text-fg text-sm">{s.confirm.role}</legend>
        <div class={["mt-1.5 inline-flex rounded-control border bg-canvas p-0.5", CONTROL_BORDER]}>
          <For each={roles}>
            {(option) => (
              <label
                class={[
                  "cursor-pointer rounded-[calc(var(--radius-control)-2px)] px-3 py-1 text-sm has-focus-visible:ring-2 has-focus-visible:ring-accent/40",
                  props.role === option.value
                    ? "bg-surface font-medium text-fg shadow-sm"
                    : "text-fg-muted hover:text-fg",
                ]}
              >
                <input
                  type="radio"
                  name="role"
                  class="sr-only"
                  checked={props.role === option.value}
                  onChange={() => props.onRole(option.value)}
                />
                {option.label}
              </label>
            )}
          </For>
        </div>
        <Show when={props.role === undefined}>
          <p class="mt-1.5 text-fg-subtle text-xs">{s.confirm.roleAutoHint}</p>
        </Show>
        <Show when={props.role === "bridge"}>
          <p class="mt-1.5 text-fg-subtle text-xs">{s.confirm.roleBridgeHint}</p>
        </Show>
      </fieldset>
      <Footer>
        <Button onClick={() => props.onBack()}>{s.back}</Button>
        <Button type="submit" variant="primary" disabled={props.pending}>
          {props.pending ? s.confirm.starting : s.confirm.submit}
        </Button>
      </Footer>
    </form>
  );
}

function Progress(props: {
  job: Job;
  address: string;
  pending: boolean;
  error: string | undefined;
  onRecover: (code: JobErrorCode) => void;
  onOpenDevice: (id: NodeId) => void;
  newGateway?: ((id: NodeId) => boolean) | undefined;
  onAnother: () => void;
  onClose: () => void;
}) {
  return (
    <div class="flex flex-col gap-4">
      <h3 class="font-medium text-sm">{s.progress.title(props.address)}</h3>
      <JobSteps job={props.job} />
      <RequestError text={props.error} />
      <Switch>
        <Match when={props.job.state === "running"}>
          <p class="text-fg-subtle text-xs">{s.progress.running}</p>
          <Footer>
            <Button onClick={() => props.onClose()}>{s.progress.close}</Button>
          </Footer>
        </Match>
        <Match when={props.job.state === "succeeded"}>
          <JobSuccessNote text={s.progress.succeeded} />
          <Footer>
            <Button onClick={() => props.onAnother()}>{s.progress.another}</Button>
            <Show when={props.job.node}>
              {(node) => (
                <Show
                  when={props.newGateway?.(node())}
                  fallback={
                    <Button variant="primary" onClick={() => props.onOpenDevice(node())}>
                      {s.progress.open}
                    </Button>
                  }
                >
                  <Button onClick={() => props.onOpenDevice(node())}>{s.progress.open}</Button>
                  <a
                    href="/setup"
                    class="inline-flex h-8 items-center rounded-control bg-accent-fill px-3 font-medium text-on-accent text-sm hover:brightness-110"
                  >
                    {strings.setup.open}
                  </a>
                </Show>
              )}
            </Show>
          </Footer>
        </Match>
        <Match when={props.job.error}>
          {(error) => (
            <>
              <JobErrorNote error={error()} />
              <Footer>
                <Button onClick={() => props.onClose()}>{s.progress.close}</Button>
                <Show when={error().code !== "already_adopted"}>
                  <Button
                    variant="primary"
                    disabled={props.pending}
                    onClick={() => props.onRecover(error().code)}
                  >
                    {strings.job.error[error().code].action}
                  </Button>
                </Show>
              </Footer>
            </>
          )}
        </Match>
      </Switch>
    </div>
  );
}
