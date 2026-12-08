import { Plus } from "lucide";
import { createSignal, For, Show } from "solid-js";
import type { Network } from "../../api/gen/Network";
import type { SiteView } from "../../api/gen/SiteView";
import type { DraftErrors, NetworkDraft } from "../../features/networks/draft";
import { NetworkEditor } from "../../features/networks/NetworkEditor";
import { NetworkForm } from "../../features/networks/NetworkForm";
import { NewNetworkDialog } from "../../features/networks/NewNetworkDialog";
import { cidr, subnetText } from "../../lib/ipv4";
import { sortNetworks } from "../../lib/site";
import * as strings from "../../lib/strings";
import { Badge } from "../../ui/Badge";
import { Button } from "../../ui/Button";
import { TextField } from "../../ui/TextField";
import { mainOf, moves, type NetworksDraft, routerOf } from "./plan";

const t = strings.setup.networks;
const n = strings.networks;

/** What the editor is open on, with the site it was saved into before opening. */
type Editing = { network: Network; isNew: boolean; view: SiteView };

/**
 * The wizard's networks (network.md, Address plan and Networks; D-077, D-159): the site's
 * space and the main network in the network editor's form, at any prefix from /16 to /30;
 * then the other networks, added and edited with the network editor. Opening the editor saves
 * the step first, so the address plan's suggestions and the editor's checks see it.
 */
export function NetworksStep(props: {
  draft: NetworksDraft;
  errors: DraftErrors;
  /** The latest saved site: its other networks. */
  view: SiteView;
  /** Where the router is now. */
  host: string;
  nodeName: (id: number) => string;
  onSpace: (space: string) => void;
  onMain: (next: Partial<NetworkDraft>) => void;
  /** Saves the step; the saved site, or `undefined` when the step can't be saved. */
  save: () => Promise<SiteView | undefined>;
  /** The editor saved the site. */
  onSaved: (view: SiteView) => void;
  onBack: () => void;
  onNext: () => void;
}) {
  const [choosing, setChoosing] = createSignal(false);
  const [base, setBase] = createSignal<SiteView>();
  const [editing, setEditing] = createSignal<Editing>();
  const others = () =>
    sortNetworks(props.view.config.networks.filter((network) => network.purpose !== "default"));
  const lan = () => routerOf(props.draft.main.address);

  const add = async () => {
    const view = await props.save();
    if (!view) return;
    setBase(view);
    setChoosing(true);
  };
  const open = async (network: Network) => {
    const view = await props.save();
    if (!view) return;
    const saved = view.config.networks.find((known) => known.id === network.id) ?? network;
    setEditing({ network: saved, isNew: false, view });
  };

  return (
    <div class="flex flex-col gap-6">
      <div>
        <h2 class="font-semibold text-lg tracking-tight">{t.heading}</h2>
        <p class="mt-1.5 text-fg-muted text-sm">{t.intro}</p>
      </div>
      <div class="grid gap-4 sm:grid-cols-2">
        <TextField
          label={t.space}
          name="address-space"
          value={props.draft.space}
          onInput={props.onSpace}
          hint={t.spaceHint}
          error={props.errors.space}
        />
      </div>
      <section class="flex flex-col gap-4" aria-label={t.main}>
        <div>
          <h3 class="font-semibold">{t.main}</h3>
          <p class="mt-1 text-fg-muted text-sm">{t.mainHint}</p>
        </div>
        <Show when={lan()}>
          {(at) => (
            <p
              class="rounded-control border border-accent/30 bg-accent/10 px-3.5 py-2.5 text-sm"
              role="status"
            >
              {moves(props.host, props.draft.main.address)
                ? t.moves(props.host, at().router)
                : t.stays}
            </p>
          )}
        </Show>
        <div class="flex flex-col gap-6 rounded-control border border-edge p-4 sm:p-5">
          <NetworkForm
            draft={props.draft.main}
            errors={props.errors}
            network={mainOf(props.view.config)}
            isNew={false}
            config={props.view.config}
            ipv4Required
            change={props.onMain}
          />
        </div>
      </section>
      <section class="flex flex-col gap-3" aria-label={t.others}>
        <div class="flex flex-wrap items-start justify-between gap-3">
          <div class="min-w-0 flex-1">
            <h3 class="font-semibold">{t.others}</h3>
            <p class="mt-1 text-fg-muted text-sm">{t.othersHint}</p>
          </div>
          <Button size="sm" icon={Plus} onClick={() => void add()}>
            {t.add}
          </Button>
        </div>
        <Show when={others().length > 0} fallback={<p class="text-fg-subtle text-sm">{t.none}</p>}>
          <ul class="divide-y divide-edge rounded-control border border-edge">
            <For each={others()}>
              {(network) => (
                <li class="flex items-center gap-3 px-3.5 py-2.5" aria-label={network.name}>
                  <div class="min-w-0 flex-1">
                    <div class="flex flex-wrap items-center gap-2">
                      <span class="font-medium text-sm">{network.name}</span>
                      <Badge tone="neutral">{n.purpose[network.purpose]}</Badge>
                    </div>
                    <p class="mt-0.5 flex flex-wrap gap-x-3 font-mono text-fg-muted text-xs">
                      <span>{network.vlan === null ? n.untagged : n.vlan(network.vlan)}</span>
                      <span>{subnetOf(network) ?? n.noIpv4}</span>
                    </p>
                  </div>
                  <Button
                    size="sm"
                    variant="ghost"
                    onClick={() => void open(network)}
                    aria-label={`${t.edit} ${network.name}`}
                  >
                    {t.edit}
                  </Button>
                </li>
              )}
            </For>
          </ul>
        </Show>
      </section>
      <div class="flex flex-wrap justify-end gap-2">
        <Button variant="ghost" onClick={props.onBack}>
          {strings.setup.back}
        </Button>
        <Button variant="primary" onClick={props.onNext}>
          {strings.setup.next}
        </Button>
      </div>
      <NewNetworkDialog
        open={choosing()}
        onOpenChange={setChoosing}
        onChosen={(network) => {
          setChoosing(false);
          const view = base();
          if (view) setEditing({ network, isNew: true, view });
        }}
      />
      <Show when={editing()}>
        {(opened) => (
          <NetworkEditor
            view={opened().view}
            network={opened().network}
            isNew={opened().isNew}
            nodeName={props.nodeName}
            onClose={() => setEditing(undefined)}
            onSaved={(view) => {
              setEditing(undefined);
              props.onSaved(view);
            }}
          />
        )}
      </Show>
    </div>
  );
}

/** A network's subnet, such as `10.0.40.0/24`. */
function subnetOf(network: Network): string | undefined {
  const at = network.ipv4 ? cidr(network.ipv4.address) : undefined;
  return at ? subnetText(at) : undefined;
}
