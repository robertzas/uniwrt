import type { TopoEdge } from "../../../api/gen/TopoEdge";
import type { Point } from "../layout/tree";
import type { Scene } from "../scene";

/** World to screen: `screen = world × k + (x, y)`, in CSS pixels. */
export interface Camera {
  x: number;
  y: number;
  k: number;
}

export const MIN_ZOOM = 0.15;
export const MAX_ZOOM = 4;

export function toScreen(camera: Camera, point: Point): Point {
  return { x: point.x * camera.k + camera.x, y: point.y * camera.k + camera.y };
}

export function toWorld(camera: Camera, point: Point): Point {
  return { x: (point.x - camera.x) / camera.k, y: (point.y - camera.y) / camera.k };
}

/** Zooms by `factor` around a screen point, which stays where it is. */
export function zoomAt(camera: Camera, factor: number, at: Point): Camera {
  const k = Math.min(MAX_ZOOM, Math.max(MIN_ZOOM, camera.k * factor));
  const ratio = k / camera.k;
  return { k, x: at.x - (at.x - camera.x) * ratio, y: at.y - (at.y - camera.y) * ratio };
}

/** Room kept between a revealed vertex's edge and what covers the view, in screen pixels. */
const REVEAL_MARGIN = 24;

/**
 * The camera panned up or down just enough that a vertex at `at` (world) with `radius` shows
 * between `top` and the bottom `covered` pixels of a view `height` tall; `undefined` when it
 * already does. A vertex that can't fit both ways keeps clear of the cover.
 */
export function revealCamera(
  camera: Camera,
  at: Point,
  radius: number,
  height: number,
  covered: number,
  top: number,
): Camera | undefined {
  const y = at.y * camera.k + camera.y;
  const reach = radius * camera.k + REVEAL_MARGIN;
  const bottom = height - covered - reach;
  const shift = y > bottom ? bottom - y : y < Math.min(top, bottom) ? Math.min(top, bottom) - y : 0;
  return shift === 0 ? undefined : { ...camera, y: camera.y + shift };
}

/** Room kept clear at each side of the view, in screen pixels (for overlays). */
export interface Insets {
  top: number;
  right: number;
  bottom: number;
  left: number;
}

/** Clear of the hint above the map and the replay bar below it. */
export const DEFAULT_INSETS: Insets = { top: 64, right: 56, bottom: 96, left: 56 };

/** The camera that shows every point within a `width` × `height` view, at most at 1.5×. */
export function fitCamera(
  points: Iterable<Point>,
  width: number,
  height: number,
  insets: Insets = DEFAULT_INSETS,
): Camera {
  let [minX, minY, maxX, maxY] = [Infinity, Infinity, -Infinity, -Infinity];
  for (const point of points) {
    minX = Math.min(minX, point.x);
    minY = Math.min(minY, point.y);
    maxX = Math.max(maxX, point.x);
    maxY = Math.max(maxY, point.y);
  }
  const innerWidth = Math.max(1, width - insets.left - insets.right);
  const innerHeight = Math.max(1, height - insets.top - insets.bottom);
  const centerX = insets.left + innerWidth / 2;
  const centerY = insets.top + innerHeight / 2;
  if (!Number.isFinite(minX)) return { x: centerX, y: centerY, k: 1 };
  const spanX = Math.max(maxX - minX, 1);
  const spanY = Math.max(maxY - minY, 1);
  const k = Math.min(1.5, Math.max(MIN_ZOOM, Math.min(innerWidth / spanX, innerHeight / spanY)));
  return {
    k,
    x: centerX - ((minX + maxX) / 2) * k,
    y: centerY - ((minY + maxY) / 2) * k,
  };
}

/** The distance from `p` to the segment `a`–`b`. */
export function segmentDistance(p: Point, a: Point, b: Point): number {
  const dx = b.x - a.x;
  const dy = b.y - a.y;
  const length = dx * dx + dy * dy;
  const t =
    length === 0 ? 0 : Math.max(0, Math.min(1, ((p.x - a.x) * dx + (p.y - a.y) * dy) / length));
  return Math.hypot(p.x - (a.x + t * dx), p.y - (a.y + t * dy));
}

/** Screen pixels around a vertex, and beside a link, that still hit it. */
const VERTEX_SLOP = 4;
const LINK_SLOP = 5;

/**
 * What is at a screen point: the topmost vertex (the last drawn), else the nearest link within
 * reach, else nothing. Works in world coordinates (one conversion of the pointer) and rejects
 * links by their bounding box before measuring, so pointer moves over a large graph allocate
 * nothing per vertex or link.
 */
export function hitTest(
  scene: Scene,
  positions: ReadonlyMap<string, Point>,
  camera: Camera,
  at: Point,
): { kind: "vertex" | "link"; id: string } | undefined {
  const k = camera.k > 0 ? camera.k : 1;
  const wx = (at.x - camera.x) / k;
  const wy = (at.y - camera.y) / k;
  const vertexSlop = VERTEX_SLOP / k;
  const minRadius = 6 / k;
  for (let i = scene.vertices.length - 1; i >= 0; i--) {
    const vertex = scene.vertices[i];
    const position = vertex && positions.get(vertex.id);
    if (!vertex || !position) continue;
    const dx = wx - position.x;
    const dy = wy - position.y;
    const reach = Math.max(vertex.radius, minRadius) + vertexSlop;
    if (dx * dx + dy * dy <= reach * reach) return { kind: "vertex", id: vertex.id };
  }
  const linkSlop = LINK_SLOP / k;
  let best: { id: string; distance: number } | undefined;
  for (const link of scene.links) {
    if (!link.edge) continue;
    const a = positions.get(link.source);
    const b = positions.get(link.target);
    if (!a || !b) continue;
    if (
      wx < Math.min(a.x, b.x) - linkSlop ||
      wx > Math.max(a.x, b.x) + linkSlop ||
      wy < Math.min(a.y, b.y) - linkSlop ||
      wy > Math.max(a.y, b.y) + linkSlop
    ) {
      continue;
    }
    const dx = b.x - a.x;
    const dy = b.y - a.y;
    const length = dx * dx + dy * dy;
    const t =
      length === 0 ? 0 : Math.max(0, Math.min(1, ((wx - a.x) * dx + (wy - a.y) * dy) / length));
    const distance = Math.hypot(wx - (a.x + t * dx), wy - (a.y + t * dy));
    if (distance <= linkSlop && (!best || distance < best.distance))
      best = { id: link.id, distance };
  }
  return best && { kind: "link", id: best.id };
}

/** The link's traffic, both ways, in bits per second. */
export function throughput(edge: TopoEdge | null): number {
  const traffic = edge?.traffic;
  return (traffic?.down_bps ?? 0) + (traffic?.up_bps ?? 0);
}

/** A link's width in screen pixels: 1.5 idle, growing with the log of its traffic up to 9. */
export function linkWidth(edge: TopoEdge | null): number {
  const bps = throughput(edge);
  if (bps <= 0) return 1.5;
  return Math.min(9, 1.5 + 1.6 * Math.log10(1 + bps / 50_000));
}

/**
 * Flow particles on one direction of a link: more and faster with more traffic (from 1 kb/s),
 * `speed` in screen pixels per second.
 */
export function flowOf(
  bps: number | null | undefined,
): { count: number; speed: number } | undefined {
  if (!bps || bps < 1_000) return undefined;
  const scale = Math.log10(bps / 1_000);
  return { count: Math.min(6, 1 + Math.floor(scale)), speed: 28 + 16 * scale };
}

/** Where along a link (0–1) particle `i` of `count` is at `seconds`, `speed` links per second. */
export function particleAt(seconds: number, speed: number, i: number, count: number): number {
  const t = (seconds * speed + i / count) % 1;
  return t < 0 ? t + 1 : t;
}

/**
 * Moves each shown position `ease` of the way to its target (snapping when within 0.05); true
 * while any still moves.
 */
export function easePositions(
  shown: ReadonlyMap<string, Point>,
  targets: ReadonlyMap<string, Point>,
  ease: number,
): boolean {
  let moving = false;
  for (const [id, target] of targets) {
    const at = shown.get(id);
    if (!at) continue;
    const dx = target.x - at.x;
    const dy = target.y - at.y;
    if (Math.abs(dx) < 0.05 && Math.abs(dy) < 0.05) {
      at.x = target.x;
      at.y = target.y;
      continue;
    }
    at.x += dx * ease;
    at.y += dy * ease;
    moving = true;
  }
  return moving;
}

/** The camera `ease` of the way to `fit`, and whether that still moves it visibly. */
export function easeCamera(
  camera: Camera,
  fit: Camera,
  ease: number,
): { camera: Camera; moving: boolean } {
  const step = (from: number, to: number) => from + (to - from) * ease;
  const next = { x: step(camera.x, fit.x), y: step(camera.y, fit.y), k: step(camera.k, fit.k) };
  const moving =
    Math.abs(next.x - camera.x) + Math.abs(next.y - camera.y) > 0.1 ||
    Math.abs(next.k - camera.k) > 0.0005;
  return { camera: next, moving };
}
