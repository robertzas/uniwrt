import type { JSX } from "@solidjs/web";
import { ExternalLink, PinOff, ShieldAlert, Undo2, Unplug, Users, X } from "lucide";
import { createEffect, createMemo, For, Match, Show, Switch } from "solid-js";
import type { NodeState } from "../../api/gen/NodeState";
import type { TopoEdge } from "../../api/gen/TopoEdge";
import type { TopoNode } from "../../api/gen/TopoNode";
import {
  formatBitrate,
  formatBytes,
  formatDbm,
  formatPercent,
  formatRate,
  formatTime,
  NONE,
} from "../../lib/format";
import * as strings from "../../lib/strings";
import { Badge, type Tone } from "../../ui/Badge";
import { Button } from "../../ui/Button";
import { Icon } from "../../ui/Icon";
import { SheetHandle } from "../../ui/SheetHandle";
import type { Graph } from "../../viz/topology/graph";
import {
  canGoDown,
  type Impact,
  impactOf,
  scoreClass,
  weakestFactor,
} from "../../viz/topology/health";
import type { Scene, SceneLink, SceneVertex } from "../../viz/topology/scene";

const t = strings.topology;
const d = t.details;
/** A cluster lists this many of its clients. */
const MEMBERS_SHOWN = 30;

const stateTone: Record<NodeState, Tone> = { online: "ok", degraded: "warn", offline: "crit" };

export interface DetailsProps {
  scene: Scene;
  graph: Graph | undefined;
  selected: string;
  /** The single points of failure. */
  spofs: ReadonlySet<string>;
  /** Whether the map shows what the selected vertex's loss cuts off. */
  showingImpact: boolean;
  onImpact: (on: boolean) => void;
  /** Selects another vertex, as it is. */
  onGo: (id: string) => void;
  pinned: boolean;
  /** Whether the selected vertex's clients are grouped; `undefined` when it has none to group. */
  grouped: boolean | undefined;
  labelOf: (id: string) => string;
  onClose: () => void;
  onSelect: (id: string) => void;
  onUnpin: () => void;
  onToggleGroup: () => void;
  /** The panel's element, as it mounts: below `md` a sheet over the map's bottom. */
  ref?: (element: HTMLElement) => void;
  /** The title heading, focused when the selection changes. */
  headingRef?: (element: HTMLHeadingElement) => void;
}

/**
 * What is known of the selected vertex or link, beside the map; below `md`, a sheet along the
 * screen's bottom edge (D-148) that a drag down on its grip dismisses.
 */
export function DetailsPanel(props: DetailsProps) {
  let sheet: HTMLElement | undefined;
  let heading: HTMLHeadingElement | undefined;
  const vertex = () => props.scene.byId.get(props.selected);
  const link = () => props.scene.links.find((l) => l.id === props.selected && l.edge !== null);
  // Selecting a vertex or link (from the list, the map or a link) puts focus on its heading,
  // announcing what the panel now shows; returning focus to the opener would hide it from AT.
  createEffect(
    () => props.selected,
    () => {
      queueMicrotask(() => {
        if (heading?.isConnected) heading.focus({ preventScroll: true });
      });
    },
  );
  return (
    <Show when={vertex() ?? link()}>
      <section
        aria-label={d.label}
        ref={(element) => {
          sheet = element;
          props.ref?.(element);
        }}
        class="absolute top-3 right-3 flex max-h-[calc(100%-5.5rem)] w-80 flex-col overflow-hidden rounded-card border border-card-edge bg-surface shadow-overlay glass:backdrop-blur-panel max-md:fixed max-md:inset-x-0 max-md:top-auto max-md:bottom-0 max-md:z-30 max-md:max-h-[55dvh] max-md:w-auto max-md:animate-sheet-in max-md:rounded-b-none max-md:border-x-0 max-md:border-b-0 max-md:pb-[env(safe-area-inset-bottom)]"
      >
        <SheetHandle sheet={() => sheet} onDismiss={() => props.onClose()} />
        <Switch>
          <Match when={vertex()}>
            {(v) => (
              <VertexDetails
                {...props}
                vertex={v()}
                headingRef={(element) => {
                  heading = element;
                }}
              />
            )}
          </Match>
          <Match when={link()}>
            {(l) => (
              <LinkDetails
                {...props}
                link={l()}
                headingRef={(element) => {
                  heading = element;
                }}
              />
            )}
          </Match>
        </Switch>
      </section>
    </Show>
  );
}

function Header(props: {
  kind: string;
  title: string;
  onClose: () => void;
  headingRef?: (element: HTMLHeadingElement) => void;
  children?: JSX.Element;
}) {
  return (
    <header class="flex items-start gap-2 border-edge border-b px-4 py-3 max-md:pt-1">
      <div class="min-w-0 flex-1">
        <p class="text-fg-subtle text-xs">{props.kind}</p>
        <h2
          ref={props.headingRef}
          tabindex="-1"
          class="truncate font-semibold text-base tracking-tight outline-none"
          title={props.title}
        >
          {props.title}
        </h2>
        <Show when={props.children}>
          <div class="mt-2 flex flex-wrap gap-1.5">{props.children}</div>
        </Show>
      </div>
      <Button
        variant="ghost"
        size="sm"
        icon={X}
        aria-label={d.close}
        onClick={() => props.onClose()}
      />
    </header>
  );
}

function Rows(props: { children: JSX.Element }) {
  return (
    <dl class="grid grid-cols-[auto_minmax(0,1fr)] gap-x-4 gap-y-2 px-4 py-3 text-sm">
      {props.children}
    </dl>
  );
}

function Row(props: { label: string; children: JSX.Element; mono?: boolean }) {
  return (
    <>
      <dt class="text-fg-subtle">{props.label}</dt>
      <dd class={["min-w-0 break-words text-right", { "font-mono text-xs leading-5": props.mono }]}>
        {props.children}
      </dd>
    </>
  );
}

/** The link a vertex hangs from in the tree view, whether this view draws it or not. */
function uplinkOf(props: DetailsProps, node: TopoNode): TopoEdge | undefined {
  const tree = node.uplink ? props.graph?.edges.get(node.uplink) : undefined;
  return (
    tree ??
    props.scene.links.find((link) => link.target === node.id && link.edge)?.edge ??
    undefined
  );
}

function mediumText(edge: TopoEdge): string {
  const medium = t.medium[edge.medium];
  return edge.band ? `${medium} ${t.band[edge.band]}` : medium;
}

function VertexDetails(props: DetailsProps & { vertex: SceneVertex }) {
  const node = () => props.vertex.node;
  /** What its loss cuts off, where asking means anything. */
  const impact = createMemo(() => {
    const graph = props.graph;
    return graph && canGoDown(graph, props.vertex.id)
      ? impactOf(graph, props.vertex.id)
      : undefined;
  });
  return (
    <>
      <Header
        kind={t.kind[props.vertex.kind]}
        title={props.vertex.label}
        onClose={props.onClose}
        headingRef={props.headingRef}
      >
        <Show when={node()?.state}>
          {(state) => <Badge tone={stateTone[state()]}>{strings.devices.state[state()]}</Badge>}
        </Show>
        <Show when={props.spofs.has(props.vertex.id)}>
          <Badge tone="warn" icon={ShieldAlert}>
            {d.spof}
          </Badge>
        </Show>
        <Show when={props.pinned}>
          <Badge tone="info">{d.pinned}</Badge>
        </Show>
      </Header>
      <div class="min-h-0 flex-1 overflow-y-auto">
        <Show when={node()} fallback={<ClusterMembers {...props} />}>
          {(n) => <NodeRows {...props} node={n()} impact={impact()} />}
        </Show>
      </div>
      <Show
        when={
          props.pinned ||
          props.grouped !== undefined ||
          (impact()?.lost.size ?? 0) > 0 ||
          node()?.node != null ||
          (props.vertex.kind === "client" && node()?.mac)
        }
      >
        <footer class="flex flex-wrap gap-2 border-edge border-t px-4 py-3">
          <Show when={node()?.node}>
            {(id) => (
              <a
                href={`/devices/${id()}`}
                class="inline-flex h-7 items-center gap-1.5 rounded-control bg-accent-fill px-2.5 font-medium text-on-accent text-xs hover:brightness-110"
              >
                <Icon icon={ExternalLink} class="size-3.5" />
                {d.openDevice}
              </a>
            )}
          </Show>
          <Show when={props.vertex.kind === "client" && node()?.mac}>
            {(mac) => (
              <a
                href={`/clients/${mac()}`}
                class="inline-flex h-7 items-center gap-1.5 rounded-control bg-accent-fill px-2.5 font-medium text-on-accent text-xs hover:brightness-110"
              >
                <Icon icon={ExternalLink} class="size-3.5" />
                {d.openClient}
              </a>
            )}
          </Show>
          <Show when={(impact()?.lost.size ?? 0) > 0}>
            <Button
              size="sm"
              icon={props.showingImpact ? Undo2 : Unplug}
              aria-pressed={props.showingImpact ? "true" : "false"}
              onClick={() => props.onImpact(!props.showingImpact)}
            >
              {props.showingImpact ? d.hideImpact : d.showImpact}
            </Button>
          </Show>
          <Show when={props.grouped !== undefined}>
            <Button size="sm" icon={Users} onClick={() => props.onToggleGroup()}>
              {props.grouped ? d.expand : d.collapse}
            </Button>
          </Show>
          <Show when={props.pinned}>
            <Button size="sm" variant="ghost" icon={PinOff} onClick={() => props.onUnpin()}>
              {d.unpin}
            </Button>
          </Show>
        </footer>
      </Show>
    </>
  );
}

function NodeRows(
  props: DetailsProps & { vertex: SceneVertex; node: TopoNode; impact: Impact | undefined },
) {
  const uplink = () => uplinkOf(props, props.node);
  return (
    <Rows>
      <Show when={props.vertex.kind === "client" && props.vertex.host}>
        {(host) => <Row label={d.connectedTo}>{props.labelOf(host())}</Row>}
      </Show>
      <Show when={props.node.ips.length > 0}>
        <Row label={d.addresses} mono>
          <For each={props.node.ips}>{(ip) => <span class="block">{ip}</span>}</For>
        </Row>
      </Show>
      <Show when={props.node.mac}>
        {(mac) => (
          <Row label={d.mac} mono>
            {mac()}
          </Row>
        )}
      </Show>
      <Show when={props.node.cpu_percent !== null}>
        <Row label={d.cpu}>{formatPercent(props.node.cpu_percent)}</Row>
      </Show>
      <Show when={props.node.memory_percent !== null}>
        <Row label={d.memory}>{formatPercent(props.node.memory_percent)}</Row>
      </Show>
      <Show when={uplink()}>
        {(edge) => (
          <>
            <Show when={props.vertex.kind !== "client"}>
              <Row label={d.uplink}>{d.via(props.labelOf(edge().a), mediumText(edge()))}</Row>
            </Show>
            <Show when={edge().ssid}>{(ssid) => <Row label={d.ssid}>{ssid()}</Row>}</Show>
            <Show when={edge().signal_dbm !== null}>
              <Row label={d.signal}>{formatDbm(edge().signal_dbm)}</Row>
            </Show>
            <Show when={props.vertex.kind === "client"}>
              <Row label={d.link}>{mediumText(edge())}</Row>
              <Traffic edge={edge()} />
            </Show>
          </>
        )}
      </Show>
      <Show
        when={props.node.gateway_hops !== null && props.node.gateway_hops > 0}
        fallback={
          <Show when={props.node.hops !== null && props.vertex.kind !== "client"}>
            <Row label={d.hops}>{props.node.hops}</Row>
          </Show>
        }
      >
        <Row label={d.gatewayHops}>
          {d.hopCount(props.node.gateway_hops ?? 0, props.node.wireless_hops)}
        </Row>
      </Show>
      <Show when={props.node.depends_on}>
        {(id) => (
          <Row label={d.dependsOn}>
            <button
              type="button"
              class="rounded-control text-accent hover:underline"
              onClick={() => props.onGo(id())}
            >
              {props.labelOf(id())}
            </button>
          </Row>
        )}
      </Show>
      <Show when={props.impact}>
        {(lost) => <Row label={d.ifDown}>{d.impact(lost().devices, lost().clients)}</Row>}
      </Show>
    </Rows>
  );
}

function ClusterMembers(props: DetailsProps & { vertex: SceneVertex }) {
  const members = () => props.vertex.members.slice(0, MEMBERS_SHOWN);
  const more = () => props.vertex.members.length - members().length;
  return (
    <div class="px-4 py-3">
      <Show when={props.vertex.host}>
        {(host) => (
          <p class="mb-2 text-fg-muted text-sm">
            {d.connectedTo}: {props.labelOf(host())}
          </p>
        )}
      </Show>
      <ul class="flex flex-col">
        <For each={members()}>
          {(id) => (
            <li>
              <button
                type="button"
                class="w-full truncate rounded-control px-2 py-1 text-left text-sm hover:bg-raised"
                onClick={() => props.onSelect(id)}
              >
                {props.labelOf(id)}
              </button>
            </li>
          )}
        </For>
      </ul>
      <Show when={more() > 0}>
        <p class="mt-1 px-2 text-fg-subtle text-xs">{d.more(more())}</p>
      </Show>
    </div>
  );
}

function Traffic(props: { edge: TopoEdge }) {
  return (
    <Show when={props.edge.traffic}>
      {(traffic) => (
        <>
          <Row label={`${d.traffic} · ${d.downstream}`}>{formatBitrate(traffic().down_bps)}</Row>
          <Row label={`${d.traffic} · ${d.upstream}`}>{formatBitrate(traffic().up_bps)}</Row>
          <Row label={d.carried}>
            {formatBytes(traffic().down_bytes)} ↓ · {formatBytes(traffic().up_bytes)} ↑
          </Row>
        </>
      )}
    </Show>
  );
}

/** What holds a link's score back, in words, worth naming below 90. */
function weakestText(edge: TopoEdge): string | null {
  const factor = weakestFactor(edge);
  return factor && d.weakest[factor];
}

function LinkDetails(props: DetailsProps & { link: SceneLink }) {
  // `link()` only matches links that have an edge.
  const edge = () => props.link.edge as TopoEdge;
  const ports = () =>
    [edge().a_port, edge().b_port].some((port) => port !== null)
      ? `${edge().a_port ?? NONE} ↔ ${edge().b_port ?? NONE}`
      : undefined;
  return (
    <>
      <Header
        kind={mediumText(edge())}
        title={`${props.labelOf(edge().a)} ↔ ${props.labelOf(edge().b)}`}
        onClose={props.onClose}
        headingRef={props.headingRef}
      >
        <Badge tone={edge().up ? "ok" : "crit"}>{edge().up ? d.up : d.down}</Badge>
        <Show when={edge().critical}>
          <span title={d.criticalHint}>
            <Badge tone="warn" icon={ShieldAlert}>
              {d.critical}
            </Badge>
          </span>
        </Show>
      </Header>
      <div class="min-h-0 flex-1 overflow-y-auto">
        <Rows>
          <Show when={ports()}>
            {(text) => (
              <Row label={d.ports} mono>
                {text()}
              </Row>
            )}
          </Show>
          <Show when={edge().ssid}>{(ssid) => <Row label={d.ssid}>{ssid()}</Row>}</Show>
          <Show when={edge().signal_dbm !== null}>
            <Row label={d.signal}>{formatDbm(edge().signal_dbm)}</Row>
          </Show>
          <Show when={edge().tq !== null}>
            <Row label={d.tq}>{formatPercent(((edge().tq ?? 0) / 255) * 100)}</Row>
          </Show>
          <Show
            when={edge().score !== null}
            fallback={
              <Show when={edge().quality !== null}>
                <Row label={d.quality}>{edge().quality} / 100</Row>
              </Show>
            }
          >
            <Row label={d.health}>
              <span class={scoreClass(edge().score ?? 0)}>
                {d.score(edge().score ?? 0, weakestText(edge()))}
              </span>
            </Row>
          </Show>
          <Show when={edge().drops.at(-1)} keyed>
            {(last) => (
              <Row label={d.drops}>{d.dropCount(edge().drops.length, formatTime(last))}</Row>
            )}
          </Show>
          <Show when={edge().capacity_mbps !== null}>
            <Row label={d.capacity}>{formatRate((edge().capacity_mbps ?? 0) * 1000)}</Row>
          </Show>
          <Traffic edge={edge()} />
        </Rows>
      </div>
    </>
  );
}
