import { useSearchParams } from "@solidjs/router";
import {
  History,
  Info,
  List,
  Maximize,
  Network,
  PinOff,
  ShieldAlert,
  ShieldCheck,
  ZoomIn,
  ZoomOut,
} from "lucide";
import { createEffect, createMemo, createSignal, For, onSettled, Show, useContext } from "solid-js";
import { api } from "../../lib/api";
import { LiveContext } from "../../lib/live";
import { useNextSteps } from "../../lib/nextStep";
import * as strings from "../../lib/strings";
import { Badge } from "../../ui/Badge";
import { Button } from "../../ui/Button";
import { Dialog } from "../../ui/Dialog";
import { EmptyState } from "../../ui/EmptyState";
import { showToast } from "../../ui/Toast";
import { createLiveGraph } from "../../viz/topology/graph";
import { articulations, type Emphasis, impactEmphasis, impactOf } from "../../viz/topology/health";
import type { Point } from "../../viz/topology/layout/tree";
import {
  buildScene,
  clusterId,
  type Scene,
  type SceneLink,
  sceneCounts,
  type ViewKind,
  vertexLabel,
  viewKinds,
} from "../../viz/topology/scene";
import { type CanvasControls, TopologyCanvas } from "../../viz/topology/TopologyCanvas";
import { DetailsPanel } from "./DetailsPanel";
import { Legend } from "./Legend";
import { type Pins, revertPin, revertUnpin, revertUnpinAll } from "./pins";
import { ReplayBar } from "./ReplayBar";
import { createReplay } from "./replay";
import { ViewSwitch } from "./ViewSwitch";

const t = strings.topology;

type Toggles = Record<ViewKind, ReadonlySet<string>>;

/** Below Tailwind's `md`, where the details are a bottom sheet. */
const PHONE = "(width < 48rem)";

/** A link between nodes, switches or peers (a client's link is listed with the client). */
function backhaul(scene: Scene, link: SceneLink): boolean {
  if (!link.edge) return false;
  const ends = [scene.byId.get(link.source)?.kind, scene.byId.get(link.target)?.kind];
  return !ends.includes("client") && !ends.includes("cluster");
}

/**
 * `/topology`: the live map of the network (features/observability.md, Topology), in the view
 * that `?view=` names, with details of what is selected and a replay of the last 24 h.
 */
export function TopologyPage() {
  const live = useContext(LiveContext);
  const next = useNextSteps();
  const [params, setParams] = useSearchParams<{ view?: string }>();
  const view = (): ViewKind => viewKinds.find((kind) => kind === params.view) ?? "tree";
  const liveGraph = createLiveGraph(live);
  const replay = createReplay();
  const [selected, setSelected] = createSignal<string | null>(null);
  /** Hosts whose clients differ from the view's default: grouped in the tree, apart elsewhere. */
  const [toggles, setToggles] = createSignal<Toggles>({
    tree: new Set(),
    rf: new Set(),
    clients: new Set(),
  });
  const [pins, setPins] = createSignal<Pins>({});
  const [legend, setLegend] = createSignal(false);
  const [listOpen, setListOpen] = createSignal(false);
  /** Whether the single points of failure are stressed. */
  const [weak, setWeak] = createSignal(false);
  /** The vertex whose loss the map shows, while it stays selected. */
  const [whatIf, setWhatIf] = createSignal<string | null>(null);
  let controls: CanvasControls | undefined;
  let map!: HTMLDivElement;
  let sheet: HTMLElement | undefined;
  let listButton: HTMLButtonElement | undefined;
  /** Where focus goes when the details panel closes: the list button or the map. */
  let opener: HTMLElement | undefined;
  const canvas = () => map?.querySelector<HTMLElement>("canvas") ?? undefined;
  const closeDetails = (target?: HTMLElement) => {
    const focusTo = target ?? opener ?? canvas();
    setSelected(null);
    setWhatIf(null);
    queueMicrotask(() => {
      if (focusTo?.isConnected) focusTo.focus({ preventScroll: true });
    });
  };
  const selectFromMap = (id: string | null) => {
    if (id === null) {
      closeDetails(canvas());
      return;
    }
    opener = canvas();
    setSelected(id);
  };
  const selectFromList = (id: string) => {
    opener = listButton;
    setSelected(id);
    setListOpen(false);
  };

  onSettled(() => {
    api.topology.layout().then(
      (list) =>
        setPins(Object.fromEntries(list.map((pin) => [pin.vertex, { x: pin.x, y: pin.y }]))),
      () => {},
    );
  });
  createEffect(
    () => t.title,
    (title) => {
      document.title = `${title} · ${strings.appName}`;
    },
  );

  // Below md the details are a sheet over the map's bottom: the selected vertex stays above it.
  createEffect(
    () => selected(),
    (id) => {
      if (!id || !matchMedia(PHONE).matches) return;
      requestAnimationFrame(() => {
        if (!sheet?.isConnected) return;
        const covered = map.getBoundingClientRect().bottom - (innerHeight - sheet.offsetHeight);
        if (covered > 0) controls?.reveal(id, covered);
      });
    },
  );

  const replaying = () => replay.at() !== null;
  const graph = () => (replaying() ? (replay.graph() ?? liveGraph()) : liveGraph());
  const names = createMemo(() => new Map(live.fleet.nodes.map((node) => [node.id, node.name])));
  const grouped = (host: string) => (view() === "tree") !== toggles()[view()].has(host);
  const scene = createMemo(() => {
    const current = graph();
    if (!current) return undefined;
    return buildScene(current, view(), {
      clustered: grouped,
      nodeName: (node) => (node.node === null ? undefined : names().get(node.node)),
    });
  });
  const spofs = createMemo(() => {
    const current = graph();
    return current ? articulations(current) : new Set<string>();
  });
  const impact = createMemo(() => {
    const id = whatIf();
    const current = graph();
    return id && current && id === selected() ? impactOf(current, id) : undefined;
  });
  const emphasis = createMemo((): Emphasis | null => {
    const current = scene();
    const lost = impact();
    if (current && lost) return impactEmphasis(current, lost);
    return weak() ? { kind: "weak", vertices: spofs() } : null;
  });
  const counts = createMemo(() => {
    const current = graph();
    return current ? sceneCounts(current) : { devices: 0, clients: 0 };
  });
  const labelOf = (id: string) => {
    const known = scene()?.byId.get(id)?.label;
    if (known) return known;
    const node = graph()?.nodes.get(id);
    return node
      ? vertexLabel(node, (n) => (n.node === null ? undefined : names().get(n.node)))
      : id;
  };
  /** Whether a vertex has clients to group: a host of some, or their cluster. */
  const hostOf = (id: string): string | undefined => {
    const current = scene();
    const vertex = current?.byId.get(id);
    if (!current || !vertex || current.view === "rf") return undefined;
    if (vertex.kind === "cluster") return vertex.host ?? undefined;
    if (current.byId.has(clusterId(id))) return id;
    return current.vertices.some((v) => v.host === id && v.kind === "client") ? id : undefined;
  };
  const toggleGroup = (host: string) => {
    setToggles((all) => {
      const set = new Set(all[view()]);
      if (!set.delete(host)) set.add(host);
      return { ...all, [view()]: set };
    });
  };

  const pin = (id: string, at: Point) => {
    setPins({ ...pins(), [id]: at });
    api.topology.pin(id, at).catch(() => {
      setPins((now) => revertPin(now, id, at));
      showToast({ title: t.pinFailed, tone: "crit" });
    });
  };
  const unpin = (id: string) => {
    const { [id]: previous, ...rest } = pins();
    setPins(rest);
    api.topology.unpin(id).catch(() => {
      if (previous) setPins((now) => revertUnpin(now, id, previous));
      showToast({ title: t.unpinFailed, tone: "crit" });
    });
  };
  const unpinAll = () => {
    const before = pins();
    setPins({});
    api.topology.unpinAll().catch(() => {
      setPins((now) => revertUnpinAll(now, before));
      showToast({ title: t.unpinAllFailed, tone: "crit" });
    });
  };

  return (
    <div class="flex h-[calc(100dvh-6.5rem)] min-h-[28rem] flex-col gap-3">
      <header class="flex flex-wrap items-center gap-x-3 gap-y-2">
        <h1 class="font-semibold text-2xl tracking-tight">{t.title}</h1>
        {/* A failed load shows the live map, and the bar says so. */}
        <Show when={replaying() && !replay.failed()}>
          <Badge tone="info" icon={History}>
            {t.replay.replaying}
          </Badge>
        </Show>
        <Show when={weak() && graph()}>
          <Show
            when={spofs().size > 0}
            fallback={
              <Badge tone="ok" icon={ShieldCheck}>
                {t.weak.none}
              </Badge>
            }
          >
            <Badge tone="warn" icon={ShieldAlert}>
              {t.weak.count(spofs().size)}
            </Badge>
          </Show>
        </Show>
        <div class="ms-auto flex flex-wrap items-center gap-2">
          <Button
            ref={(element) => {
              listButton = element;
            }}
            variant="ghost"
            size="sm"
            icon={List}
            aria-label={t.list}
            title={t.list}
            aria-expanded={listOpen() ? "true" : "false"}
            onClick={() => setListOpen(true)}
          />
          <ViewSwitch
            value={view()}
            onChange={(next) => setParams({ view: next }, { replace: true })}
          />
          <div class="flex items-center gap-1">
            <Button
              variant="ghost"
              size="sm"
              icon={ZoomOut}
              aria-label={t.toolbar.zoomOut}
              title={t.toolbar.zoomOut}
              onClick={() => controls?.zoom(0.8)}
            />
            <Button
              variant="ghost"
              size="sm"
              icon={ZoomIn}
              aria-label={t.toolbar.zoomIn}
              title={t.toolbar.zoomIn}
              onClick={() => controls?.zoom(1.25)}
            />
            <Button
              variant="ghost"
              size="sm"
              icon={Maximize}
              aria-label={t.toolbar.fit}
              title={t.toolbar.fit}
              onClick={() => controls?.fit()}
            />
            <Show when={view() !== "tree" && Object.keys(pins()).length > 0}>
              <Button variant="ghost" size="sm" icon={PinOff} onClick={unpinAll}>
                {t.toolbar.unpinAll}
              </Button>
            </Show>
            <Button
              variant="ghost"
              size="sm"
              icon={ShieldAlert}
              aria-label={t.toolbar.weakSpots}
              title={t.toolbar.weakSpots}
              aria-pressed={weak() ? "true" : "false"}
              onClick={() => setWeak((on) => !on)}
            />
            <Button
              variant="ghost"
              size="sm"
              icon={Info}
              aria-label={t.toolbar.legend}
              title={t.toolbar.legend}
              aria-pressed={legend() ? "true" : "false"}
              onClick={() => setLegend((open) => !open)}
            />
          </div>
        </div>
      </header>
      <div
        ref={map}
        class="relative min-h-0 flex-1 overflow-hidden rounded-card border border-card-edge bg-canvas shadow-card"
      >
        <Show
          when={scene()}
          fallback={
            <p role="status" class="py-20 text-center text-fg-subtle text-sm">
              {t.loading}…
            </p>
          }
        >
          {(current) => (
            <Show
              when={counts().devices > 0}
              fallback={
                <div class="py-12">
                  <EmptyState
                    icon={Network}
                    title={t.empty.title}
                    description={t.empty.description}
                    actions={next.adoptFirst()}
                  />
                </div>
              }
            >
              <TopologyCanvas
                scene={current()}
                pins={pins()}
                selected={selected()}
                emphasis={emphasis()}
                flows={!replaying()}
                label={t.canvas(counts().devices, counts().clients)}
                onSelect={selectFromMap}
                onActivate={(id) => {
                  const host = hostOf(id);
                  if (host) toggleGroup(host);
                }}
                onPin={pin}
                controls={(c) => {
                  controls = c;
                }}
              />
              <Show when={selected()}>
                {(id) => (
                  <DetailsPanel
                    scene={current()}
                    graph={graph()}
                    selected={id()}
                    spofs={spofs()}
                    showingImpact={impact() !== undefined}
                    onImpact={(on) => setWhatIf(on ? id() : null)}
                    onGo={setSelected}
                    pinned={view() !== "tree" && id() in pins()}
                    grouped={hostOf(id()) === undefined ? undefined : grouped(hostOf(id()) ?? "")}
                    labelOf={labelOf}
                    ref={(element) => {
                      sheet = element;
                    }}
                    onClose={() => closeDetails()}
                    onSelect={(member) => {
                      const host = hostOf(id());
                      if (host && grouped(host)) toggleGroup(host);
                      setSelected(member);
                    }}
                    onUnpin={() => unpin(id())}
                    onToggleGroup={() => {
                      const host = hostOf(id());
                      if (!host) return;
                      toggleGroup(host);
                      if (id() === clusterId(host)) setSelected(host);
                    }}
                  />
                )}
              </Show>
              <Show when={legend()}>
                <Legend />
              </Show>
              <p class="pointer-events-none absolute top-3 left-3 hidden text-fg-subtle text-xs md:block">
                {view() === "tree" ? t.toolbar.hintTree : t.toolbar.hint}
              </p>
              <div class="absolute inset-x-3 bottom-3">
                <ReplayBar replay={replay} />
              </div>
            </Show>
          )}
        </Show>
      </div>
      <Dialog
        open={listOpen()}
        onOpenChange={setListOpen}
        title={t.list}
        size="md"
        class="max-h-[min(36rem,80vh)]"
      >
        <Show when={scene()}>
          {(current) => (
            <ul aria-label={t.list} class="flex flex-col gap-1 divide-y divide-edge px-4 pb-4">
              <For each={current().vertices}>
                {(vertex) => (
                  <li>
                    <button
                      type="button"
                      class="w-full rounded-control px-2 py-2 text-left text-sm hover:bg-raised focus-visible:outline-2 focus-visible:outline-accent"
                      onClick={() => selectFromList(vertex.id)}
                    >
                      {vertex.label}, {t.kind[vertex.kind]}
                    </button>
                  </li>
                )}
              </For>
              <For each={current().links.filter((link) => backhaul(current(), link))}>
                {(link) => (
                  <li>
                    <button
                      type="button"
                      class="w-full rounded-control px-2 py-2 text-left text-sm hover:bg-raised focus-visible:outline-2 focus-visible:outline-accent"
                      onClick={() => selectFromList(link.id)}
                    >
                      {t.linkItem(
                        labelOf(link.source),
                        labelOf(link.target),
                        t.medium[link.medium],
                      )}
                    </button>
                  </li>
                )}
              </For>
            </ul>
          )}
        </Show>
      </Dialog>
    </div>
  );
}
