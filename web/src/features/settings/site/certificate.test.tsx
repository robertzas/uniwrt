import { render, screen, within } from "@solidjs/testing-library";
import { QueryClient, QueryClientProvider } from "@tanstack/solid-query";
import userEvent from "@testing-library/user-event";
import { Loading } from "solid-js";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { TlsInfo } from "../../../api/gen/TlsInfo";
import { Toaster } from "../../../ui/Toast";
import { CertificateCard } from "./CertificateCard";

const info: TlsInfo = {
  ca_name: "uniwrt local CA 1a2b",
  ca_sha256: "AB:CD:EF:01",
  ca_not_after: "2036-11-27T00:00:00Z",
  names: ["localhost", "uniwrt.lan", "192.168.1.10"],
  not_after: "2027-02-25T00:00:00Z",
};

beforeEach(() => {
  vi.stubGlobal(
    "fetch",
    vi.fn(async (url: string) =>
      url === "/api/v1/tls" ? Response.json(info) : new Response(null, { status: 404 }),
    ),
  );
});

describe("Settings › Site › HTTPS certificate", () => {
  it("offers the CA with its fingerprint, the names covered and the expiry", async () => {
    render(() => (
      <QueryClientProvider client={new QueryClient()}>
        <Loading>
          <CertificateCard />
          <Toaster />
        </Loading>
      </QueryClientProvider>
    ));
    const card = await screen.findByRole("region", { name: "HTTPS certificate" });
    expect(await within(card).findByText("AB:CD:EF:01")).toBeVisible();
    expect(card).toHaveTextContent("uniwrt local CA 1a2b");
    for (const name of info.names) expect(within(card).getByText(name)).toBeVisible();
    expect(card).toHaveTextContent("Renewed 30 days before.");
    const download = within(card).getByRole("link", { name: "Download the CA" });
    expect(download).toHaveAttribute("href", "/api/v1/tls/ca.crt");
    expect(download).toHaveAttribute("download", "uniwrt-ca.crt");
    expect(within(card).getByRole("link", { name: "How to trust it" })).toHaveAttribute(
      "href",
      "/help/install#trust-the-controllers-certificate",
    );
    expect(within(card).getByRole("button", { name: "Copy the fingerprint" })).toBeVisible();
  });

  it("shows its inline error when the TLS info fails", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () =>
        Response.json(
          { title: "Internal Server Error", detail: "tls unavailable" },
          { status: 500, headers: { "content-type": "application/problem+json" } },
        ),
      ),
    );
    render(() => (
      <QueryClientProvider
        client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}
      >
        <Loading>
          <CertificateCard />
        </Loading>
      </QueryClientProvider>
    ));
    const card = await screen.findByRole("region", { name: "HTTPS certificate" });
    expect(await within(card).findByText("tls unavailable")).toBeVisible();
    expect(
      screen.queryByRole("heading", { name: "This page hit a problem" }),
    ).not.toBeInTheDocument();
  });

  it("reports a clipboard that is unavailable instead of claiming a copy", async () => {
    const user = userEvent.setup();
    Object.defineProperty(navigator, "clipboard", { value: undefined, configurable: true });
    render(() => (
      <QueryClientProvider client={new QueryClient()}>
        <Loading>
          <CertificateCard />
          <Toaster />
        </Loading>
      </QueryClientProvider>
    ));
    const card = await screen.findByRole("region", { name: "HTTPS certificate" });
    await user.click(await within(card).findByRole("button", { name: "Copy the fingerprint" }));
    expect(await screen.findByText("Couldn't copy to the clipboard.")).toBeVisible();
    expect(screen.queryByText("Fingerprint copied")).not.toBeInTheDocument();
    const writeText = vi.fn(async () => {});
    Object.defineProperty(navigator, "clipboard", { value: { writeText }, configurable: true });
    await user.click(within(card).getByRole("button", { name: "Copy the fingerprint" }));
    expect(await screen.findByText("Fingerprint copied")).toBeVisible();
    expect(writeText).toHaveBeenCalledWith(info.ca_sha256);
  });
});
