import { createRoot, createSignal, flush } from "solid-js";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { LogHistogram } from "../../api/gen/LogHistogram";
import { api } from "../../lib/api";
import { createHistogramFeed } from "./histogram";
import { EMPTY_FILTER, type LogQuery } from "./query";

afterEach(() => vi.restoreAllMocks());

describe("the histogram feed", () => {
  it("keeps one read in flight and ignores an answer for a changed query", async () => {
    const resolvers: ((value: LogHistogram) => void)[] = [];
    const signals: (AbortSignal | undefined)[] = [];
    vi.spyOn(api.logs, "histogram").mockImplementation((_filter, _buckets, signal) => {
      signals.push(signal);
      return new Promise<LogHistogram>((resolve) => resolvers.push(resolve));
    });
    const [query, setQuery] = createSignal<LogQuery>({
      filter: EMPTY_FILTER,
      range: { preset: "1h" },
    });
    let feed!: ReturnType<typeof createHistogramFeed>;
    const dispose = createRoot((stop) => {
      feed = createHistogramFeed(query, () => 60);
      return stop;
    });
    flush();
    expect(signals).toHaveLength(1);

    document.dispatchEvent(new Event("visibilitychange"));
    expect(signals).toHaveLength(1);

    setQuery({ filter: EMPTY_FILTER, range: { preset: "24h" } });
    flush();
    expect(signals).toHaveLength(2);
    expect(signals[0]?.aborted).toBe(true);

    const newer: LogHistogram = { from: 0, to: 2, step_ms: 1, buckets: [] };
    resolvers[1]?.(newer);
    await Promise.resolve();
    await Promise.resolve();
    expect(feed.data()).toEqual(newer);

    // The previous query's late answer must not replace the newer histogram.
    resolvers[0]?.({ from: 0, to: 1, step_ms: 1, buckets: [] });
    await Promise.resolve();
    await Promise.resolve();
    expect(feed.data()).toEqual(newer);
    dispose();
  });
});
