import { useNavigate, useSearchParams } from "@solidjs/router";
import { Download, Plus, RadioTower, RotateCw, Router } from "lucide";
import { createEffect, createSignal, Show, useContext } from "solid-js";
import type { Discovered } from "../../api/gen/Discovered";
import type { NodeSummary } from "../../api/gen/NodeSummary";
import { formatDuration, formatPercent, NONE } from "../../lib/format";
import { createJobsView } from "../../lib/jobs";
import { LiveContext } from "../../lib/live";
import { SessionContext } from "../../lib/session";
import { Button } from "../../ui/Button";
import { Card, CardHeader } from "../../ui/Card";
import { EmptyState } from "../../ui/EmptyState";
import { Icon } from "../../ui/Icon";
import { type Column, Table } from "../../ui/Table";
import { AdoptDialog } from "./adopt/AdoptDialog";
import { BatchDialog } from "./adopt/BatchDialog";
import { DiscoveredCard } from "./adopt/DiscoveredCard";
import { LocalCard } from "./adopt/LocalCard";
import { RebootDialog } from "./reboot/RebootDialog";
import { canReboot } from "./reboot/reboot";
import { ModeBadge, StatusBadge } from "./status";
import * as strings from "./strings";
import { ZtpCard } from "./ztp/ZtpCard";

const c = strings.devices.columns;

const columns: Column<NodeSummary>[] = [
  {
    id: "name",
    header: c.name,
    cell: (node) => (
      <span class="flex min-w-0 items-center gap-2.5" title={strings.devices.role[node.role]}>
        <Icon
          icon={node.role === "gateway" ? Router : RadioTower}
          class="size-4 shrink-0 text-fg-subtle"
        />
        <span class="truncate font-medium">{node.name}</span>
        <span class="sr-only">{strings.devices.role[node.role]}</span>
      </span>
    ),
    class: "min-w-40",
  },
  {
    id: "status",
    card: "aside",
    header: c.status,
    cell: (node) => (
      <span class="flex items-center gap-1.5">
        <StatusBadge status={node.status} />
        <ModeBadge mode={node.mode} />
      </span>
    ),
  },
  { id: "model", header: c.model, cell: (node) => node.model ?? NONE, class: "whitespace-nowrap" },
  {
    id: "address",
    header: c.address,
    cell: (node) => <span class="font-mono text-xs">{node.host}</span>,
  },
  { id: "firmware", header: c.firmware, cell: (node) => node.version ?? NONE },
  { id: "clients", header: c.clients, cell: (node) => node.clients ?? NONE, align: "end" },
  {
    id: "cpu",
    card: "hide",
    header: c.cpu,
    cell: (node) => formatPercent(node.cpu_percent),
    align: "end",
  },
  {
    id: "memory",
    card: "hide",
    header: c.memory,
    cell: (node) => formatPercent(node.memory_percent),
    align: "end",
  },
  {
    id: "uptime",
    header: c.uptime,
    cell: (node) => formatDuration(node.uptime_s),
    align: "end",
    class: "whitespace-nowrap",
  },
];

/** The wizard's place in the URL (`?adopt=1&host=…`), so ⌘K and links can open it. */
type AdoptParams = { adopt?: string; host?: string; reboot?: string };

/**
 * Every adopted node with its live status and headline numbers; a row opens the node. Below them,
 * the discovered devices, the adoption wizard for one device or several, and for admins the
 * devices that called home (ZTP) with the ways to set up new ones.
 */
export function DevicesPage() {
  const live = useContext(LiveContext);
  const navigate = useNavigate();
  const [params, setParams] = useSearchParams<AdoptParams>();
  const [jobs, addJobs] = createJobsView(live);
  const [batch, setBatch] = createSignal<Discovered[]>();
  const session = useContext(SessionContext);
  /** Only admins adopt (D-146). */
  const admin = () => session.user.role === "admin";
  /** Admins see the import banner while the site is still the defaults (D-073). */
  const stillDefaults = () =>
    session.user.role === "admin" &&
    live.config.ready &&
    live.config.head?.kind === "defaults" &&
    live.fleet.nodes.length > 0;
  const openAdopt = (host?: string) => setParams({ adopt: "1", host }, { replace: true });
  // Only while open: Kobalte also reports a close as the page unmounts, when navigating away.
  const closeAdopt = () => {
    if (params.adopt) setParams({ adopt: undefined, host: undefined }, { replace: true });
  };
  const adoptButton = () => (
    <Show when={admin()}>
      <Button size="sm" variant="primary" icon={Plus} onClick={() => openAdopt()}>
        {strings.adopt.open}
      </Button>
    </Show>
  );
  const [rebooting, setRebooting] = createSignal(false);
  createEffect(
    () => params.reboot === "1" && admin(),
    (wanted) => {
      if (!wanted) return;
      setParams({ reboot: undefined }, { replace: true });
      setRebooting(true);
    },
  );
  createEffect(
    () => strings.devices.title,
    (title) => {
      document.title = `${title} · ${strings.appName}`;
    },
  );

  return (
    <>
      <h1 class="sr-only">{strings.devices.title}</h1>
      <Show
        when={live.fleet.ready}
        fallback={
          <p role="status" class="py-20 text-center text-fg-subtle text-sm">
            {strings.devices.loading}…
          </p>
        }
      >
        <Show
          when={live.fleet.nodes.length > 0}
          fallback={
            <EmptyState
              icon={Router}
              title={strings.devices.empty.title}
              description={strings.devices.empty.description}
              actions={admin() ? [{ label: strings.adopt.open, onClick: () => openAdopt() }] : []}
            />
          }
        >
          <Show when={stillDefaults()}>
            <ImportBanner onImport={() => navigate("/settings/import")} />
          </Show>
          <Card class="mx-auto max-w-7xl overflow-hidden">
            <CardHeader
              title={strings.devices.title}
              description={strings.devices.count(live.fleet.nodes.length)}
              actions={
                <div class="flex flex-wrap gap-2">
                  <Show when={session.user.role === "admin"}>
                    <Button
                      size="sm"
                      icon={RotateCw}
                      disabled={!live.fleet.nodes.some(canReboot)}
                      title={
                        live.fleet.nodes.some(canReboot)
                          ? undefined
                          : strings.devices.reboot.noneManaged
                      }
                      onClick={() => setRebooting(true)}
                    >
                      {strings.devices.reboot.open}
                    </Button>
                  </Show>
                  {adoptButton()}
                </div>
              }
            />
            <Table
              label={strings.devices.title}
              columns={columns}
              rows={live.fleet.nodes}
              rowKey={(node) => String(node.id)}
              rowHref={(node) => `/devices/${node.id}`}
            />
          </Card>
          {/* Below the list, so that it appearing never moves the rows. */}
          <DiscoveredCard jobs={jobs} onAdopt={openAdopt} onAdoptMany={setBatch} admin={admin()} />
          <Show when={admin()}>
            <LocalCard jobs={jobs} addJobs={addJobs} />
          </Show>
          <Show when={session.user.role === "admin"}>
            <ZtpCard jobs={jobs} addJob={(job) => addJobs([job])} />
          </Show>
        </Show>
      </Show>
      <AdoptDialog
        open={params.adopt === "1" && admin()}
        onOpenChange={(open) => {
          if (!open) closeAdopt();
        }}
        host={params.host}
        jobs={jobs}
        addJobs={addJobs}
        onOpenDevice={(id) => navigate(`/devices/${id}`)}
        newGateway={(id) =>
          live.fleet.nodes.some((node) => node.id === id && node.role === "gateway") &&
          live.config.ready &&
          live.config.applied[id] === undefined
        }
      />
      <RebootDialog
        open={rebooting()}
        onOpenChange={setRebooting}
        nodes={live.fleet.nodes}
        jobs={jobs}
        addJobs={addJobs}
      />
      <BatchDialog
        open={batch() !== undefined}
        onOpenChange={(open) => {
          if (!open) setBatch(undefined);
        }}
        nodes={batch() ?? []}
        jobs={jobs}
        addJobs={addJobs}
      />
    </>
  );
}

/** The site is still the defaults, and nodes are adopted: import before managing them. */
function ImportBanner(props: { onImport: () => void }) {
  const t = strings.settings.import.banner;
  return (
    <div
      role="note"
      aria-label={t.title}
      class="mx-auto mb-4 flex w-full max-w-7xl flex-col gap-3 rounded-card border border-info/40 bg-info/10 px-4 py-3 sm:flex-row sm:items-center"
    >
      <Icon icon={Download} class="hidden size-5 shrink-0 text-info-text sm:block" />
      <div class="min-w-0 flex-1 text-sm">
        <p class="font-medium text-fg">{t.title}</p>
        <p class="mt-0.5 text-fg-muted">{t.body}</p>
      </div>
      <Button size="sm" variant="primary" icon={Download} onClick={props.onImport}>
        {t.action}
      </Button>
    </div>
  );
}
