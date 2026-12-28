import type { IconNode } from "lucide";
import { Cpu, FlaskConical, Server, Users } from "lucide";
import { createEffect, createSignal, For } from "solid-js";
import type { Network } from "../../api/gen/Network";
import type { Purpose } from "../../api/gen/Purpose";
import { api, errorText } from "../../lib/api";
import * as strings from "../../lib/strings";
import { Button } from "../../ui/Button";
import { confirmDiscard, Dialog, DialogFooter } from "../../ui/Dialog";
import { focusFirstInvalid } from "../../ui/FormField";
import { Icon } from "../../ui/Icon";
import { RequestError } from "../../ui/JobOutcome";
import { TextField } from "../../ui/TextField";
import { CONTROL_BORDER } from "../../ui/tokens";

const t = strings.networks;

const PURPOSES: [Exclude<Purpose, "default">, IconNode][] = [
  ["iot", Cpu],
  ["guest", Users],
  ["mgmt", Server],
  ["custom", FlaskConical],
];

/**
 * The first step of a new network: its purpose and, optionally, its VLAN; the address plan
 * (`GET v1/ipam/network`) suggests the rest, which the editor opens with.
 */
export function NewNetworkDialog(props: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  onChosen: (network: Network) => void;
}) {
  const [purpose, setPurpose] = createSignal<Exclude<Purpose, "default">>("iot");
  const [vlan, setVlan] = createSignal("");
  const [vlanError, setVlanError] = createSignal<string>();
  const [failure, setFailure] = createSignal<string>();
  const [busy, setBusy] = createSignal(false);
  // The chooser stays mounted between opens: each opening starts from a fresh snapshot.
  let initial = { purpose: "iot" as Exclude<Purpose, "default">, vlan: "" };
  createEffect(
    () => props.open,
    (open) => {
      if (!open) return;
      initial = { purpose: "iot", vlan: "" };
      setPurpose(initial.purpose);
      setVlan(initial.vlan);
      setVlanError(undefined);
      setFailure(undefined);
    },
  );
  const dirty = () => purpose() !== initial.purpose || vlan() !== initial.vlan;
  const canClose = () =>
    confirmDiscard({ busy: busy(), dirty: dirty(), message: strings.networks.editor.discard });

  const next = async (form?: HTMLFormElement) => {
    const text = vlan().trim();
    const id = text === "" ? undefined : Number(text);
    if (id !== undefined && !(Number.isInteger(id) && id >= 1 && id <= 4094)) {
      setVlanError(t.errors.vlan);
      focusFirstInvalid(form);
      return;
    }
    setBusy(true);
    setFailure(undefined);
    try {
      props.onChosen(await api.ipam.network(purpose(), id));
    } catch (err) {
      setFailure(errorText(err));
    } finally {
      setBusy(false);
    }
  };

  return (
    <Dialog
      open={props.open}
      onOpenChange={props.onOpenChange}
      confirmClose={canClose}
      title={t.choose.title}
      description={t.choose.description}
    >
      <form
        class="flex flex-col gap-4 px-5 pb-5"
        onSubmit={(event) => {
          event.preventDefault();
          const form = event.currentTarget;
          void next(form);
        }}
      >
        <fieldset class="grid gap-2 sm:grid-cols-2">
          <legend class="sr-only">{t.editor.purpose}</legend>
          <For each={PURPOSES}>
            {([value, icon]) => (
              <button
                type="button"
                aria-pressed={purpose() === value ? "true" : "false"}
                onClick={() => setPurpose(value)}
                class={[
                  "flex items-start gap-3 rounded-control border p-3 text-left transition-colors",
                  purpose() === value
                    ? "border-accent bg-accent/10"
                    : `${CONTROL_BORDER} hover:bg-raised`,
                ]}
              >
                <Icon icon={icon} class="mt-0.5 size-4 shrink-0 text-fg-muted" />
                <span class="min-w-0">
                  <span class="block font-medium text-sm">{t.purpose[value]}</span>
                  <span class="mt-0.5 block text-fg-muted text-xs">{t.purposeHint[value]}</span>
                </span>
              </button>
            )}
          </For>
        </fieldset>
        <TextField
          label={t.choose.vlan}
          value={vlan()}
          onInput={(value) => {
            setVlan(value);
            setVlanError(undefined);
          }}
          hint={t.choose.vlanHint}
          error={vlanError()}
        />
        <RequestError text={failure()} />
        <DialogFooter>
          <Button
            variant="ghost"
            onClick={() => {
              if (canClose()) props.onOpenChange(false);
            }}
            disabled={busy()}
          >
            {t.editor.cancel}
          </Button>
          <Button type="submit" variant="primary" disabled={busy()}>
            {t.choose.next}
          </Button>
        </DialogFooter>
      </form>
    </Dialog>
  );
}
