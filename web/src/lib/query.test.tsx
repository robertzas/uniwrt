import { render, screen, waitFor } from "@solidjs/testing-library";
import type { JSX } from "@solidjs/web";
import { QueryClient, QueryClientProvider, useQuery } from "@tanstack/solid-query";
import { describe, expect, it } from "vitest";
import { safeData } from "./query";

function FailedProbe() {
  const query = useQuery(() => ({
    queryKey: ["always-fails"],
    queryFn: async (): Promise<string> => {
      throw new Error("server failed");
    },
    retry: false,
  }));
  return (
    <div>
      <p data-testid="state">{query.isError ? "error" : "pending"}</p>
      <p data-testid="data">{safeData(query) ?? "absent"}</p>
    </div>
  );
}

function OkProbe() {
  const query = useQuery(() => ({
    queryKey: ["ok"],
    queryFn: async () => "loaded",
  }));
  return <p data-testid="data">{safeData(query) ?? "absent"}</p>;
}

function withClient(ui: () => JSX.Element) {
  return render(() => (
    <QueryClientProvider
      client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}
    >
      {ui()}
    </QueryClientProvider>
  ));
}

describe("safeData", () => {
  it("returns the data of a succeeded query", async () => {
    withClient(() => <OkProbe />);
    await waitFor(() => expect(screen.getByTestId("data")).toHaveTextContent("loaded"));
  });

  it("returns undefined for an errored query instead of throwing", async () => {
    withClient(() => <FailedProbe />);
    await waitFor(() => expect(screen.getByTestId("state")).toHaveTextContent("error"));
    expect(screen.getByTestId("data")).toHaveTextContent("absent");
  });
});
