import { LayoutDashboard } from "lucide";
import { createEffect, createMemo, Show, useContext } from "solid-js";
import { gatewaySetupPending } from "../../lib/gatewaySetup";
import { LiveContext } from "../../lib/live";
import { SessionContext } from "../../lib/session";
import * as strings from "../../lib/strings";
import { ActionNote } from "../../ui/ActionNote";
import { EmptyState } from "../../ui/EmptyState";
import { createLiveGraph } from "../../viz/topology/graph";
import { ExperienceCard } from "./ExperienceCard";
import { GetStarted } from "./GetStarted";
import { HealthHeader } from "./HealthHeader";
import { gatewayOf, internetHealth } from "./health";
import { createDashboardView } from "./live";
import { MiniMap } from "./MiniMap";
import { RecentEvents } from "./RecentEvents";
import { RfCard } from "./RfCard";
import { TopClients } from "./TopClients";
import { WanCard } from "./WanCard";

const t = strings.dashboard;

/**
 * `/`: the network at a glance (features/observability.md, Dashboard): the health header, the
 * internet connection, the topology mini-map, the busiest clients, the Wi-Fi experience, the
 * recent events and the RF summary. The client cards read the server-computed `dashboard` topic
 * rather than the full `clients` list; the WAN's addresses are read as a light facts slice.
 */
export function DashboardPage() {
  const live = useContext(LiveContext);
  const session = useContext(SessionContext);
  const graph = createLiveGraph(live);
  const dashboard = createDashboardView(live);
  const names = createMemo(() => new Map(live.fleet.nodes.map((node) => [node.id, node.name])));
  const nodeName = (id: number) => names().get(id) ?? `#${id}`;
  const clientNames = createMemo(
    () => new Map(dashboard.names.map((client) => [client.mac, client.name])),
  );
  const clientLabel = (mac: string) => clientNames().get(mac) ?? mac;
  const internet = createMemo(() => internetHealth(live.fleet.nodes, graph()));

  createEffect(
    () => t.title,
    (title) => {
      document.title = `${title} · ${strings.appName}`;
    },
  );

  return (
    <Show
      when={!live.fleet.ready || live.fleet.nodes.length > 0}
      fallback={
        <EmptyState
          icon={LayoutDashboard}
          headingLevel={1}
          title={t.welcome.title}
          description={t.welcome.description}
          actions={
            session.user.role === "admin"
              ? [
                  { label: t.welcome.setup, href: "/setup" },
                  { label: t.welcome.adoptExisting, href: "/devices?adopt=1" },
                ]
              : []
          }
        />
      }
    >
      <div class="mx-auto flex max-w-7xl flex-col gap-4">
        <h1 class="sr-only">{strings.dashboard.title}</h1>
        <Show
          when={
            session.user.role === "admin" &&
            live.fleet.ready &&
            gatewaySetupPending(live.fleet.nodes, live.config)
          }
        >
          <ActionNote
            title={strings.setup.pending}
            text={strings.setup.pendingHint}
            label={strings.setup.open}
            href="/setup"
          />
        </Show>
        <Show when={session.user.role === "admin"}>
          <GetStarted nodes={live.fleet.nodes} graph={graph()} />
        </Show>
        <HealthHeader
          nodes={live.fleet.nodes}
          graph={graph()}
          summary={dashboard.summary ?? undefined}
          loading={!dashboard.ready}
        />
        <div class="grid gap-4 lg:grid-cols-5">
          <div class="grid min-w-0 lg:col-span-2">
            <WanCard
              gateway={gatewayOf(live.fleet.nodes)?.id}
              internet={internet()}
              admin={session.user.role === "admin"}
            />
          </div>
          <div class="grid min-w-0 lg:col-span-3">
            <MiniMap graph={graph()} nodes={live.fleet.nodes} />
          </div>
        </div>
        <div class="grid gap-4 lg:grid-cols-3">
          <TopClients
            clients={dashboard.summary?.top_clients ?? []}
            nodeName={nodeName}
            loading={!dashboard.ready}
          />
          <ExperienceCard
            experience={dashboard.summary?.experience}
            nodeName={nodeName}
            loading={!dashboard.ready}
          />
          <RecentEvents live={live} nodeName={nodeName} clientName={clientLabel} />
        </div>
        <RfCard live={live} nodeName={nodeName} />
      </div>
    </Show>
  );
}
