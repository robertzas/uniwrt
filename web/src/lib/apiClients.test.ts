import { afterEach, describe, expect, it, vi } from "vitest";
import { api, eventParams } from "./api";

afterEach(() => vi.unstubAllGlobals());

describe("API clients", () => {
  it("asks for job history and RF scans with the before cursor", async () => {
    const fetch = vi.fn(async (_url: string, _init?: RequestInit) => Response.json([]));
    vi.stubGlobal("fetch", fetch);
    await api.jobs.list(25);
    await api.jobs.get(7);
    await api.rf.scans({ node: 1, radio: "radio1", before: 7, limit: 10 });

    expect(fetch.mock.calls[0]?.[0]).toBe("/api/v1/jobs?limit=25");
    expect(fetch.mock.calls[1]?.[0]).toBe("/api/v1/jobs/7");
    const scanUrl = String(fetch.mock.calls[2]?.[0]);
    expect(scanUrl).toBe("/api/v1/rf/scans?node=1&radio=radio1&before=7&limit=10");
  });

  it("puts event kinds in the event query", () => {
    const params = eventParams({
      categories: ["wifi"],
      kinds: ["client_steered", "wan_down"],
      min: "warning",
      nodes: [2],
      clients: [],
      from: 100,
      to: null,
    });
    expect(params.get("kinds")).toBe("client_steered,wan_down");
    expect(params.get("nodes")).toBe("2");
    expect(params.get("categories")).toBe("wifi");
  });
});
