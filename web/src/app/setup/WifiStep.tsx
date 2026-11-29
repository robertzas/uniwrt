import { Plus } from "lucide";
import { createMemo, createSignal, createUniqueId, For, Show } from "solid-js";
import type { Band } from "../../api/gen/Band";
import type { NodeSummary } from "../../api/gen/NodeSummary";
import type { SiteView } from "../../api/gen/SiteView";
import type { Wlan } from "../../api/gen/Wlan";
import { BandsCard } from "../../features/wifi/BandsCard";
import { MeshCard } from "../../features/wifi/MeshCard";
import { WlanEditor } from "../../features/wifi/WlanEditor";
import { countries } from "../../lib/countries";
import { strings } from "../../lib/strings";
import { Button } from "../../ui/Button";
import { Checkbox } from "../../ui/Checkbox";
import { FormField, SELECT } from "../../ui/FormField";
import { TextField } from "../../ui/TextField";
import { type WifiDraft, type WifiErrors, WLAN_ID } from "./plan";
import { Note } from "./RouterStep";

const t = strings.setup.wifi;

/** `2.4 GHz and 5 GHz`. */
export function bandNames(bands: readonly Band[]): string {
  return bands.map((band) => strings.device.radios.band[band]).join(" and ");
}

/** What the WLAN editor is open on (`wlan` undefined adds one), with the site as it opened. */
type Editing = { wlan: Wlan | undefined; view: SiteView };

/**
 * The wizard's Wi-Fi step (D-080, D-159): one SSID and passphrase on the router's 2.4 and 5 GHz
 * radios, in the main network, and the country the radios need (a router without radios has
 * none); then the other WLANs, added and edited with the Wi-Fi page's editor, and its mesh and
 * bands cards, each saved as the site's next revision.
 */
export function WifiStep(props: {
  draft: WifiDraft;
  errors: WifiErrors;
  /** The bands the WLAN goes on; none when the router has no such radio. */
  bands: readonly Band[];
  /** The router has a 6 GHz radio, which stays off. */
  sixGhz: boolean;
  onChange: (next: Partial<WifiDraft>) => void;
  onBack: () => void;
  onNext: () => void;
  /** The WLAN's passphrase is saved already: an empty field keeps it. */
  stored?: boolean;
  /** The latest saved site: its other WLANs, mesh and bands. */
  view: SiteView;
  nodes: readonly NodeSummary[];
  /** The editor closed, having saved or not. */
  onEdited: () => void;
}) {
  const [editing, setEditing] = createSignal<Editing>();
  // The form above holds the router's WLAN; one without radios has no form, so all are listed.
  const others = () =>
    props.view.config.wlans.filter((wlan) => props.bands.length === 0 || wlan.id !== WLAN_ID);
  const networkName = (id: string) =>
    props.view.config.networks.find((network) => network.id === id)?.name ?? id;
  const list = createMemo(countries);
  const countryId = createUniqueId();
  // What is wrong shows once Continue was tried, not on an empty form.
  const [tried, setTried] = createSignal(false);
  const errors = (): WifiErrors => (tried() ? props.errors : {});
  const next = () => {
    if (Object.keys(props.errors).length === 0) props.onNext();
    else setTried(true);
  };
  return (
    <div class="flex flex-col gap-5">
      <div>
        <h2 class="font-semibold text-lg tracking-tight">{t.heading}</h2>
        <Show when={props.bands.length > 0}>
          <p class="mt-1.5 text-fg-muted text-sm">{t.intro}</p>
        </Show>
      </div>
      <Show
        when={props.bands.length > 0}
        fallback={<Note tone="info" title={t.none} text={t.noneHint} />}
      >
        <Checkbox
          checked={props.draft.enabled}
          onChange={(enabled) => props.onChange({ enabled })}
          label={t.enable}
          hint={props.draft.enabled ? t.bands(bandNames(props.bands)) : t.off}
        />
        <Show when={props.draft.enabled}>
          <div class="grid gap-4 sm:grid-cols-2">
            <TextField
              label={t.ssid}
              name="ssid"
              autocomplete="off"
              value={props.draft.ssid}
              onInput={(ssid) => props.onChange({ ssid })}
              error={errors().ssid}
            />
            <TextField
              label={t.passphrase}
              name="wifi-passphrase"
              type="password"
              autocomplete="new-password"
              value={props.draft.passphrase}
              onInput={(passphrase) => props.onChange({ passphrase })}
              hint={props.stored ? t.passphraseKept : t.passphraseHint}
              error={errors().passphrase}
            />
            <FormField
              label={t.country}
              for={countryId}
              hint={t.countryHint}
              error={errors().country}
              class="sm:col-span-2"
            >
              <select
                id={countryId}
                value={props.draft.country}
                onChange={(event) => props.onChange({ country: event.currentTarget.value })}
                class={[SELECT, { "border-crit": errors().country !== undefined }]}
              >
                <option value="">{t.pickCountry}</option>
                <For each={list()}>{(c) => <option value={c.code}>{c.name}</option>}</For>
              </select>
            </FormField>
          </div>
          <Show when={props.sixGhz}>
            <p class="text-fg-muted text-sm">{t.sixGhz}</p>
          </Show>
        </Show>
      </Show>
      <section
        class="flex flex-col gap-3"
        aria-label={props.bands.length > 0 ? t.others : t.othersAll}
      >
        <div class="flex flex-wrap items-start justify-between gap-3">
          <div class="min-w-0 flex-1">
            <h3 class="font-semibold">{props.bands.length > 0 ? t.others : t.othersAll}</h3>
            <p class="mt-1 text-fg-muted text-sm">
              {props.bands.length > 0 ? t.othersHint : t.othersAllHint}
            </p>
          </div>
          <Button
            size="sm"
            icon={Plus}
            onClick={() => setEditing({ wlan: undefined, view: props.view })}
          >
            {t.add}
          </Button>
        </div>
        <Show
          when={others().length > 0}
          fallback={<p class="text-fg-subtle text-sm">{t.noOthers}</p>}
        >
          <ul class="divide-y divide-edge rounded-control border border-edge">
            <For each={others()}>
              {(wlan) => (
                <li class="flex items-center gap-3 px-3.5 py-2.5" aria-label={wlan.ssid}>
                  <div class="min-w-0 flex-1">
                    <span class="font-medium text-sm">{wlan.ssid}</span>
                    <p class="mt-0.5 text-fg-muted text-xs">
                      {[networkName(wlan.network), bandNames(wlan.bands)].join(" · ")}
                    </p>
                  </div>
                  <Button
                    size="sm"
                    variant="ghost"
                    onClick={() => setEditing({ wlan, view: props.view })}
                    aria-label={`${t.edit} ${wlan.ssid}`}
                  >
                    {t.edit}
                  </Button>
                </li>
              )}
            </For>
          </ul>
        </Show>
      </section>
      <MeshCard view={props.view} admin />
      <BandsCard view={props.view} admin />
      <div class="flex flex-wrap justify-end gap-2">
        <Button variant="ghost" onClick={props.onBack}>
          {strings.setup.back}
        </Button>
        <Button variant="primary" onClick={next}>
          {strings.setup.next}
        </Button>
      </div>
      <Show when={editing()}>
        {(open) => (
          <WlanEditor
            view={open().view}
            wlan={open().wlan}
            nodes={props.nodes}
            onClose={() => {
              setEditing(undefined);
              props.onEdited();
            }}
          />
        )}
      </Show>
    </div>
  );
}
