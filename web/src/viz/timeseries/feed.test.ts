import { createRoot, createSignal, flush } from "solid-js";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { MetricsResponse } from "../../api/gen/MetricsResponse";
import type { SeriesInfo } from "../../api/gen/SeriesInfo";
import { api } from "../../lib/api";
import { createMetricsFeed, createSeriesListing, EMPTY_READ_MS } from "./feed";

/** A site answer: download with these points' times. */
function answer(at: number[]): MetricsResponse {
  return {
    entity: "site",
    from: 0,
    to: 1,
    resolution: "minute",
    series: [
      {
        metric: "down_bps",
        unit: "bits_per_second",
        at,
        avg: at.map(() => 1),
        min: null,
        max: null,
      },
    ],
  } as MetricsResponse;
}

describe("createMetricsFeed", () => {
  beforeEach(() => vi.useFakeTimers());
  afterEach(() => {
    vi.useRealTimers();
    vi.restoreAllMocks();
  });

  it("reads an empty answer again within a window, then at the range's pace", async () => {
    const get = vi
      .spyOn(api.metrics, "get")
      .mockResolvedValueOnce(answer([]))
      .mockResolvedValue(answer([1_000]));
    const dispose = createRoot((dispose) => {
      createMetricsFeed(() => ({
        queries: [{ entity: "site", metrics: ["down_bps"] }],
        range: { preset: "24h" },
        width: 600,
      }));
      return dispose;
    });
    flush();
    await vi.advanceTimersByTimeAsync(0);
    expect(get).toHaveBeenCalledTimes(1);

    // Nothing stored yet: read again after a window, not the 24 h range's minute.
    await vi.advanceTimersByTimeAsync(EMPTY_READ_MS);
    expect(get).toHaveBeenCalledTimes(2);

    // Points now: back to a minute.
    await vi.advanceTimersByTimeAsync(EMPTY_READ_MS);
    expect(get).toHaveBeenCalledTimes(2);
    await vi.advanceTimersByTimeAsync(60_000 - EMPTY_READ_MS);
    expect(get).toHaveBeenCalledTimes(3);
    dispose();
  });
});

describe("createSeriesListing", () => {
  afterEach(() => {
    vi.useRealTimers();
    vi.restoreAllMocks();
  });

  it("keeps one read in flight and ignores an answer for a previous under", async () => {
    const pending = new Map<string | undefined, (value: SeriesInfo[]) => void>();
    const signals: (AbortSignal | undefined)[] = [];
    vi.spyOn(api.metrics, "series").mockImplementation((under, signal) => {
      signals.push(signal);
      return new Promise<SeriesInfo[]>((resolve) => pending.set(under, resolve));
    });
    const [under, setUnder] = createSignal<string | undefined>(undefined);
    let listing!: () => SeriesInfo[] | undefined;
    const dispose = createRoot((dispose) => {
      listing = createSeriesListing(under);
      return dispose;
    });
    flush();
    expect(signals).toHaveLength(1);

    // A visibility change while the read is still pending does not start a second one.
    document.dispatchEvent(new Event("visibilitychange"));
    expect(signals).toHaveLength(1);

    setUnder("node:1");
    flush();
    expect(signals).toHaveLength(2);
    expect(signals[0]?.aborted).toBe(true);

    const newer: SeriesInfo[] = [{ entity: "node:1", metrics: ["cpu"] }];
    pending.get("node:1")?.(newer);
    await Promise.resolve();
    await Promise.resolve();
    expect(listing()).toEqual(newer);

    // The previous under's late answer must not replace the newer listing.
    pending.get(undefined)?.([{ entity: "site", metrics: ["down_bps"] }]);
    await Promise.resolve();
    await Promise.resolve();
    expect(listing()).toEqual(newer);
    dispose();
  });
});
