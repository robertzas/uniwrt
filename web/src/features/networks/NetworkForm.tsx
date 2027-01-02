import { createUniqueId, For, Show } from "solid-js";
import type { Network } from "../../api/gen/Network";
import type { Purpose } from "../../api/gen/Purpose";
import type { SiteConfig } from "../../api/gen/SiteConfig";
import * as strings from "../../lib/strings";
import { Checkbox } from "../../ui/Checkbox";
import { FormField, INPUT } from "../../ui/FormField";
import { TextField } from "../../ui/TextField";
import { CONTROL_BORDER } from "../../ui/tokens";
import type { DraftErrors, NetworkDraft } from "./draft";
import { Ipv4Fields } from "./Ipv4Fields";
import { ReservationsField } from "./ReservationsField";

const t = strings.networks.editor;
const PURPOSES: Purpose[] = ["iot", "guest", "mgmt", "custom"];

/**
 * A network's fields (network.md, Networks): general, IPv4 and DHCP with its options and PXE,
 * IPv6, behaviour and reservations. The editor's dialog and the setup wizard's main network
 * (D-159) hold the draft and save it.
 */
export function NetworkForm(props: {
  draft: NetworkDraft;
  errors: DraftErrors;
  /** The network as saved, or as the address plan suggests a new one. */
  network: Network;
  isNew: boolean;
  config: SiteConfig;
  /** IPv4 can't be turned off (the setup wizard's main network). */
  ipv4Required?: boolean;
  change: (next: Partial<NetworkDraft>) => void;
}) {
  const id = createUniqueId();
  return (
    <>
      <section class="flex flex-col gap-3" aria-label={t.general}>
        <h3 class="font-semibold text-sm">{t.general}</h3>
        <div class="grid gap-3 sm:grid-cols-2">
          <TextField
            label={t.name}
            value={props.draft.name}
            onInput={(name) => props.change({ name })}
            error={props.errors.name}
          />
          <Show
            when={props.isNew}
            fallback={
              <FormField label={t.id} hint={t.idHint}>
                <p class="flex h-9 items-center font-mono text-fg-muted text-sm">
                  {props.network.id}
                </p>
              </FormField>
            }
          >
            <TextField
              label={t.id}
              value={props.draft.id}
              onInput={(id) => props.change({ id })}
              hint={t.idHint}
              error={props.errors.id}
            />
          </Show>
          <Show when={props.network.purpose !== "default"}>
            <FormField label={t.purpose} for={`${id}-purpose`}>
              <select
                id={`${id}-purpose`}
                class={[INPUT, CONTROL_BORDER]}
                value={props.draft.purpose}
                onChange={(event) =>
                  props.change({ purpose: event.currentTarget.value as Purpose })
                }
              >
                <For each={PURPOSES}>
                  {(purpose) => (
                    <option value={purpose}>{strings.networks.purpose[purpose]}</option>
                  )}
                </For>
              </select>
            </FormField>
          </Show>
          <TextField
            label={t.vlan}
            value={props.draft.vlan}
            onInput={(vlan) => props.change({ vlan })}
            hint={t.vlanHint}
            error={props.errors.vlan}
          />
        </div>
      </section>
      <Ipv4Fields
        draft={props.draft}
        errors={props.errors}
        domain={props.config.site.domain}
        required={props.ipv4Required}
        change={props.change}
      />
      <section class="flex flex-col gap-3" aria-label={t.ipv6}>
        <h3 class="font-semibold text-sm">{t.ipv6}</h3>
        <div class="grid gap-3 sm:grid-cols-2">
          <FormField
            label={t.ipv6Mode}
            for={`${id}-ipv6`}
            error={props.errors.ipv6}
            hint={props.config.addressing.ula === null ? t.noUla : undefined}
          >
            <select
              id={`${id}-ipv6`}
              class={[INPUT, CONTROL_BORDER]}
              value={props.draft.ipv6}
              onChange={(event) =>
                props.change({ ipv6: event.currentTarget.value as NetworkDraft["ipv6"] })
              }
            >
              <For each={["off", "ula", "delegated", "both"] as const}>
                {(mode) => (
                  <option
                    value={mode}
                    disabled={
                      (mode === "ula" || mode === "both") &&
                      props.config.addressing.ula === null &&
                      props.draft.ipv6 !== mode
                    }
                  >
                    {t.ipv6Modes[mode]}
                  </option>
                )}
              </For>
            </select>
          </FormField>
          <Show when={props.draft.ipv6 !== "off"}>
            <FormField
              label={t.ipv6Clients}
              for={`${id}-ipv6-clients`}
              error={props.errors.ipv6Clients}
            >
              <select
                id={`${id}-ipv6-clients`}
                class={[INPUT, CONTROL_BORDER]}
                value={props.draft.ipv6Clients}
                onChange={(event) =>
                  props.change({
                    ipv6Clients: event.currentTarget.value as NetworkDraft["ipv6Clients"],
                  })
                }
              >
                <For each={["slaac", "slaac_stateless", "slaac_stateful", "stateful"] as const}>
                  {(mode) => <option value={mode}>{t.ipv6ClientModes[mode]}</option>}
                </For>
              </select>
            </FormField>
          </Show>
        </div>
      </section>
      <section class="flex flex-col gap-3" aria-label={t.behaviour}>
        <h3 class="font-semibold text-sm">{t.behaviour}</h3>
        <Checkbox
          checked={props.draft.isolation}
          onChange={(isolation) => props.change({ isolation })}
          label={t.isolation}
          hint={t.isolationHint}
        />
        <Checkbox
          checked={props.draft.mdns}
          onChange={(mdns) => props.change({ mdns })}
          label={t.mdns}
          hint={t.mdnsHint}
        />
        <Checkbox
          checked={props.draft.igmp}
          onChange={(igmp) => props.change({ igmp })}
          label={t.igmp}
          hint={t.igmpHint}
        />
      </section>
      <Show when={(props.draft.ipv4 || props.ipv4Required) && props.draft.dhcp}>
        <ReservationsField
          reservations={props.draft.reservations}
          errors={props.errors}
          onChange={(reservations) => props.change({ reservations })}
        />
      </Show>
    </>
  );
}
