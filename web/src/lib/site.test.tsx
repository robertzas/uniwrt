import { render, screen, waitFor } from "@solidjs/testing-library";
import { QueryClient, QueryClientProvider } from "@tanstack/solid-query";
import { describe, expect, it, vi } from "vitest";
import { openTestSocket } from "../test/providers";
import { revisionMeta, siteView } from "../test/site";
import { ApiError } from "./api";
import { createLive, LiveContext } from "./live";
import { shouldRetry } from "./query";
import { saveSite, useSite } from "./site";

function SiteProbe() {
  const site = useSite();
  return (
    <div>
      <p data-testid="state">{site.isSuccess ? "ready" : site.isError ? "error" : "loading"}</p>
      <p data-testid="revision">{site.data?.revision.id ?? "none"}</p>
    </div>
  );
}

describe("the shared site query", () => {
  it("only reads the site once the live config is ready", async () => {
    const { socket, ws } = openTestSocket();
    const live = createLive(socket);
    const fetch = vi.fn(async () => Response.json(siteView(1)));
    vi.stubGlobal("fetch", fetch);
    render(() => (
      <QueryClientProvider client={new QueryClient()}>
        <LiveContext value={live}>
          <SiteProbe />
        </LiveContext>
      </QueryClientProvider>
    ));
    expect(screen.getByTestId("state")).toHaveTextContent("loading");
    expect(fetch).not.toHaveBeenCalled();

    ws.receive({ type: "config", topic: "config", head: revisionMeta(1), applied: [] });
    await waitFor(() => expect(screen.getByTestId("state")).toHaveTextContent("ready"));
    expect(screen.getByTestId("revision")).toHaveTextContent("1");
    expect(fetch).toHaveBeenCalledTimes(1);
    socket.close();
  });

  it("keeps the previous revision while the next one loads", async () => {
    const { socket, ws } = openTestSocket();
    const live = createLive(socket);
    let resolveSecond: ((response: Response) => void) | undefined;
    const fetch = vi
      .fn()
      .mockResolvedValueOnce(Response.json(siteView(1)))
      .mockImplementationOnce(() => new Promise<Response>((resolve) => (resolveSecond = resolve)));
    vi.stubGlobal("fetch", fetch);
    render(() => (
      <QueryClientProvider client={new QueryClient()}>
        <LiveContext value={live}>
          <SiteProbe />
        </LiveContext>
      </QueryClientProvider>
    ));
    ws.receive({ type: "config", topic: "config", head: revisionMeta(1), applied: [] });
    await waitFor(() => expect(screen.getByTestId("revision")).toHaveTextContent("1"));

    ws.receive({ type: "config", topic: "config", head: revisionMeta(2), applied: [] });
    await waitFor(() => expect(fetch).toHaveBeenCalledTimes(2));
    expect(screen.getByTestId("state")).toHaveTextContent("ready");
    expect(screen.getByTestId("revision")).toHaveTextContent("1");
    resolveSecond?.(Response.json(siteView(2)));
    await waitFor(() => expect(screen.getByTestId("revision")).toHaveTextContent("2"));
    socket.close();
  });

  it("retries a 409 save once and seeds the next revision's cache", async () => {
    const { socket, ws } = openTestSocket();
    const live = createLive(socket);
    let saves = 0;
    let gets = 0;
    const fetch = vi.fn(async (url: string, init?: RequestInit) => {
      if (url === "/api/v1/site" && (init?.method ?? "GET") === "GET") {
        gets += 1;
        return Response.json(siteView(gets));
      }
      if (url === "/api/v1/site" && init?.method === "PUT") {
        saves += 1;
        if (saves === 1) {
          return Response.json(
            { title: "Conflict", detail: "A newer revision exists" },
            { status: 409, headers: { "content-type": "application/problem+json" } },
          );
        }
        const body = JSON.parse(String(init.body)) as { config: Parameters<typeof siteView>[1] };
        return Response.json(siteView(3, body.config));
      }
      return new Response(null, { status: 404 });
    });
    vi.stubGlobal("fetch", fetch);
    const client = new QueryClient();
    render(() => (
      <QueryClientProvider client={client}>
        <LiveContext value={live}>
          <SiteProbe />
        </LiveContext>
      </QueryClientProvider>
    ));
    ws.receive({ type: "config", topic: "config", head: revisionMeta(1), applied: [] });
    await waitFor(() => expect(screen.getByTestId("revision")).toHaveTextContent("1"));

    const saved = await saveSite((config) => config, "Edit the site");
    expect(saves).toBe(2);
    expect(saved.revision.id).toBe(3);
    const before = gets;
    ws.receive({ type: "config", topic: "config", head: revisionMeta(3), applied: [] });
    await waitFor(() => expect(screen.getByTestId("revision")).toHaveTextContent("3"));
    expect(gets).toBe(before);
    socket.close();
  });

  it("does not retry 4xx errors", () => {
    expect(shouldRetry(0, new ApiError(422, "Refused"))).toBe(false);
    expect(shouldRetry(0, new ApiError(409, "Stale"))).toBe(false);
    expect(shouldRetry(0, new ApiError(500, "Server"))).toBe(true);
    expect(shouldRetry(2, new TypeError("offline"))).toBe(true);
    expect(shouldRetry(3, new TypeError("offline"))).toBe(false);
  });
});
