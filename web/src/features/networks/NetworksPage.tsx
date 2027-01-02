import { useNavigate, useSearchParams } from "@solidjs/router";
import { useQuery } from "@tanstack/solid-query";
import { Layers, Plus, TriangleAlert } from "lucide";
import { createEffect, createMemo, createSignal, For, Show, useContext } from "solid-js";
import type { Network } from "../../api/gen/Network";
import type { SiteView } from "../../api/gen/SiteView";
import { api } from "../../lib/api";
import { createClientSummariesView } from "../../lib/clientSummaries";
import { LiveContext } from "../../lib/live";
import { useNextSteps } from "../../lib/nextStep";
import { safeData } from "../../lib/query";
import { SessionContext } from "../../lib/session";
import { sortNetworks, useSite } from "../../lib/site";
import * as strings from "../../lib/strings";
import { Button } from "../../ui/Button";
import { Card, CardHeader } from "../../ui/Card";
import { EmptyState } from "../../ui/EmptyState";
import { Icon } from "../../ui/Icon";
import { QueryError } from "../../ui/QueryError";
import { DnsCard } from "./DnsCard";
import { NetworkEditor } from "./NetworkEditor";
import { NetworkRow } from "./NetworkRow";
import { NewNetworkDialog } from "./NewNetworkDialog";
import { BlockingCard } from "./services/BlockingCard";
import { DdnsCard } from "./services/DdnsCard";
import { DnsQueriesCard } from "./services/DnsQueriesCard";
import { NtpCard } from "./services/NtpCard";
import { UpstreamCard } from "./services/upstream/UpstreamCard";
import { useOf, warningsOf } from "./summary";

const t = strings.networks;

/**
 * What the editor is open on: a saved network, or a new one from the address plan, with the
 * document as it opened (a save moves the latest revision on while the editor shows its outcome).
 */
type Editing = { network: Network; isNew: boolean; view: SiteView };

/**
 * `/networks` (network.md, Networks; D-077): the site's networks with their subnet, VLAN,
 * purpose, pool use and clients, its local DNS records, upstream DNS, DNS filtering (D-133), DDNS
 * names and NTP server (D-132). Admins edit each in a dialog and
 * save it as the next revision, then review and apply.
 */
export function NetworksPage() {
  const live = useContext(LiveContext);
  const session = useContext(SessionContext);
  const next = useNextSteps();
  const navigate = useNavigate();
  const admin = () => session.user.role === "admin";
  const clients = createClientSummariesView(live);
  const site = useSite();
  /** The site document once it has loaded; reading `site.data` before a failure would throw. */
  const view = () => (site.isSuccess ? site.data : undefined);
  const gateway = () => live.fleet.nodes.find((node) => node.role === "gateway");
  // The gateway's leases and services, in one light slice (the full node detail is not polled).
  const gatewayFacts = useQuery(() => {
    const id = gateway()?.id;
    return {
      queryKey: ["node-facts", id, "leases", "services"] as const,
      queryFn: ({ queryKey, signal }) =>
        api.nodes.facts(queryKey[1] ?? 0, ["leases", "services"], signal),
      enabled: id !== undefined,
      refetchInterval: 60_000,
    };
  });
  const leases = () => safeData(gatewayFacts)?.leases ?? [];
  /** What the gateway's DDNS updaters and DoH proxies report. */
  const services = () => safeData(gatewayFacts)?.services;
  const networks = createMemo(() => sortNetworks(view()?.config.networks ?? []));
  const [choosing, setChoosing] = createSignal(false);
  const [editing, setEditing] = createSignal<Editing>();
  const [params, setParams] = useSearchParams<{ new?: string }>();
  // The palette's "Add a network" opens the purpose picker, then the editor.
  createEffect(
    () => (params.new === "1" && admin() ? view() : undefined),
    (data) => {
      if (!data) return;
      setParams({ new: undefined }, { replace: true });
      setChoosing(true);
    },
  );
  /** The gateway, when it doesn't manage `network` and `dhcp`: applies leave its LAN alone. */
  const unmanaged = () => {
    const node = gateway();
    const nodes = view()?.config.nodes;
    if (!node || !nodes) return undefined;
    const managed = nodes.find((config) => config.node === node.id)?.managed ?? [];
    return managed.includes("network") && managed.includes("dhcp") ? undefined : node;
  };

  createEffect(
    () => t.title,
    (title) => {
      document.title = `${title} · ${strings.appName}`;
    },
  );

  return (
    <div class="mx-auto flex max-w-4xl flex-col gap-4">
      <header>
        <h1 class="font-semibold text-2xl tracking-tight">{t.title}</h1>
        <p class="mt-1 text-fg-muted text-sm">{t.description}</p>
      </header>
      <Show when={live.fleet.ready && !gateway()}>
        <EmptyState
          icon={Layers}
          title={t.noGateway.title}
          description={t.noGateway.description}
          actions={next.gateway()}
        />
      </Show>
      <Show when={unmanaged()}>
        {(node) => (
          <div class="flex flex-wrap items-center gap-3 rounded-control border border-warn/40 bg-warn/10 px-3 py-2.5 text-sm">
            <Icon icon={TriangleAlert} class="size-4 shrink-0 text-warn-text" />
            <p class="min-w-0 flex-1">{t.unmanaged(node().name)}</p>
            <Button
              size="sm"
              variant="secondary"
              onClick={() => navigate(`/devices/${node().id}?tab=config`)}
            >
              {t.manage}
            </Button>
          </div>
        )}
      </Show>
      <Card aria-label={t.title}>
        <CardHeader
          title={t.title}
          actions={
            <Show when={admin() && site.isSuccess}>
              <Button size="sm" icon={Plus} onClick={() => setChoosing(true)}>
                {t.add}
              </Button>
            </Show>
          }
        />
        <Show
          when={site.isSuccess}
          fallback={
            <Show
              when={!site.isError}
              fallback={
                <QueryError
                  compact
                  description={site.error?.message}
                  onRetry={() => void site.refetch()}
                />
              }
            >
              <p role="status" class="px-4 pb-4 text-fg-muted text-sm">
                {t.loading}…
              </p>
            </Show>
          }
        >
          <ul class="divide-y divide-edge border-edge border-t">
            <For each={networks()}>
              {(network) => (
                <NetworkRow
                  network={network}
                  use={useOf(network, leases(), clients.clients)}
                  warnings={warningsOf(view()?.issues ?? [], network.id)}
                  admin={admin()}
                  onEdit={() =>
                    view() && setEditing({ network, isNew: false, view: view() as SiteView })
                  }
                />
              )}
            </For>
          </ul>
        </Show>
        <div class="px-4 pt-3 pb-4">
          <p class="text-fg-subtle text-xs">{admin() ? t.ports : t.adminOnly}</p>
        </div>
      </Card>
      <Show when={view()}>
        {(v) => (
          <>
            <DnsCard view={v()} admin={admin()} />
            <UpstreamCard view={v()} admin={admin()} services={services()} />
            <BlockingCard view={v()} admin={admin()} clients={clients.clients} />
            <Show when={v().config.services.blocking.enabled && v().config.services.blocking.stats}>
              <DnsQueriesCard view={v()} admin={admin()} clients={clients.clients} />
            </Show>
            <DdnsCard view={v()} admin={admin()} services={services()} />
            <NtpCard view={v()} admin={admin()} />
          </>
        )}
      </Show>
      <NewNetworkDialog
        open={choosing()}
        onOpenChange={setChoosing}
        onChosen={(network) => {
          setChoosing(false);
          const current = view();
          if (current) setEditing({ network, isNew: true, view: current });
        }}
      />
      <Show when={editing()}>
        {(open) => (
          <NetworkEditor
            view={open().view}
            network={open().network}
            isNew={open().isNew}
            nodeName={(id) => live.fleet.nodes.find((node) => node.id === id)?.name ?? `#${id}`}
            onClose={() => setEditing(undefined)}
          />
        )}
      </Show>
    </div>
  );
}
