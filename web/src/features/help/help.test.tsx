import { memoryHistory } from "@solidjs/router";
import { render, screen, waitFor, within } from "@solidjs/testing-library";
import { QueryClient, QueryClientProvider } from "@tanstack/solid-query";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import { createAppRouter } from "../../app/routes";
import { Shell } from "../../app/Shell";
import { controllerUpdate } from "../../test/controller";
import { openTestSocket, SignedInProviders } from "../../test/providers";

function renderAt(path: string) {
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
  const history = memoryHistory(path);
  const Router = createAppRouter(history);
  const { socket } = openTestSocket();
  render(() => (
    <QueryClientProvider client={new QueryClient()}>
      <SignedInProviders socket={socket}>
        <Router>{(props) => <Shell>{props.children}</Shell>}</Router>
      </SignedInProviders>
    </QueryClientProvider>
  ));
  return history;
}

describe("in-app help", () => {
  it("opens beside the page at its section, follows links, goes back and closes", async () => {
    const user = userEvent.setup();
    renderAt("/updates");
    const button = await screen.findByRole("button", { name: "Help" }, { timeout: 10_000 });
    expect(button).toHaveAttribute("aria-expanded", "false");

    await user.click(button);
    const panel = await screen.findByRole("complementary", { name: "Help" });
    expect(button).toHaveAttribute("aria-expanded", "true");
    const chapter = await within(panel).findByRole("heading", { level: 1, name: "Updates" });
    expect(chapter).toBeInTheDocument();
    expect(within(panel).getAllByRole("heading")[0]).toBe(chapter);
    expect(await within(panel).findByRole("heading", { name: "Controller" })).toBeInTheDocument();
    expect(within(panel).getByText("Updates", { selector: "p" })).toBeInTheDocument();
    expect(within(panel).queryByRole("button", { name: "Back" })).not.toBeInTheDocument();

    // A link to another chapter stays in the panel; Back returns.
    const link = within(panel)
      .getAllByRole("link")
      .find((a) => /^\/help\/(?!updates)/.test(a.getAttribute("href") ?? ""));
    if (!link) throw new Error("the Updates chapter links to another chapter");
    await user.click(link);
    await within(panel).findByRole("button", { name: "Back" });
    expect(within(panel).queryByText("Updates", { selector: "p" })).toBeNull();
    // Focus moves into the new chapter and its title is announced.
    await waitFor(() => {
      expect(panel).toContainElement(document.activeElement as HTMLElement);
      expect(document.activeElement?.tagName).toMatch(/^H[1-6]$/);
      expect(within(panel).getByRole("status")).not.toBeEmptyDOMElement();
    });
    await user.click(within(panel).getByRole("button", { name: "Back" }));
    expect(await within(panel).findByRole("heading", { name: "Controller" })).toBeInTheDocument();

    // Escape closes it and gives focus back to the button.
    panel.focus();
    await user.keyboard("{Escape}");
    await waitFor(() => expect(screen.queryByRole("complementary", { name: "Help" })).toBeNull());
    expect(button).toHaveFocus();
  });

  it("closes with Escape from anywhere while open, not only from the panel", async () => {
    const user = userEvent.setup();
    renderAt("/updates");
    const button = await screen.findByRole("button", { name: "Help" }, { timeout: 10_000 });
    await user.click(button);
    await screen.findByRole("complementary", { name: "Help" });
    screen.getByRole("main").focus();
    await user.keyboard("{Escape}");
    await waitFor(() => expect(screen.queryByRole("complementary", { name: "Help" })).toBeNull());
  });

  it("is a modal sheet on phones: dialog semantics, inert page and a focus trap", async () => {
    const user = userEvent.setup();
    vi.spyOn(window, "matchMedia").mockImplementation(
      (query) =>
        ({
          matches: query === "(max-width: 1023px)",
          media: query,
          onchange: null,
          addEventListener() {},
          removeEventListener() {},
          addListener() {},
          removeListener() {},
          dispatchEvent: () => false,
        }) as MediaQueryList,
    );
    renderAt("/updates");
    await user.click(await screen.findByRole("button", { name: "Help" }, { timeout: 10_000 }));
    const panel = await screen.findByRole("dialog", { name: "Help" });
    expect(panel).toHaveAttribute("aria-modal", "true");
    expect(screen.getByRole("main").closest("[inert]")).not.toBeNull();
    await within(panel).findByRole("heading", { name: "Controller" });
    expect(panel).toContainElement(document.activeElement as HTMLElement);

    // Tab stays within the modal sheet, including backwards from the panel itself.
    const close = within(panel).getByRole("button", { name: "Close help" });
    close.focus();
    await user.tab();
    expect(panel).toContainElement(document.activeElement as HTMLElement);
    panel.focus();
    await user.tab({ shift: true });
    expect(panel).toContainElement(document.activeElement as HTMLElement);
    expect(document.activeElement).not.toBe(panel);
    await user.keyboard("{Escape}");
    await waitFor(() => expect(screen.queryByRole("dialog", { name: "Help" })).toBeNull());
    expect(document.querySelector("[inert]")).toBeNull();
  });

  it("does not steal focus or announce when the page changes topic outside the panel", async () => {
    const user = userEvent.setup();
    const history = renderAt("/updates");
    const button = await screen.findByRole("button", { name: "Help" }, { timeout: 10_000 });
    await user.click(button);
    const panel = await screen.findByRole("complementary", { name: "Help" });
    await within(panel).findByRole("heading", { level: 1, name: "Updates" });
    expect(within(panel).getByRole("status")).toBeEmptyDOMElement();

    await user.click(screen.getByRole("link", { name: "Clients" }));
    await waitFor(() => expect(history.get()).toBe("/clients"));
    await within(panel).findByText("Clients", { selector: "p" });
    expect(await within(panel).findByRole("heading", { level: 1, name: "Clients" })).toBeVisible();
    await waitFor(() => expect(screen.getByRole("main")).toHaveFocus());
    expect(panel).not.toContainElement(document.activeElement as HTMLElement);
    expect(within(panel).getByRole("status")).toBeEmptyDOMElement();
  });

  it("toggles with ?, but not while typing", async () => {
    const user = userEvent.setup();
    renderAt("/updates");
    await screen.findByRole("button", { name: "Help" }, { timeout: 10_000 });
    await user.keyboard("?");
    expect(await screen.findByRole("complementary", { name: "Help" })).toBeInTheDocument();
    await user.keyboard("?");
    await waitFor(() => expect(screen.queryByRole("complementary", { name: "Help" })).toBeNull());

    await user.click(screen.getByRole("button", { name: "Search or run a command" }));
    await waitFor(() => expect(screen.getByRole("combobox")).toHaveFocus());
    await user.keyboard("?");
    expect(screen.getByRole("combobox")).toHaveValue("?");
    expect(screen.queryByRole("complementary", { name: "Help" })).toBeNull();
  });

  it("finds a guide section in the palette and opens it in the panel", async () => {
    const user = userEvent.setup();
    renderAt("/updates");
    await screen.findByRole("button", { name: "Help" }, { timeout: 10_000 });
    await user.keyboard("{Control>}k{/Control}");
    await user.keyboard("adopt several devices");
    await user.click(
      await screen.findByRole("option", { name: /To adopt several devices at once/ }),
    );
    const panel = await screen.findByRole("complementary", { name: "Help" });
    expect(await within(panel).findByText("Devices and adoption", { selector: "p" })).toBeVisible();
  });

  it("opens the help center from the panel, which hides the panel and its button", async () => {
    const user = userEvent.setup();
    const history = renderAt("/updates");
    await user.click(await screen.findByRole("button", { name: "Help" }, { timeout: 10_000 }));
    const panel = await screen.findByRole("complementary", { name: "Help" });
    await within(panel).findByRole("heading", { name: "Controller" });
    await user.click(within(panel).getByRole("link", { name: "Open in the help center" }));

    await waitFor(() => expect(history.get()).toBe("/help/updates#controller"));
    expect(await screen.findByRole("heading", { level: 1, name: "Updates" })).toBeInTheDocument();
    expect(screen.queryByRole("complementary", { name: "Help" })).toBeNull();
    expect(screen.queryByRole("button", { name: "Help" })).toBeNull();
    const chapters = screen.getByRole("navigation", { name: "Chapters" });
    expect(within(chapters).getByRole("link", { name: "Updates" })).toHaveAttribute(
      "aria-current",
      "page",
    );

    await user.click(within(chapters).getByRole("link", { name: "Wi-Fi and mesh" }));
    await waitFor(() => expect(history.get()).toBe("/help/wifi"));
    expect(await screen.findByRole("heading", { level: 1, name: "Wi-Fi and mesh" })).toBeVisible();
  });

  it("says so for a chapter the guide doesn't have", async () => {
    renderAt("/help/nope");
    expect(await screen.findByRole("alert")).toHaveTextContent("No such chapter");
  });

  it("offers to show a hidden Get started checklist again from its chapter", async () => {
    const user = userEvent.setup();
    localStorage.setItem("uniwrt.getStarted.dismissed", "1");
    const history = renderAt("/help/getting-started");
    expect(
      await screen.findByText("You hid the Get started checklist on this browser."),
    ).toBeVisible();
    await user.click(screen.getByRole("button", { name: "Show the Get started checklist" }));
    expect(localStorage.getItem("uniwrt.getStarted.dismissed")).toBeNull();
    await waitFor(() => expect(history.get()).toBe("/"));
  });

  it("shows the contents at /help", async () => {
    renderAt("/help");
    expect(
      await screen.findByRole("heading", { level: 1, name: "uniwrt user guide" }),
    ).toBeInTheDocument();
    expect(document.querySelector("header")).toHaveTextContent("Help center");
  });
});
