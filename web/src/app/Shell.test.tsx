import { memoryHistory } from "@solidjs/router";
import { render, screen, waitFor, within } from "@solidjs/testing-library";
import { QueryClient, QueryClientProvider } from "@tanstack/solid-query";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import { controllerUpdate } from "../test/controller";
import { openTestSocket, SignedInProviders } from "../test/providers";
import { createAppRouter } from "./routes";
import { Shell } from "./Shell";

function stubShellApi() {
  vi.stubGlobal(
    "fetch",
    vi.fn(async (url: string) =>
      url === "/api/v1/firmware"
        ? Response.json({ nodes: [], error: null })
        : url === "/api/v1/controller/update"
          ? Response.json(controllerUpdate())
          : Response.json({ status: "ok", version: "1.0.0", commit: "x", built_at: "y" }),
    ),
  );
}

describe("Shell", () => {
  it("opens the navigation drawer and closes it after navigating", async () => {
    stubShellApi();
    const user = userEvent.setup();
    const history = memoryHistory("/updates");
    const Router = createAppRouter(history);
    const { socket } = openTestSocket();
    render(() => (
      <QueryClientProvider client={new QueryClient()}>
        <SignedInProviders socket={socket}>
          <Router>{(props) => <Shell>{props.children}</Shell>}</Router>
        </SignedInProviders>
      </QueryClientProvider>
    ));

    // The Updates page loads lazily: the shell shows once it has.
    await user.click(
      await screen.findByRole("button", { name: "Open navigation" }, { timeout: 10_000 }),
    );
    const drawer = await screen.findByRole("dialog");
    expect(drawer).toHaveAttribute("aria-modal", "true");
    await user.click(within(drawer).getByRole("link", { name: "Clients" }));

    await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
    expect(history.get()).toBe("/clients");
    expect(document.querySelector("header")).toHaveTextContent("Clients");
  });

  it("opens the command palette with the shortcut and navigates from it", async () => {
    stubShellApi();
    const user = userEvent.setup();
    const history = memoryHistory("/updates");
    const Router = createAppRouter(history);
    const { socket } = openTestSocket();
    render(() => (
      <QueryClientProvider client={new QueryClient()}>
        <SignedInProviders socket={socket}>
          <Router>{(props) => <Shell>{props.children}</Shell>}</Router>
        </SignedInProviders>
      </QueryClientProvider>
    ));

    await screen.findByRole("button", { name: "Open navigation" }, { timeout: 10_000 });
    await user.keyboard("{Control>}k{/Control}");
    const input = await screen.findByRole("combobox", { name: "Command palette" });
    await user.type(input, "clients{Enter}");
    await waitFor(() => expect(history.get()).toBe("/clients"));
    expect(screen.queryByRole("combobox")).not.toBeInTheDocument();
    await waitFor(() => expect(screen.getByRole("main")).toHaveFocus());
  });

  it("focuses the page and announces its title on first render", async () => {
    stubShellApi();
    const Router = createAppRouter(memoryHistory("/updates"));
    const { socket } = openTestSocket();
    render(() => (
      <QueryClientProvider client={new QueryClient()}>
        <SignedInProviders socket={socket}>
          <Router>{(props) => <Shell>{props.children}</Shell>}</Router>
        </SignedInProviders>
      </QueryClientProvider>
    ));
    await screen.findByRole("button", { name: "Open navigation" }, { timeout: 10_000 });
    await waitFor(() => expect(screen.getByRole("main")).toHaveFocus());
    const announcement = document.querySelector('[role="status"].sr-only');
    expect(announcement).toHaveTextContent("Updates");
  });

  it("moves focus to the page after navigating, and offers a skip link", async () => {
    stubShellApi();
    const user = userEvent.setup();
    const history = memoryHistory("/updates");
    const Router = createAppRouter(history);
    const { socket } = openTestSocket();
    render(() => (
      <QueryClientProvider client={new QueryClient()}>
        <SignedInProviders socket={socket}>
          <Router>{(props) => <Shell>{props.children}</Shell>}</Router>
        </SignedInProviders>
      </QueryClientProvider>
    ));
    const skip = await screen.findByRole("link", { name: "Skip to content" });
    expect(skip).toHaveAttribute("href", "#main");
    expect(await screen.findByRole("button", { name: "Open navigation" })).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Open navigation" }));
    const drawer = await screen.findByRole("dialog");
    await user.click(within(drawer).getByRole("link", { name: "Clients" }));
    await waitFor(() => expect(history.get()).toBe("/clients"));
    await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
    await waitFor(() => expect(screen.getByRole("main")).toHaveFocus());
    expect(screen.getByRole("main")).toHaveAttribute("id", "main");
    expect(screen.getByRole("button", { name: "Open navigation" })).not.toHaveFocus();
  });

  it("returns focus to the menu button when the drawer closes without navigating", async () => {
    stubShellApi();
    const user = userEvent.setup();
    const Router = createAppRouter(memoryHistory("/updates"));
    const { socket } = openTestSocket();
    render(() => (
      <QueryClientProvider client={new QueryClient()}>
        <SignedInProviders socket={socket}>
          <Router>{(props) => <Shell>{props.children}</Shell>}</Router>
        </SignedInProviders>
      </QueryClientProvider>
    ));
    const opener = await screen.findByRole("button", { name: "Open navigation" });
    await user.click(opener);
    await screen.findByRole("dialog");
    await user.keyboard("{Escape}");
    await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
    await waitFor(() => expect(opener).toHaveFocus());
  });

  it("shows a live reconnect banner, and not the palette from inside a dialog", async () => {
    stubShellApi();
    const user = userEvent.setup();
    const Router = createAppRouter(memoryHistory("/updates"));
    const { socket, ws } = openTestSocket();
    render(() => (
      <QueryClientProvider client={new QueryClient()}>
        <SignedInProviders socket={socket}>
          <Router>{(props) => <Shell>{props.children}</Shell>}</Router>
        </SignedInProviders>
      </QueryClientProvider>
    ));
    await screen.findByRole("button", { name: "Open navigation" });

    const dialog = document.createElement("div");
    dialog.setAttribute("role", "dialog");
    const input = document.createElement("input");
    dialog.append(input);
    document.body.append(dialog);
    input.focus();
    await user.keyboard("{Control>}k{/Control}");
    expect(screen.queryByRole("combobox")).not.toBeInTheDocument();
    dialog.remove();

    ws.drop();
    expect(await screen.findByText("Live updates paused. Reconnecting…")).toBeInTheDocument();
    socket.close();
  });
});
