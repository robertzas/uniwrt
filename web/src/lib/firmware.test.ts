import { createRoot, createSignal, flush } from "solid-js";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { FirmwareOffer } from "../api/gen/FirmwareOffer";
import type { FirmwareUpload } from "../api/gen/FirmwareUpload";
import type { GitHubRelease } from "../api/gen/GitHubRelease";
import type { ImageBuild } from "../api/gen/ImageBuild";
import type { NodeFirmware } from "../api/gen/NodeFirmware";
import type { NodeSummary } from "../api/gen/NodeSummary";
import {
  choiceKey,
  defaultOffer,
  FOLLOW_MS,
  firmwareRows,
  firmwareState,
  followBuild,
  inferredRelease,
  installBody,
  openwrtSource,
  planBody,
  preparable,
  releaseSupported,
  tightTmp,
} from "./firmware";
import * as strings from "./strings";

const offer = (release: string, kind: "update" | "branch", profile: string | null = "p") =>
  ({ release, kind, notes: "", profile, image_bytes: 10e6 }) satisfies FirmwareOffer;

const node = (id: number, version = "24.10.7", offers: FirmwareOffer[] = []): NodeFirmware => ({
  node: id,
  distribution: "OpenWrt",
  version,
  revision: "r1",
  target: "mediatek/filogic",
  board: "glinet,gl-mt3000",
  offers,
  note: null,
  uploads: [],
  source: { kind: "site" },
  repo: null,
  releases: [],
});

const release = (tag: string): GitHubRelease => ({
  tag,
  name: tag,
  prerelease: false,
  published_at: null,
  notes: "",
  images: [],
});

const upload = (sha256: string): FirmwareUpload => ({
  sha256,
  name: `${sha256}.bin`,
  size_bytes: 1,
  uploaded_at: 0,
  target: "mediatek/filogic",
  boards: ["glinet,gl-mt3000"],
  distribution: null,
  version: null,
  revision: null,
});

describe("firmwareState", () => {
  it("tells up to date, available and unknown apart", () => {
    expect(firmwareState(node(1, "25.12.6"), false)).toBe("current");
    expect(firmwareState(node(1, "24.10.7", [offer("24.10.8", "update")]), false)).toBe(
      "available",
    );
    expect(firmwareState(node(1, "24.10.7", [offer("25.12.6", "branch", null)]), false)).toBe(
      "current",
    );
    expect(firmwareState({ ...node(1), note: "a snapshot" }, false)).toBe("unknown");
    expect(firmwareState(node(1, ""), false)).toBe("unknown");
    expect(firmwareState(node(1, "25.12.6"), true)).toBe("unknown");
  });

  it("lists a GitHub repo's releases whatever ASU says", () => {
    const github = { ...node(1), repo: "owner/images", releases: [release("v2")] };
    expect(firmwareState(github, true)).toBe("listed");
    expect(firmwareState({ ...github, releases: [], note: "no image" }, false)).toBe("unknown");
  });
});

describe("the catalog's summary", () => {
  it("claims up to date only when every device is", () => {
    const summary = strings.firmware.summary;
    expect(summary(3, 0)).toBe("All 3 devices are up to date");
    expect(summary(3, 1, 0, 1)).toBe("1 of 3 devices can upgrade");
    expect(summary(3, 1, 1)).toBe(
      "1 of 3 devices can upgrade · 1 device with GitHub releases to choose from",
    );
    expect(summary(3, 0, 0, 3)).toBe("No upgrade known for 3 devices: see why below");
  });
});

describe("firmwareRows", () => {
  it("puts the gateway first, then names, and keeps buildable offers", () => {
    const nodes = [
      { id: 1, name: "Office", role: "ap" },
      { id: 2, name: "Gateway", role: "gateway" },
      { id: 3, name: "Attic", role: "ap" },
      { id: 4, name: "Shed", role: "ap" },
    ] as NodeSummary[];
    const rows = firmwareRows(
      {
        nodes: [
          node(1, "24.10.7", [offer("25.12.6", "branch", null), offer("24.10.8", "update")]),
          node(2),
          { ...node(3), uploads: ["b", "gone"] },
          { ...node(4), repo: "owner/images", releases: [release("v2")] },
        ],
        uploads: [upload("a"), upload("b")],
        error: null,
        sources: { repo: "owner/images", prereleases: false, token: false },
      },
      nodes,
    );
    expect(rows.map((row) => row.node?.name)).toEqual(["Gateway", "Attic", "Office", "Shed"]);
    expect(rows[2]?.buildable.map((o) => o.release)).toEqual(["24.10.8"]);
    // An upload the catalog doesn't list is left out.
    expect(rows[1]?.uploads.map((u) => u.sha256)).toEqual(["b"]);
    expect(rows.map(preparable)).toEqual([false, true, true, true]);
    expect(rows[3]?.state).toBe("listed");
  });
});

describe("installBody", () => {
  it("installs ASU's image once built, the others as planned", () => {
    const release = { kind: "release" as const, release: "25.12.6" };
    const build = (state: ImageBuild["state"]): ImageBuild => ({
      hash: "0123",
      state,
      queue_position: null,
      step: null,
      error: null,
      images: [],
      release: null,
    });
    expect(installBody(release, false, undefined)).toBeUndefined();
    expect(installBody(release, false, build("building"))).toBeUndefined();
    expect(installBody(release, false, build("done"))).toEqual({
      source: "asu",
      release: "25.12.6",
      build: "0123",
    });
    expect(installBody(release, true, undefined)).toEqual({
      source: "official",
      release: "25.12.6",
    });
    expect(installBody({ kind: "upload", sha256: "ab" }, false, undefined)).toEqual({
      source: "upload",
      sha256: "ab",
    });
    expect(installBody({ kind: "github", tag: "v2" }, false, undefined)).toEqual({
      source: "github",
      release: "v2",
    });
  });
});

describe("planBody", () => {
  it("names the source", () => {
    const release = { kind: "release", release: "25.12.6" } as const;
    expect(planBody(release, false)).toEqual({ source: "asu", release: "25.12.6" });
    expect(planBody(release, true)).toEqual({ source: "official", release: "25.12.6" });
    expect(planBody({ kind: "upload", sha256: "ab" }, true)).toEqual({
      source: "upload",
      sha256: "ab",
    });
    expect(planBody({ kind: "github", tag: "v2" }, true)).toEqual({
      source: "github",
      release: "v2",
    });
    expect(choiceKey({ kind: "github", tag: "v2" })).toBe("github:v2");
  });

  it("starts an OpenWrt release from the node's source", () => {
    expect(openwrtSource({ kind: "official" })).toBe("official");
    expect(openwrtSource({ kind: "site" })).toBe("asu");
    expect(openwrtSource({ kind: "github", repo: "a/b" })).toBe("asu");
  });
});

describe("defaultOffer", () => {
  it("prefers the update within the branch", () => {
    expect(defaultOffer([offer("25.12.6", "branch"), offer("24.10.8", "update")])?.release).toBe(
      "24.10.8",
    );
    expect(defaultOffer([offer("25.12.6", "branch")])?.release).toBe("25.12.6");
    expect(defaultOffer([])).toBeUndefined();
  });
});

describe("tightTmp", () => {
  it("wants a third more than the image and a margin free", () => {
    const mb = 1024 * 1024;
    const asu = "asu" as const;
    expect(tightTmp({ image_bytes: 10 * mb, tmp_free_bytes: 200 * mb, source: asu })).toBe(false);
    expect(tightTmp({ image_bytes: 10 * mb, tmp_free_bytes: 25 * mb, source: asu })).toBe(true);
    expect(tightTmp({ image_bytes: null, tmp_free_bytes: 1, source: asu })).toBe(false);
    // An official image's size is exact.
    expect(tightTmp({ image_bytes: 10 * mb, tmp_free_bytes: 27 * mb, source: "official" })).toBe(
      false,
    );
  });
});

describe("inferredRelease", () => {
  it("takes a kernel for the newest release whose default it is at least", () => {
    expect(inferredRelease("6.6.93")).toBe("24.10");
    expect(inferredRelease("6.12.40")).toBe("25.12");
    expect(inferredRelease("6.18.1")).toBe("25.12");
    expect(inferredRelease("6.1.120")).toBe("23.05");
    expect(inferredRelease("4.9.0")).toBeUndefined();
    expect(inferredRelease("")).toBeUndefined();
  });
});

describe("followBuild", () => {
  const setHidden = (hidden: boolean) =>
    Object.defineProperty(document, "hidden", { configurable: true, value: hidden });

  beforeEach(() => {
    vi.useFakeTimers();
    setHidden(false);
  });
  afterEach(() => {
    setHidden(false);
    vi.useRealTimers();
    vi.restoreAllMocks();
  });

  const build = (state: ImageBuild["state"], hash = "h"): ImageBuild => ({
    hash,
    state,
    queue_position: null,
    step: null,
    error: null,
    images: [],
    release: null,
  });

  it("keeps one read in flight across a visibility wake and ignores a late answer", async () => {
    const [current, setCurrent] = createSignal<ImageBuild | undefined>(build("building"));
    const resolvers: ((value: ImageBuild) => void)[] = [];
    const fetch = vi.fn(
      (_hash: string, _signal: AbortSignal) =>
        new Promise<ImageBuild>((resolve) => resolvers.push(resolve)),
    );
    const onBuild = vi.fn();
    const onError = vi.fn();
    const dispose = createRoot((stop) => {
      followBuild({
        build: () => current(),
        active: () => true,
        fetch,
        onBuild,
        onError: (text) => {
          onError(text);
          if (text === undefined) setCurrent(undefined);
        },
      });
      return stop;
    });
    flush();
    await vi.advanceTimersByTimeAsync(FOLLOW_MS);
    expect(fetch).toHaveBeenCalledTimes(1);

    // Becoming visible runs the poll at once; the in-flight read must not be doubled.
    setHidden(true);
    document.dispatchEvent(new Event("visibilitychange"));
    setHidden(false);
    document.dispatchEvent(new Event("visibilitychange"));
    expect(fetch).toHaveBeenCalledTimes(1);
    await vi.advanceTimersByTimeAsync(FOLLOW_MS);
    expect(fetch).toHaveBeenCalledTimes(1);

    const done = build("done");
    resolvers[0]?.(done);
    await Promise.resolve();
    await Promise.resolve();
    expect(onBuild).toHaveBeenCalledWith(done);
    setCurrent(undefined);
    await vi.advanceTimersByTimeAsync(FOLLOW_MS);
    expect(fetch).toHaveBeenCalledTimes(1);

    // A new build starts the poll again; unmount ignores its answer when it lands late.
    setCurrent(build("queued", "h2"));
    flush();
    await vi.advanceTimersByTimeAsync(FOLLOW_MS);
    expect(fetch).toHaveBeenCalledTimes(2);
    dispose();
    resolvers[1]?.(build("done", "h2"));
    await Promise.resolve();
    await Promise.resolve();
    expect(onBuild).toHaveBeenCalledTimes(1);
  });
});

describe("releaseSupported", () => {
  it("takes OpenWrt from 24.10 and snapshots, as adoption's check does", () => {
    expect(releaseSupported("OpenWrt", "24.10.8")).toBe(true);
    expect(releaseSupported("OpenWrt", "25.12.0-rc1")).toBe(true);
    expect(releaseSupported("OpenWrt", "24.10-SNAPSHOT")).toBe(true);
    expect(releaseSupported("OpenWrt", "SNAPSHOT")).toBe(true);
    expect(releaseSupported("OpenWrt", "23.05.5")).toBe(false);
    expect(releaseSupported("OpenWrt", "")).toBe(false);
    expect(releaseSupported("ImmortalWrt", "24.10.0")).toBe(false);
  });
});
