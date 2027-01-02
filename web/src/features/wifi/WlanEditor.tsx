import { createSignal, createUniqueId, For, Show, untrack } from "solid-js";
import type { NodeScope } from "../../api/gen/NodeScope";
import type { SiteView } from "../../api/gen/SiteView";
import type { Wlan } from "../../api/gen/Wlan";
import type { WlanSecurity } from "../../api/gen/WlanSecurity";
import { ApiError, errorText } from "../../lib/api";
import { saveSite, sortNetworks } from "../../lib/site";
import { Button } from "../../ui/Button";
import { Checkbox } from "../../ui/Checkbox";
import { confirmDiscard, Dialog, DialogFooter } from "../../ui/Dialog";
import { FormField, focusFirstInvalid, SELECT } from "../../ui/FormField";
import { focusOnMount } from "../../ui/focus";
import { RequestError } from "../../ui/JobOutcome";
import { SavedRevision } from "../../ui/SavedRevision";
import { ScheduleField } from "../../ui/ScheduleField";
import { Segmented } from "../../ui/Segmented";
import { TextField } from "../../ui/TextField";
import { TOGGLE, toggled } from "../../ui/Weekdays";
import { BandSecurity } from "./BandSecurity";
import {
  BANDS,
  type DraftErrors,
  draftModes,
  draftOf,
  errorsOfIssues,
  type FastRoaming,
  fastRoams,
  needsPassphrase,
  type Preset,
  presetWlan,
  SECURITIES,
  type WlanDraft,
  withWlan,
  wlanOf,
} from "./draft";
import * as strings from "./strings";
import { BAND_DOT } from "./WlanRow";

const t = strings.wifi.editor;
const PRESETS: readonly Preset[] = ["main", "guest", "iot"];
const SCOPES: readonly NodeScope["scope"][] = ["all", "only", "except"];
const FAST: readonly FastRoaming[] = ["auto", "on", "off"];

/** What fast roaming does with the bands' security modes, or why it can't. */
function fastHint(draft: WlanDraft): { text: string; warn: boolean } {
  const modes = draftModes(draft);
  if (!modes.some(needsPassphrase)) return { text: t.fastNeedsPassphrase, warn: false };
  const wpa3 = modes.some((mode) => mode === "wpa3" || mode === "wpa2_wpa3");
  if (draft.fast === "on" && wpa3) return { text: t.fastWpa3, warn: true };
  if (draft.fast === "auto") return { text: t.fastAuto(fastRoams(modes, "auto")), warn: false };
  return { text: draft.fast === "on" ? t.fastOn : t.fastOff, warn: false };
}

/**
 * A WLAN's editor (wifi.md, WLANs): its name and network, security, bands, the devices that
 * broadcast it, options and schedule. A new one starts from a preset. A save is the site's next
 * revision; the server's issues come back on their fields.
 */
export function WlanEditor(props: {
  view: SiteView;
  /** The WLAN to edit; `undefined` adds one. */
  wlan: Wlan | undefined;
  nodes: readonly { id: number; name: string }[];
  onClose: () => void;
}) {
  // The editor mounts per open: its draft starts from the WLAN (or preset) it opened on.
  const opened = untrack(() => props.wlan ?? presetWlan("main", props.view.config));
  const isNew = untrack(() => props.wlan === undefined);
  const initial = untrack(() => draftOf(opened));
  const [preset, setPreset] = createSignal<Preset>("main");
  const [current, setCurrent] = createSignal<Wlan>(opened);
  const [draft, setDraft] = createSignal<WlanDraft>(initial);
  const dirty = () => JSON.stringify(draft()) !== JSON.stringify(initial);
  const errorIds = { bands: createUniqueId(), nodes: createUniqueId() };
  let form: HTMLFormElement | undefined;
  const [errors, setErrors] = createSignal<DraftErrors>({});
  const [other, setOther] = createSignal<string[]>([]);
  const [failure, setFailure] = createSignal<string>();
  const [busy, setBusy] = createSignal(false);
  const [saved, setSaved] = createSignal<number>();
  const [deleting, setDeleting] = createSignal(false);
  const others = () => props.view.config.wlans.filter((w) => w.id !== props.wlan?.id);
  const networks = () => sortNetworks(props.view.config.networks);
  const change = (next: Partial<WlanDraft>) => {
    setDraft((now) => ({ ...now, ...next }));
    setErrors({});
    setOther([]);
  };
  /** Another preset refills the form but keeps the name and passphrase typed so far. */
  const start = (next: Preset) => {
    const wlan = presetWlan(next, props.view.config);
    setPreset(next);
    setCurrent(wlan);
    setDraft((now) => ({ ...draftOf(wlan), ssid: now.ssid, passphrase: now.passphrase }));
    setErrors({});
  };
  const flip = <T,>(list: readonly T[], item: T): T[] =>
    list.includes(item) ? list.filter((other) => other !== item) : [...list, item];

  const store = async (
    edit: Wlan | { remove: string },
    message: string,
    secrets?: Record<string, string | null>,
  ) => {
    setBusy(true);
    setFailure(undefined);
    try {
      const view = await saveSite((config) => withWlan(config, edit), message, secrets);
      setSaved(view.revision.id);
    } catch (err) {
      if (err instanceof ApiError && err.issues.length > 0) {
        const mapped = errorsOfIssues(
          err.issues.filter((issue) => issue.severity === "error"),
          "remove" in edit ? edit.remove : edit.id,
        );
        setErrors(mapped.errors);
        setOther(mapped.other);
        setFailure(err.message);
        focusFirstInvalid(form);
      } else {
        setFailure(errorText(err));
      }
    } finally {
      setBusy(false);
    }
  };

  const canClose = () =>
    confirmDiscard({
      busy: busy(),
      dirty: saved() === undefined && dirty(),
      message: t.discard,
    });

  const save = () => {
    const { wlan, secrets, errors: found } = wlanOf(draft(), current(), others());
    if (!wlan) {
      setErrors(found);
      return;
    }
    void store(wlan, isNew ? t.messageNew(wlan.ssid) : t.message(wlan.ssid), secrets);
  };

  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) props.onClose();
      }}
      confirmClose={canClose}
      title={isNew ? t.titleNew : t.title(props.wlan?.ssid ?? "")}
      size="lg"
    >
      <Show
        when={saved() === undefined}
        fallback={
          <div class="flex flex-col gap-4 px-5 pb-5">
            <SavedRevision revision={saved() ?? 0} />
            <DialogFooter>
              <Button
                onClick={() => {
                  if (canClose()) props.onClose();
                }}
              >
                {t.close}
              </Button>
            </DialogFooter>
          </div>
        }
      >
        <form
          ref={(el) => {
            form = el;
          }}
          class="flex flex-col gap-6 px-5 pt-1 pb-5"
          onSubmit={(event) => {
            event.preventDefault();
            save();
            focusFirstInvalid(event.currentTarget);
          }}
        >
          <Show when={isNew}>
            <div class="flex flex-wrap items-center gap-3">
              <Segmented
                label={t.preset}
                value={preset()}
                options={PRESETS.map((value) => ({ value, label: t.presets[value] ?? value }))}
                onChange={start}
              />
              <p class="text-fg-muted text-xs">{t.presetHints[preset()]}</p>
            </div>
          </Show>
          <section class="flex flex-col gap-3" aria-label={t.general}>
            <h3 class="font-semibold text-sm">{t.general}</h3>
            <div class="grid gap-3 sm:grid-cols-2">
              <TextField
                label={t.ssid}
                name="ssid"
                autocomplete="off"
                value={draft().ssid}
                onInput={(ssid) => change({ ssid })}
                error={errors().ssid}
              />
              <FormField
                label={t.networkField}
                for="wlan-network"
                hint={t.networkHint}
                error={errors().network}
              >
                <select
                  id="wlan-network"
                  class={SELECT}
                  value={draft().network}
                  onChange={(event) => change({ network: event.currentTarget.value })}
                >
                  <For each={networks()}>
                    {(network) => <option value={network.id}>{network.name}</option>}
                  </For>
                </select>
              </FormField>
            </div>
            <Checkbox
              checked={draft().enabled}
              onChange={(enabled) => change({ enabled })}
              label={t.enabled}
              hint={t.enabledHint}
            />
          </section>
          <section class="flex flex-col gap-3" aria-label={t.securitySection}>
            <h3 class="font-semibold text-sm">{t.securitySection}</h3>
            <div class="grid gap-3 sm:grid-cols-2">
              <FormField
                label={t.mode}
                for="wlan-security"
                hint={strings.wifi.securityHint[draft().security]}
              >
                <select
                  id="wlan-security"
                  class={SELECT}
                  value={draft().security}
                  onChange={(event) =>
                    change({ security: event.currentTarget.value as WlanSecurity })
                  }
                >
                  <For each={SECURITIES}>
                    {(mode) => <option value={mode}>{strings.wifi.security[mode]}</option>}
                  </For>
                </select>
              </FormField>
              <Show when={draftModes(draft()).some(needsPassphrase)}>
                <TextField
                  label={t.passphrase}
                  name="wlan-passphrase"
                  type="password"
                  autocomplete="new-password"
                  value={draft().passphrase}
                  onInput={(passphrase) => change({ passphrase })}
                  hint={current().passphrase === null ? t.passphraseHint : t.passphraseKeep}
                  error={errors().passphrase}
                />
              </Show>
            </div>
          </section>
          <section
            class="flex flex-col gap-3"
            aria-label={t.bands}
            aria-describedby={errors().bands ? errorIds.bands : undefined}
          >
            <h3 class="font-semibold text-sm">{t.bands}</h3>
            <div class="flex flex-wrap gap-2">
              <For each={BANDS}>
                {(band) => (
                  <button
                    type="button"
                    aria-pressed={draft().bands.includes(band) ? "true" : "false"}
                    aria-invalid={errors().bands ? "true" : undefined}
                    aria-describedby={errors().bands ? errorIds.bands : undefined}
                    class={[TOGGLE, toggled(draft().bands.includes(band))]}
                    onClick={() => change({ bands: flip(draft().bands, band) })}
                  >
                    <span class={["size-2 rounded-full", BAND_DOT[band]]} aria-hidden="true" />
                    {strings.bands[band]}
                  </button>
                )}
              </For>
            </div>
            <p
              id={errorIds.bands}
              role={errors().bands ? "alert" : undefined}
              class={["text-xs", errors().bands ? "text-crit-text" : "text-fg-muted"]}
            >
              {errors().bands ?? t.bandsHint}
            </p>
            <BandSecurity
              bands={BANDS.filter((band) => draft().bands.includes(band))}
              security={draft().security}
              value={draft().bandSecurity}
              onChange={(bandSecurity) => change({ bandSecurity })}
            />
          </section>
          <section
            class="flex flex-col gap-3"
            aria-label={t.devices}
            aria-describedby={errors().nodes ? errorIds.nodes : undefined}
          >
            <h3 class="font-semibold text-sm">{t.devices}</h3>
            <Segmented
              class="self-start"
              label={t.scope}
              value={draft().scope}
              options={SCOPES.map((value) => ({ value, label: t.scopes[value] ?? value }))}
              onChange={(scope) => change({ scope })}
            />
            <Show when={draft().scope !== "all"}>
              <div class="grid gap-2 sm:grid-cols-2">
                <For
                  each={props.nodes}
                  fallback={<p class="text-fg-muted text-sm">{t.noDevices}</p>}
                >
                  {(node) => (
                    <Checkbox
                      checked={draft().nodes.includes(node.id)}
                      onChange={() => change({ nodes: flip(draft().nodes, node.id) })}
                      label={node.name}
                      invalid={Boolean(errors().nodes)}
                      describedby={errors().nodes ? errorIds.nodes : undefined}
                    />
                  )}
                </For>
              </div>
              <Show when={errors().nodes}>
                {(error) => (
                  <p id={errorIds.nodes} class="text-crit-text text-xs" role="alert">
                    {error()}
                  </p>
                )}
              </Show>
            </Show>
          </section>
          <section class="flex flex-col gap-3" aria-label={t.options}>
            <h3 class="font-semibold text-sm">{t.options}</h3>
            <Checkbox
              checked={draft().isolation}
              onChange={(isolation) => change({ isolation })}
              label={t.isolation}
              hint={t.isolationHint}
            />
            <Checkbox
              checked={draft().multicastToUnicast}
              onChange={(multicastToUnicast) => change({ multicastToUnicast })}
              label={t.multicastToUnicast}
              hint={t.multicastToUnicastHint}
            />
            <Checkbox
              checked={draft().hidden}
              onChange={(hidden) => change({ hidden })}
              label={t.hidden}
              hint={t.hiddenHint}
            />
            <div class="grid gap-3 sm:grid-cols-2">
              <TextField
                label={t.maxClients}
                name="wlan-max-clients"
                value={draft().maxClients}
                onInput={(maxClients) => change({ maxClients })}
                hint={t.maxClientsHint}
                error={errors().maxClients}
              />
            </div>
          </section>
          <section class="flex flex-col gap-3" aria-label={t.roaming}>
            <h3 class="font-semibold text-sm">{t.roaming}</h3>
            <div class="flex flex-wrap items-center gap-3">
              <span class="text-sm">{t.fast}</span>
              <Segmented
                label={t.fast}
                value={draft().fast}
                options={FAST.map((value) => ({ value, label: t.fastModes[value] ?? value }))}
                onChange={(fast) => change({ fast })}
              />
            </div>
            <p class={["text-xs", fastHint(draft()).warn ? "text-warn-text" : "text-fg-muted"]}>
              {fastHint(draft()).text}
            </p>
            <Checkbox
              checked={draft().hints}
              onChange={(hints) => change({ hints })}
              label={t.hints}
              hint={t.hintsHint}
            />
            <Checkbox
              checked={draft().steer}
              onChange={(steer) => change({ steer })}
              label={t.steer}
              hint={t.steerHint(props.view.config.steering.profile)}
            />
          </section>
          <ScheduleField
            title={t.schedule}
            label={t.scheduled}
            hint={t.scheduledHint(props.view.config.site.timezone)}
            scheduled={draft().scheduled}
            spans={draft().spans}
            error={errors().schedule}
            onChange={change}
          />
          <Show when={failure()}>
            <div class="flex flex-col gap-1">
              <RequestError text={failure()} />
              <For each={other()}>
                {(message) => <p class="text-crit-text text-xs">{message}</p>}
              </For>
            </div>
          </Show>
          <Show when={deleting()}>
            <div
              class="rounded-control border border-crit/40 bg-crit/10 px-3 py-2.5 text-sm"
              role="alert"
            >
              <p>{t.confirmDelete(props.wlan?.ssid ?? "")}</p>
              <div class="mt-2 flex gap-2">
                <Button
                  size="sm"
                  variant="primary"
                  ref={focusOnMount}
                  disabled={busy()}
                  onClick={() =>
                    props.wlan &&
                    void store({ remove: props.wlan.id }, t.messageDelete(props.wlan.ssid))
                  }
                >
                  {t.delete}
                </Button>
                <Button size="sm" variant="ghost" onClick={() => setDeleting(false)}>
                  {t.cancel}
                </Button>
              </div>
            </div>
          </Show>
          <DialogFooter>
            <Show when={!isNew && !deleting()}>
              <Button variant="ghost" onClick={() => setDeleting(true)} disabled={busy()}>
                {t.delete}
              </Button>
            </Show>
            <span class="flex-1" />
            <Button
              variant="ghost"
              onClick={() => {
                if (canClose()) props.onClose();
              }}
              disabled={busy()}
            >
              {t.cancel}
            </Button>
            <Button type="submit" variant="primary" disabled={busy()}>
              {t.save}
            </Button>
          </DialogFooter>
        </form>
      </Show>
    </Dialog>
  );
}
