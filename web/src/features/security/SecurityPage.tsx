import { useNavigate } from "@solidjs/router";
import { useQuery } from "@tanstack/solid-query";
import { ShieldCheck, TriangleAlert } from "lucide";
import { createEffect, createMemo, Show, useContext } from "solid-js";
import { api } from "../../lib/api";
import { createClientSummariesView } from "../../lib/clientSummaries";
import { LiveContext } from "../../lib/live";
import { useNextSteps } from "../../lib/nextStep";
import { safeData } from "../../lib/query";
import { SessionContext } from "../../lib/session";
import { useSite } from "../../lib/site";
import { Button } from "../../ui/Button";
import { EmptyState } from "../../ui/EmptyState";
import { Icon } from "../../ui/Icon";
import { QueryError } from "../../ui/QueryError";
import type { HostChoice } from "./ForwardDialog";
import { ForwardsCard } from "./ForwardsCard";
import { hostChoices } from "./forwards";
import { MatrixCard } from "./MatrixCard";
import * as strings from "./strings";
import { UpnpCard } from "./UpnpCard";

const t = strings.security;

/**
 * `/security` (network.md, Firewall policy; D-079): the matrix of which networks reach which,
 * port forwards with the DMZ host, and UPnP with the ports clients opened. Admins save each
 * change as the next revision, then review and apply.
 */
export function SecurityPage() {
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
  // The gateway's UPnP mappings, in a light slice (the full node detail is not polled).
  const gatewayFacts = useQuery(() => {
    const id = gateway()?.id;
    return {
      queryKey: ["node-facts", id, "port_mappings"] as const,
      queryFn: ({ queryKey, signal }) =>
        api.nodes.facts(queryKey[1] ?? 0, ["port_mappings"], signal),
      enabled: id !== undefined,
      refetchInterval: 60_000,
    };
  });
  const managed = () => {
    const node = gateway();
    return view()?.config.nodes.find((config) => config.node === node?.id)?.managed;
  };
  /** The gateway, when applies leave its firewall alone. */
  const unmanaged = () => {
    const node = gateway();
    const packages = managed();
    return node && packages && !packages.includes("firewall") ? node : undefined;
  };
  /** The clients' IPv4 addresses with their names, for the forms and the lists. */
  const hosts = createMemo<HostChoice[]>(() => hostChoices(clients.clients));
  const hostName = (ip: string) => hosts().find((h) => h.ip === ip)?.name;

  createEffect(
    () => t.title,
    (title) => {
      document.title = `${title} · ${strings.appName}`;
    },
  );

  return (
    <div class="mx-auto flex max-w-5xl flex-col gap-4">
      <header>
        <h1 class="font-semibold text-2xl tracking-tight">{t.title}</h1>
        <p class="mt-1 text-fg-muted text-sm">{t.description}</p>
      </header>
      <Show when={live.fleet.ready && !gateway()}>
        <EmptyState
          icon={ShieldCheck}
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
      <Show
        when={view()}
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
            <p role="status" class="text-fg-muted text-sm">
              {t.loading}…
            </p>
          </Show>
        }
      >
        {(v) => (
          <>
            <MatrixCard view={v()} admin={admin()} />
            <ForwardsCard view={v()} admin={admin()} hosts={hosts()} />
            <UpnpCard
              view={v()}
              admin={admin()}
              mappings={safeData(gatewayFacts)?.port_mappings ?? []}
              unmanaged={
                gateway() && managed() && !managed()?.includes("upnpd")
                  ? gateway()?.name
                  : undefined
              }
              hostName={hostName}
            />
            <Show when={!admin()}>
              <p class="text-fg-subtle text-xs">{t.adminOnly}</p>
            </Show>
          </>
        )}
      </Show>
    </div>
  );
}
