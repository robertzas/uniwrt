import { createEffect, createMemo, createSignal, For, Show } from "solid-js";
import type { NodeState } from "../../api/gen/NodeState";
import * as strings from "../../lib/strings";
import type { PlanFrame, PlanPoint } from "../../viz/floorplan/PlanCanvas";

const t = strings.floors.devices;

/** A device on the plan, where it is drawn now (dragged or nudged positions included). */
export interface Marker {
  node: number;
  name: string;
  state: NodeState | undefined;
  at: PlanPoint;
  /** Where on the plan it hangs, in words for screen readers. */
  position?: string | undefined;
}

const tones: Record<NodeState, string> = {
  online: "fill-ok",
  degraded: "fill-warn",
  offline: "fill-crit",
};

/** Arrow keys move a marker this many screen pixels (Shift: five times). */
const NUDGE_PX = 8;

/**
 * The devices placed on the floor, in screen space so they keep their size at any zoom. Admins
 * drag them (`onMove` while dragging, `onDrop` once released) or focus one and use the arrow
 * keys (`onNudge`). Plans are drawn on white, so labels are dark with a white halo in any theme.
 */
export function Markers(props: {
  frame: PlanFrame;
  markers: readonly Marker[];
  editable: boolean;
  onMove: (node: number, at: PlanPoint) => void;
  onDrop: (node: number) => void;
  onNudge: (node: number, dx: number, dy: number) => void;
}) {
  let dragging: { node: number; pointer: number; moved: boolean } | undefined;
  /** The marker the keyboard is moving (Enter/Space enters, Enter/Escape leaves). */
  const [active, setActive] = createSignal<number | null>(null);
  createEffect(
    () => props.editable,
    (editable) => {
      if (!editable) setActive(null);
    },
  );
  const down = (event: PointerEvent, node: number) => {
    // An editable marker drags instead of panning; every other mode (place, scale, walls, or a
    // viewer) leaves the pointer to the plan underneath it.
    if (!props.editable || event.button !== 0) return;
    event.stopPropagation();
    if (active() === node) setActive(null);
    dragging = { node, pointer: event.pointerId, moved: false };
    (event.currentTarget as Element).setPointerCapture?.(event.pointerId);
  };
  const move = (event: PointerEvent) => {
    if (dragging?.pointer !== event.pointerId) return;
    dragging.moved = true;
    props.onMove(dragging.node, props.frame.toPlan(event.clientX, event.clientY));
  };
  const up = (event: PointerEvent) => {
    if (dragging?.pointer !== event.pointerId) return;
    const { node, moved } = dragging;
    dragging = undefined;
    if (moved) props.onDrop(node);
  };
  const key = (event: KeyboardEvent, node: number) => {
    if (!props.editable || event.altKey || event.ctrlKey || event.metaKey) return;
    const moving = active() === node;
    if (event.key === "Enter" || event.key === " ") {
      event.preventDefault();
      setActive(moving ? null : node);
      return;
    }
    if (event.key === "Escape" && moving) {
      event.preventDefault();
      event.stopPropagation();
      setActive(null);
      return;
    }
    if (!moving) return;
    const step = (event.shiftKey ? 5 * NUDGE_PX : NUDGE_PX) / props.frame.zoom();
    const moves: Record<string, [number, number]> = {
      ArrowLeft: [-step, 0],
      ArrowRight: [step, 0],
      ArrowUp: [0, -step],
      ArrowDown: [0, step],
    };
    const delta = moves[event.key];
    if (!delta) return;
    event.preventDefault();
    props.onNudge(node, delta[0], delta[1]);
  };
  // Keyed by node id, so a marker keeps its element (and the pointer's capture) as it moves.
  const byNode = createMemo(() => new Map(props.markers.map((m) => [m.node, m])));
  const ids = createMemo(() => props.markers.map((m) => m.node));
  return (
    <For each={ids()}>
      {(id) => (
        <Show when={byNode().get(id)}>
          {(marker) => {
            const at = () => props.frame.project(marker().at);
            const detail = () =>
              [marker().state ? t.state[marker().state as NodeState] : undefined, marker().position]
                .filter(Boolean)
                .join(", ") || undefined;
            const moving = () => active() === marker().node;
            return (
              // biome-ignore lint/a11y/noStaticElementInteractions: SVG markers are buttons only when editable, else labelled images.
              // biome-ignore lint/a11y/useAriaPropsSupportedByRole: editable markers are role=button; the role is dynamic.
              <g
                role={props.editable ? "button" : "img"}
                tabindex={props.editable ? 0 : undefined}
                aria-pressed={props.editable ? (moving() ? "true" : "false") : undefined}
                aria-keyshortcuts={
                  props.editable ? "Enter Space ArrowLeft ArrowRight ArrowUp ArrowDown" : undefined
                }
                aria-label={
                  props.editable
                    ? moving()
                      ? t.markerMoving(marker().name, detail())
                      : t.marker(marker().name, detail())
                    : marker().name
                }
                transform={`translate(${at().x} ${at().y})`}
                class={[
                  "outline-none [&:focus-visible>circle:first-child]:stroke-accent",
                  props.editable && "cursor-move",
                ]}
                onPointerDown={(event) => down(event, marker().node)}
                onPointerMove={move}
                onPointerUp={up}
                onKeyDown={(event) => key(event, marker().node)}
                onBlur={() => {
                  if (moving()) setActive(null);
                }}
              >
                <circle r="13" fill="#fff" stroke="#fff" stroke-width="3" />
                <circle
                  r="9"
                  class={marker().state ? tones[marker().state as NodeState] : "fill-fg-subtle"}
                />
                <circle r="3.5" fill="#fff" />
                <text
                  y="27"
                  text-anchor="middle"
                  fill="#111827"
                  stroke="#fff"
                  stroke-width="3"
                  paint-order="stroke"
                  class="pointer-events-none font-medium text-xs"
                >
                  {marker().name}
                </text>
              </g>
            );
          }}
        </Show>
      )}
    </For>
  );
}
