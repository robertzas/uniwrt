import type { JSX } from "@solidjs/web";
import { createMemo, Show, useContext } from "solid-js";
import type { NodeDetail } from "../../api/gen/NodeDetail";
import type { SiteView } from "../../api/gen/SiteView";
import { SshCard } from "../../features/devices/config/SshCard";
import { DnsCard } from "../../features/networks/DnsCard";
import { BlockingCard } from "../../features/networks/services/BlockingCard";
import { DdnsCard } from "../../features/networks/services/DdnsCard";
import { NtpCard } from "../../features/networks/services/NtpCard";
import { UpstreamCard } from "../../features/networks/services/upstream/UpstreamCard";
import { ForwardsCard } from "../../features/security/ForwardsCard";
import { hostChoices } from "../../features/security/forwards";
import { MatrixCard } from "../../features/security/MatrixCard";
import { UpnpCard } from "../../features/security/UpnpCard";
import { SchedulesCard } from "../../features/settings/site/SchedulesCard";
import { SiteForm } from "../../features/settings/site/SiteTab";
import { createClientSummariesView } from "../../lib/clientSummaries";
import { LiveContext } from "../../lib/live";
import * as strings from "../../lib/strings";
import { Button } from "../../ui/Button";
import { Card, CardHeader } from "../../ui/Card";

const t = strings.setup;

/** What the card steps share: the latest saved site, the gateway as read, and the way on. */
interface StepProps {
  view: SiteView;
  /** The gateway with its facts, once read. */
  gateway: NodeDetail | undefined;
  onBack: () => void;
  onNext: () => void;
}

/**
 * A step made of the pages' own cards (D-159): each saves the site's next revision, which the
 * review applies with the rest; Continue saves what a card still holds.
 */
function CardStep(props: { heading: string; intro: string; children: JSX.Element } & StepProps) {
  return (
    <div class="flex flex-col gap-5">
      <div>
        <h2 class="font-semibold text-lg tracking-tight">{props.heading}</h2>
        <p class="mt-1.5 text-fg-muted text-sm">{props.intro}</p>
      </div>
      <div class="flex flex-col gap-4">{props.children}</div>
      <div class="flex flex-wrap justify-end gap-2">
        <Button variant="ghost" onClick={props.onBack}>
          {t.back}
        </Button>
        <Button variant="primary" onClick={props.onNext}>
          {t.next}
        </Button>
      </div>
    </div>
  );
}

/** Security (network.md, Firewall policy): the matrix, port forwards with the DMZ host, UPnP. */
export function SecurityStep(props: StepProps) {
  const live = useContext(LiveContext);
  const clients = createClientSummariesView(live);
  const hosts = createMemo(() => hostChoices(clients.clients));
  /** The gateway's name while it doesn't manage UPnP's package (the device page installs it). */
  const upnpUnmanaged = () => {
    const node = props.gateway?.node;
    const managed = props.view.config.nodes.find((entry) => entry.node === node?.id)?.managed;
    return node && !managed?.includes("upnpd") ? node.name : undefined;
  };
  return (
    <CardStep heading={t.security.heading} intro={t.security.intro} {...props}>
      <MatrixCard view={props.view} admin />
      <ForwardsCard view={props.view} admin hosts={hosts()} />
      <UpnpCard
        view={props.view}
        admin
        mappings={props.gateway?.facts?.port_mappings ?? []}
        unmanaged={upnpUnmanaged()}
        hostName={(ip) => hosts().find((host) => host.ip === ip)?.name}
      />
    </CardStep>
  );
}

/** Services (network.md, Services): local DNS, upstream DNS, filtering, DDNS and NTP. */
export function ServicesStep(props: StepProps) {
  const live = useContext(LiveContext);
  const clients = createClientSummariesView(live);
  const services = () => props.gateway?.facts?.services;
  return (
    <CardStep heading={t.services.heading} intro={t.services.intro} {...props}>
      <DnsCard view={props.view} admin />
      <UpstreamCard view={props.view} admin services={services()} />
      <BlockingCard view={props.view} admin clients={clients.clients} />
      <DdnsCard view={props.view} admin services={services()} />
      <NtpCard view={props.view} admin />
    </CardStep>
  );
}

/** System: the site's name, country and time zone, its schedules, and the gateway's SSH. */
export function SystemStep(props: StepProps) {
  const site = strings.settings.site;
  return (
    <CardStep heading={t.system.heading} intro={t.system.intro} {...props}>
      <Card aria-label={site.title}>
        <CardHeader title={site.title} description={site.description} />
        <SiteForm view={props.view} admin />
      </Card>
      <SchedulesCard view={props.view} admin />
      <Show when={props.gateway}>
        {(gateway) => <SshCard node={gateway().node} facts={gateway().facts} admin />}
      </Show>
    </CardStep>
  );
}
