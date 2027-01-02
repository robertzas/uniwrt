import type { JSX } from "@solidjs/web";
import { Ruler } from "lucide";
import { createEffect, createMemo, createSignal, For, onSettled, Show, untrack } from "solid-js";
import type { Floor } from "../../api/gen/Floor";
import type { LengthUnit } from "../../api/gen/LengthUnit";
import type { NodeSummary } from "../../api/gen/NodeSummary";
import { api, errorText } from "../../lib/api";
import * as strings from "../../lib/strings";
import { Button } from "../../ui/Button";
import { focusFirstInvalid, INPUT, SELECT } from "../../ui/FormField";
import { Icon } from "../../ui/Icon";
import { showToast } from "../../ui/Toast";
import { PlanCanvas, type PlanFrame, type PlanPoint } from "../../viz/floorplan/PlanCanvas";
import { type Marker, Markers } from "./Markers";
import { formatLength, scaleBar, toMeters } from "./units";
import type { WallsState } from "./walls/createWalls";
import { SNAP_PX, WallsLayer } from "./walls/WallsLayer";
import { WallsToolbar } from "./walls/WallsToolbar";

const t = strings.floors;

/** What clicks on the plan do: pan (idle), place a device, pick the scale's two ends, or draw walls. */
export type Mode =
  | { kind: "idle" }
  | { kind: "place"; node: number; name: string }
  | { kind: "scale"; from?: PlanPoint; to?: PlanPoint }
  | { kind: "walls" };

/** A nudge is saved once the arrow keys rest this long. */
const NUDGE_SAVE_MS = 400;
const MIN_SCALE_PX = 10;

/**
 * A floor's plan with its devices (D-117). Admins drag or nudge devices (saved when released),
 * place one picked in the devices panel (`mode` "place") and set the scale by clicking both ends
 * of a known length, then entering it in m or ft, and draw walls (`walls`, M6.2c). Every save
 * answers with the floor (`onSaved`).
 */
export function FloorEditor(props: {
  floor: Floor;
  nodes: readonly NodeSummary[];
  admin: boolean;
  mode: Mode;
  onMode: (mode: Mode) => void;
  onSaved: (floor: Floor) => void;
  /** The floor's walls as drawn, and drawing them. */
  walls: WallsState;
  /** Drawn on the plan (the heatmap), given the positions being dragged or nudged. */
  underlay?: (moving: ReadonlyMap<number, PlanPoint>) => JSX.Element;
  /** Drawn over the plan under the devices (a suggested spot). */
  marks?: (frame: PlanFrame) => JSX.Element;
}) {
  const [zoom, setZoom] = createSignal(1);
  /** Positions being dragged or nudged, ahead of the floor that saves them. */
  const [moving, setMoving] = createSignal<ReadonlyMap<number, PlanPoint>>(new Map());
  const [length, setLength] = createSignal("");
  const [unit, setUnit] = createSignal<LengthUnit>("m");
  const [scaleError, setScaleError] = createSignal<string>();
  let scaleForm: HTMLFormElement | undefined;
  const timers = new Map<number, ReturnType<typeof setTimeout>>();
  /** Nudged positions not saved yet with the floor they belong to, flushed if the editor goes away. */
  const pending = new Map<number, { floorId: number; at: PlanPoint }>();
  /** Each node's saves run in order; only the newest answer reaches the floor. */
  const queues = new Map<number, Promise<void>>();
  const seqs = new Map<number, number>();
  /** The latest floor saved for a node while a newer queued save superseded its answer. */
  const unapplied = new Map<number, Floor>();

  const image = () => props.floor.image;
  const names = createMemo(() => new Map(props.nodes.map((n) => [n.id, n])));
  const markers = createMemo<Marker[]>(() => {
    const plan = image();
    return props.floor.nodes.map((placement) => {
      const node = names().get(placement.node);
      const at = moving().get(placement.node) ?? placement.at;
      return {
        node: placement.node,
        name: node?.name ?? strings.metrics.node(String(placement.node)),
        state: node?.status.state,
        at,
        position: plan
          ? t.devices.position(
              Math.round((at.x / Math.max(1, plan.width_px)) * 100),
              Math.round((at.y / Math.max(1, plan.height_px)) * 100),
            )
          : undefined,
      };
    });
  });
  const clamp = (point: PlanPoint): PlanPoint => {
    const plan = image();
    if (!plan) return point;
    return {
      x: Math.min(plan.width_px, Math.max(0, point.x)),
      y: Math.min(plan.height_px, Math.max(0, point.y)),
    };
  };
  const setMoved = (node: number, at: PlanPoint | undefined) =>
    setMoving((now) => {
      const next = new Map(now);
      if (at) next.set(node, at);
      else next.delete(node);
      return next;
    });
  const save = (node: number, at: PlanPoint, floorId = untrack(() => props.floor.id)) => {
    // A pending nudge belongs to the floor it started on; it was clamped there and must not be
    // clamped to another floor's plan or saved to the newly selected one.
    const target = floorId === untrack(() => props.floor.id) ? clamp(at) : at;
    const seq = (seqs.get(node) ?? 0) + 1;
    seqs.set(node, seq);
    const previous = queues.get(node) ?? Promise.resolve();
    const run = previous
      .catch(() => undefined)
      .then(async () => {
        try {
          const saved = await api.floors.place(floorId, node, target);
          if (seqs.get(node) !== seq) {
            // A newer save is queued: keep this answer in case that save fails.
            unapplied.set(node, saved);
            return;
          }
          unapplied.delete(node);
          props.onSaved(saved);
          const current = untrack(() => moving().get(node));
          if (!current || (current.x === target.x && current.y === target.y)) {
            setMoved(node, undefined);
          }
        } catch (err) {
          if (seqs.get(node) !== seq) return;
          showToast({ title: errorText(err) ?? t.dialog.failed, tone: "crit" });
          // Back to the last floor the server kept, and the position it has there.
          const kept = unapplied.get(node);
          unapplied.delete(node);
          if (kept) props.onSaved(kept);
          const current = untrack(() => moving().get(node));
          if (current && current.x === target.x && current.y === target.y) {
            setMoved(node, undefined);
          }
        }
      });
    queues.set(node, run);
    void run.finally(() => {
      if (queues.get(node) === run) queues.delete(node);
    });
  };
  const cancelNudge = (node: number) => {
    const timer = timers.get(node);
    if (timer !== undefined) clearTimeout(timer);
    timers.delete(node);
    pending.delete(node);
  };
  const drop = (node: number) => {
    const at = moving().get(node);
    if (at) void save(node, at);
  };
  const nudge = (node: number, dx: number, dy: number) => {
    const floorId = untrack(() => props.floor.id);
    const from = moving().get(node) ?? props.floor.nodes.find((p) => p.node === node)?.at;
    if (!from) return;
    const at = clamp({ x: from.x + dx, y: from.y + dy });
    setMoved(node, at);
    pending.set(node, { floorId, at });
    clearTimeout(timers.get(node));
    timers.set(
      node,
      setTimeout(() => {
        timers.delete(node);
        const latest = pending.get(node);
        pending.delete(node);
        if (latest) void save(node, latest.at, latest.floorId);
      }, NUDGE_SAVE_MS),
    );
  };

  const tolerance = () => SNAP_PX / zoom();
  const pick = (point: PlanPoint, event: { altKey: boolean }) => {
    const mode = props.mode;
    const at = clamp(point);
    if (mode.kind === "walls") {
      props.walls.click(at, tolerance(), event.altKey);
    } else if (mode.kind === "place") {
      props.onMode({ kind: "idle" });
      void save(mode.node, at);
    } else if (mode.kind === "scale") {
      if (!mode.from || mode.to) {
        props.onMode({ kind: "scale", from: at });
        setScaleError(undefined);
      } else if (Math.hypot(at.x - mode.from.x, at.y - mode.from.y) < MIN_SCALE_PX) {
        setScaleError(t.scale.tooShort);
      } else {
        props.onMode({ kind: "scale", from: mode.from, to: at });
      }
    }
  };
  const saveScale = async (event: SubmitEvent) => {
    event.preventDefault();
    const mode = props.mode;
    const value = Number(length());
    const meters = toMeters(value, unit());
    if (mode.kind !== "scale" || !mode.from || !mode.to) return;
    if (!Number.isFinite(value) || meters < 0.1 || meters > 1000) {
      setScaleError(t.scale.invalid);
      focusFirstInvalid(scaleForm);
      return;
    }
    const { name, level, height_m } = props.floor;
    try {
      const floor = await api.floors.update(props.floor.id, {
        name,
        level,
        height_m,
        scale: { from: mode.from, to: mode.to, length_m: meters, unit: unit() },
      });
      props.onSaved(floor);
      props.onMode({ kind: "idle" });
      showToast({ title: t.scale.saved, tone: "ok" });
    } catch (err) {
      setScaleError(errorText(err) ?? t.dialog.failed);
    }
  };

  // Each scale session starts from the floor's unit, empty.
  createEffect(
    () => props.mode.kind === "scale",
    (scaling) => {
      if (!scaling) return;
      setLength("");
      setUnit(untrack(() => props.floor.scale?.unit ?? "m"));
      setScaleError(undefined);
    },
  );
  // Leaving the walls ends whatever drawing them was doing; opening them on a floor without
  // walls traces its plan for suggestions.
  createEffect(
    () => props.mode.kind === "walls",
    (drawing) =>
      untrack(() => {
        if (drawing) props.walls.open();
        else props.walls.end();
      }),
  );
  onSettled(() => {
    const onKey = (event: KeyboardEvent) => {
      if (props.mode.kind === "walls" && props.walls.key(event)) {
        event.preventDefault();
        return;
      }
      if (event.key === "Escape" && props.mode.kind !== "idle") props.onMode({ kind: "idle" });
    };
    document.addEventListener("keydown", onKey);
    return () => {
      document.removeEventListener("keydown", onKey);
      for (const timer of timers.values()) clearTimeout(timer);
      // Leaving before the debounce fires still saves what was nudged, on the floor it was nudged on.
      for (const [node, nudge] of [...pending]) void save(node, nudge.at, nudge.floorId);
      timers.clear();
      pending.clear();
    };
  });

  const hint = () => {
    const mode = props.mode;
    if (mode.kind === "place") return t.devices.placeHint(mode.name);
    if (mode.kind === "scale" && !mode.to) return mode.from ? t.scale.pickTo : t.scale.pickFrom;
    return undefined;
  };
  /** A length in plan pixels as the floor shows distances. */
  const distance = (px: number) => {
    const scale = props.floor.scale;
    if (!scale) return undefined;
    const per = scale.length_m / Math.hypot(scale.to.x - scale.from.x, scale.to.y - scale.from.y);
    return formatLength(px * per, scale.unit);
  };
  const bar = () => {
    const scale = props.floor.scale;
    if (!scale) return undefined;
    const length_px = Math.hypot(scale.to.x - scale.from.x, scale.to.y - scale.from.y);
    return scaleBar(scale.length_m / length_px, zoom(), scale.unit);
  };

  return (
    <Show when={image()}>
      {(plan) => (
        <>
          <PlanCanvas
            src={api.floors.imageUrl(props.floor.id, plan().version)}
            width={plan().width_px}
            height={plan().height_px}
            label={t.canvas.plan(props.floor.name)}
            picking={props.mode.kind !== "idle"}
            onPick={pick}
            onHover={(point, event) => {
              if (props.mode.kind === "walls") {
                props.walls.move(point && clamp(point), tolerance(), event.altKey);
              }
            }}
            onZoom={setZoom}
            underlay={props.underlay?.(moving())}
            overlay={
              <>
                <Show when={props.mode.kind === "walls"}>
                  <WallsToolbar
                    state={props.walls}
                    length={distance}
                    onDone={() => props.onMode({ kind: "idle" })}
                  />
                </Show>
                <Show when={hint()}>
                  {(text) => (
                    <p
                      role="status"
                      class="absolute top-2 left-2 max-w-[70%] rounded-control border border-edge bg-surface/95 px-3 py-2 text-sm shadow-card"
                    >
                      {text()}
                      <Show when={scaleError()}>
                        {(error) => (
                          <span role="alert" class="mt-1 block text-crit-text text-xs">
                            {error()}
                          </span>
                        )}
                      </Show>
                    </p>
                  )}
                </Show>
                <Show when={props.mode.kind === "scale" && props.mode.to}>
                  <form
                    ref={(el) => {
                      scaleForm = el;
                    }}
                    aria-label={t.scale.set}
                    onSubmit={saveScale}
                    class="absolute top-2 left-2 flex max-w-[calc(100%-4rem)] flex-wrap items-end gap-2 rounded-control border border-edge bg-surface/95 p-3 shadow-card"
                  >
                    <div class="flex flex-col gap-1 text-xs">
                      <label for="scale-length" class="font-medium">
                        {t.scale.length}
                      </label>
                      <input
                        id="scale-length"
                        class={[INPUT, "w-28"]}
                        type="number"
                        inputmode="decimal"
                        step="any"
                        min="0"
                        value={length()}
                        onInput={(event) => setLength(event.currentTarget.value)}
                        aria-invalid={scaleError() ? "true" : undefined}
                        aria-describedby={scaleError() ? "floor-scale-error" : undefined}
                        autofocus
                      />
                    </div>
                    <div class="flex flex-col gap-1 text-xs">
                      <label for="scale-unit" class="font-medium">
                        {t.scale.unit}
                      </label>
                      <select
                        id="scale-unit"
                        class={[SELECT, "w-20"]}
                        value={unit()}
                        onChange={(event) => setUnit(event.currentTarget.value as LengthUnit)}
                      >
                        <option value="m">m</option>
                        <option value="ft">ft</option>
                      </select>
                    </div>
                    <Button type="submit" variant="primary" size="sm">
                      {t.scale.save}
                    </Button>
                    <Button
                      type="button"
                      variant="ghost"
                      size="sm"
                      onClick={() => props.onMode({ kind: "idle" })}
                    >
                      {t.scale.cancel}
                    </Button>
                    <Show when={scaleError()}>
                      {(error) => (
                        <p
                          id="floor-scale-error"
                          role="alert"
                          class="w-full text-crit-text text-xs"
                        >
                          {error()}
                        </p>
                      )}
                    </Show>
                  </form>
                </Show>
                <Show when={bar()}>
                  {(b) => (
                    <div
                      role="img"
                      aria-label={`${t.scale.bar}: ${b().label}`}
                      class="pointer-events-none absolute bottom-2 left-2 flex items-center gap-2 rounded-control bg-surface/90 px-2 py-1 text-fg text-xs shadow-card"
                    >
                      <Icon icon={Ruler} class="size-3.5 text-fg-muted" />
                      <svg width={Math.round(b().px)} height="8" aria-hidden="true">
                        <path
                          d={`M0.5 0v8M${Math.round(b().px) - 0.5} 0v8M0 4H${Math.round(b().px)}`}
                          class="stroke-fg"
                          stroke-width="1.5"
                        />
                      </svg>
                      <span class="font-mono tabular-nums">{b().label}</span>
                    </div>
                  )}
                </Show>
              </>
            }
          >
            {(frame) => (
              <>
                <WallsLayer
                  frame={frame}
                  walls={props.walls.shown()}
                  state={props.mode.kind === "walls" ? props.walls : undefined}
                  length={distance}
                />
                <Show when={props.mode.kind === "scale" && props.mode.from}>
                  {(from) => {
                    const a = () => frame.project(from());
                    const b = () => {
                      const mode = props.mode;
                      return mode.kind === "scale" && mode.to ? frame.project(mode.to) : a();
                    };
                    return (
                      <g class="pointer-events-none">
                        <line
                          x1={a().x}
                          y1={a().y}
                          x2={b().x}
                          y2={b().y}
                          class="stroke-accent"
                          stroke-width="2.5"
                          stroke-dasharray="6 4"
                        />
                        <circle cx={a().x} cy={a().y} r="5" class="fill-accent" />
                        <circle cx={b().x} cy={b().y} r="5" class="fill-accent" />
                      </g>
                    );
                  }}
                </Show>
                {props.marks?.(frame)}
                <Markers
                  frame={frame}
                  markers={markers()}
                  editable={props.admin && props.mode.kind === "idle"}
                  onMove={(node, at) => {
                    cancelNudge(node);
                    setMoved(node, clamp(at));
                  }}
                  onDrop={drop}
                  onNudge={nudge}
                />
              </>
            )}
          </PlanCanvas>
          <ul class="sr-only" aria-label={t.devices.list}>
            <For each={markers()}>
              {(marker) => (
                <li>{`${marker.name}${marker.state ? `, ${t.devices.state[marker.state]}` : ""}`}</li>
              )}
            </For>
          </ul>
        </>
      )}
    </Show>
  );
}
