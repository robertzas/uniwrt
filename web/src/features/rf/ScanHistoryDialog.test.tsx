import { render, screen, waitFor, within } from "@solidjs/testing-library";
import userEvent from "@testing-library/user-event";
import { createSignal } from "solid-js";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { Bss } from "../../api/gen/Bss";
import type { Scan } from "../../api/gen/Scan";
import type { ScanSummary } from "../../api/gen/ScanSummary";
import { rfView } from "../../test/rf";
import { ScanHistoryDialog } from "./ScanHistoryDialog";

function summary(id: number, radio: string): ScanSummary {
  return {
    id,
    node: 1,
    radio,
    band: "5g",
    at: Date.now() - 3_600_000,
    trigger: "scheduled",
    duration_ms: 4_800,
    networks: 1,
  };
}

function bss(ssid: string): Bss {
  const sample = rfView().report.bands[1]?.networks[0]?.bss;
  if (!sample) throw new Error("no fixture BSS");
  return { ...sample, ssid };
}

function detail(id: number, ssid: string): Scan {
  return {
    id,
    node: 1,
    radio: id === 7 ? "radio1" : "radio2",
    band: "5g",
    at: Date.now() - 3_600_000,
    trigger: "scheduled",
    duration_ms: 4_800,
    bsss: [bss(ssid)],
    channels: [],
  };
}

afterEach(() => {
  vi.unstubAllGlobals();
});

describe("the scan history dialog", () => {
  it("ignores an out-of-order detail and aborts the previous request", async () => {
    const pending = new Map<number, (response: Response) => void>();
    const signals = new Map<number, AbortSignal | undefined>();
    vi.stubGlobal(
      "fetch",
      vi.fn((url: string, init?: RequestInit) => {
        if (url.startsWith("/api/v1/rf/scans?")) {
          return Promise.resolve(Response.json([summary(7, "radio1"), summary(8, "radio2")]));
        }
        const id = Number(url.split("/").pop());
        signals.set(id, init?.signal ?? undefined);
        return new Promise<Response>((resolve) => pending.set(id, resolve));
      }),
    );
    const user = userEvent.setup();
    render(() => <ScanHistoryDialog open onOpenChange={() => {}} nodeName={() => "Gateway"} />);
    await user.click(await screen.findByRole("button", { name: /Gateway · radio1/ }));
    expect(await screen.findByText("Reading the scan…")).toBeVisible();
    await user.click(await screen.findByRole("button", { name: /Gateway · radio2/ }));
    expect(signals.get(8)).toBeDefined();
    expect(signals.get(7)?.aborted).toBe(true);

    pending.get(8)?.(Response.json(detail(8, "Fast")));
    expect(await screen.findByText("Fast")).toBeVisible();
    pending.get(7)?.(Response.json(detail(7, "Stale")));
    await Promise.resolve();
    expect(screen.queryByText("Stale")).toBeNull();
    expect(screen.getByText("Fast")).toBeVisible();
  });

  it("aborts the scan list on unmount and a pending detail when the dialog closes", async () => {
    const signals: (AbortSignal | undefined)[] = [];
    vi.stubGlobal(
      "fetch",
      vi.fn((url: string, init?: RequestInit) => {
        signals.push(init?.signal ?? undefined);
        if (url.startsWith("/api/v1/rf/scans?")) {
          return Promise.resolve(Response.json([summary(7, "radio1")]));
        }
        return new Promise<Response>(() => {});
      }),
    );
    const user = userEvent.setup();
    const [open, setOpen] = createSignal(true);
    const { unmount } = render(() => (
      <ScanHistoryDialog open={open()} onOpenChange={setOpen} nodeName={() => "Gateway"} />
    ));
    await user.click(await screen.findByRole("button", { name: /Gateway · radio1/ }));
    await waitFor(() => expect(signals).toHaveLength(2));
    expect(signals[1]?.aborted).toBe(false);
    const dialog = screen.getByRole("dialog");
    const close = within(dialog).getAllByRole("button", { name: "Close" }).at(-1);
    if (!close) throw new Error("no close button");
    await user.click(close);
    await waitFor(() => expect(signals[1]?.aborted).toBe(true));
    unmount();

    vi.stubGlobal(
      "fetch",
      vi.fn(() => new Promise<Response>(() => {})),
    );
    const pending = render(() => (
      <ScanHistoryDialog open onOpenChange={() => {}} nodeName={() => "Gateway"} />
    ));
    await waitFor(() =>
      expect(vi.mocked(globalThis.fetch).mock.calls[0]?.[1]?.signal).toBeDefined(),
    );
    const request = vi.mocked(globalThis.fetch).mock.calls[0]?.[1]?.signal as AbortSignal;
    expect(request.aborted).toBe(false);
    pending.unmount();
    expect(request.aborted).toBe(true);
  });

  it("shows a failed detail without leaving the loading line", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn((url: string) => {
        if (url.startsWith("/api/v1/rf/scans?")) {
          return Promise.resolve(Response.json([summary(7, "radio1")]));
        }
        return Promise.reject(new Error("scan detail failed"));
      }),
    );
    const user = userEvent.setup();
    render(() => <ScanHistoryDialog open onOpenChange={() => {}} nodeName={() => "Gateway"} />);
    await user.click(await screen.findByRole("button", { name: /Gateway · radio1/ }));
    expect(await screen.findByText("scan detail failed")).toBeVisible();
    expect(screen.queryByText("Reading the scan…")).toBeNull();
  });
});
