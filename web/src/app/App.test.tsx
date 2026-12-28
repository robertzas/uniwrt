import { render, screen, waitFor } from "@solidjs/testing-library";
import { QueryClient, QueryClientProvider } from "@tanstack/solid-query";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { AuthState } from "../api/gen/AuthState";
import type { UserInfo } from "../api/gen/UserInfo";
import { FakeWebSocket, stubWebSocket } from "../test/socket";
import { showToast } from "../ui/Toast";
import { App, Gate } from "./App";

const admin: UserInfo = { id: 1, username: "admin", role: "admin" };

function authState(fields: Partial<AuthState>): AuthState {
  return { setup: "done", setup_closes_in_s: null, user: null, min_password_chars: 12, ...fields };
}

const problem = (status: number, detail: string, headers: Record<string, string> = {}) =>
  new Response(JSON.stringify({ type: "about:blank", title: "Error", status, detail }), {
    status,
    headers: { "content-type": "application/problem+json", ...headers },
  });

/** Answers the auth routes; `login` decides what a sign-in gets. */
function stubServer(state: AuthState, login: () => Response = () => Response.json(admin)) {
  const fetch = vi.fn(async (url: string, _init?: RequestInit) => {
    if (url === "/api/v1/auth") return Response.json(state);
    if (url === "/api/v1/auth/login" || url === "/api/v1/auth/setup") return login();
    if (url === "/api/v1/auth/logout") return new Response(null, { status: 204 });
    return Response.json({ status: "ok", version: "1.0.0", commit: "x", built_at: "y" });
  });
  vi.stubGlobal("fetch", fetch);
  return fetch;
}

function renderGate() {
  stubWebSocket();
  render(() => (
    <QueryClientProvider client={new QueryClient()}>
      <Gate />
    </QueryClientProvider>
  ));
}

describe("Gate", () => {
  afterEach(() => window.history.replaceState(null, "", "/"));

  it("creates the admin during first-run setup, then shows the app", async () => {
    const fetch = stubServer(authState({ setup: "open", setup_closes_in_s: 540 }));
    const user = userEvent.setup();
    renderGate();

    await screen.findByRole("heading", { name: "Create the admin account" });
    expect(document.title).toBe("Create the admin account · uniwrt");
    expect(screen.getByText("Setup stays open for 9 more minutes.")).toBeInTheDocument();
    await user.type(screen.getByLabelText("Password"), "correct horse battery");
    await user.type(screen.getByLabelText("Confirm password"), "correct horse batter");
    await user.click(screen.getByRole("button", { name: "Create account" }));
    expect(await screen.findByText("The passwords don't match.")).toBeInTheDocument();
    expect(fetch).not.toHaveBeenCalledWith("/api/v1/auth/setup", expect.anything());

    await user.type(screen.getByLabelText("Confirm password"), "y");
    await user.click(screen.getByRole("button", { name: "Create account" }));
    // The first admin goes on to the wizard, a page without the shell.
    await screen.findByRole("heading", { name: "Set up your internet router" });
    expect(window.location.pathname).toBe("/setup");
    expect(screen.queryByRole("navigation", { name: "Main" })).not.toBeInTheDocument();
    const [, init] = fetch.mock.calls.find(([url]) => url === "/api/v1/auth/setup") ?? [];
    expect(new Headers(init?.headers).get("x-uniwrt-csrf")).toBe("1");
    expect(JSON.parse(String(init?.body))).toEqual({
      username: "admin",
      password: "correct horse battery",
    });
    expect(FakeWebSocket.last.url).toMatch(/\/api\/v1\/ws$/);
  });

  it("explains a wrong password and throttling, then signs in", async () => {
    const answers = [
      () => problem(401, "Wrong username or password"),
      () => problem(429, "Too many failed logins", { "retry-after": "60" }),
      () => Response.json(admin),
    ];
    stubServer(authState({}), () => answers.shift()?.() ?? Response.json(admin));
    const user = userEvent.setup();
    renderGate();

    await screen.findByRole("heading", { name: "Sign in" });
    expect(document.title).toBe("Sign in · uniwrt");
    await user.type(screen.getByLabelText("Username"), "admin");
    await user.type(screen.getByLabelText("Password"), "nope");
    await user.click(screen.getByRole("button", { name: "Sign in" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("Wrong username or password");

    await user.click(screen.getByRole("button", { name: "Sign in" }));
    await waitFor(() =>
      expect(screen.getByRole("alert")).toHaveTextContent("Too many attempts. Try again in 60 s."),
    );

    await user.click(screen.getByRole("button", { name: "Sign in" }));
    await screen.findByRole("navigation", { name: "Main" });
    await waitFor(() => expect(document.title).toBe("Dashboard · uniwrt"));
    await waitFor(() => expect(screen.getByRole("main")).toHaveFocus());
  });

  it("returns to sign-in when the hub ends the session, and signs out", async () => {
    stubServer(authState({ user: admin }));
    const user = userEvent.setup();
    renderGate();

    await screen.findByRole("navigation", { name: "Main" });
    FakeWebSocket.last.open();
    FakeWebSocket.last.drop(4401);
    await screen.findByRole("heading", { name: "Sign in" });
    expect(document.title).toBe("Sign in · uniwrt");
    await waitFor(() => expect(document.activeElement).toBe(screen.getByLabelText("Username")));
    expect(screen.getByRole("status")).toHaveTextContent("Your session ended");

    await user.type(screen.getByLabelText("Username"), "admin");
    await user.type(screen.getByLabelText("Password"), "correct horse battery");
    await user.click(screen.getByRole("button", { name: "Sign in" }));
    await user.click(await screen.findByRole("button", { name: "Account: admin" }));
    await user.click(await screen.findByRole("button", { name: "Sign out" }));
    await screen.findByRole("heading", { name: "Sign in" });
    expect(screen.queryByText(/session ended/)).not.toBeInTheDocument();
  });

  it("keeps the session when signing out fails for another reason than 401, and signs out on 401", async () => {
    let logout: () => Response = () => problem(500, "logout failed");
    const fetch = vi.fn(async (url: string, _init?: RequestInit) => {
      if (url === "/api/v1/auth") return Response.json(authState({ user: admin }));
      if (url === "/api/v1/auth/logout") return logout();
      return Response.json({ status: "ok", version: "1.0.0", commit: "x", built_at: "y" });
    });
    vi.stubGlobal("fetch", fetch);
    stubWebSocket();
    const user = userEvent.setup();
    render(() => <App />);
    await screen.findByRole("navigation", { name: "Main" });
    await user.click(screen.getByRole("button", { name: "Account: admin" }));
    await user.click(await screen.findByRole("button", { name: "Sign out" }));
    expect(await screen.findByText("Couldn't sign out")).toBeInTheDocument();
    expect(screen.getByRole("navigation", { name: "Main" })).toBeInTheDocument();
    expect(screen.queryByRole("heading", { name: "Sign in" })).not.toBeInTheDocument();
    // A 401 means the server session is already gone: treat it as signed out.
    logout = () => problem(401, "Not signed in");
    await user.click(screen.getByRole("button", { name: "Account: admin" }));
    const again = await screen.findByRole("button", { name: "Sign out" });
    await waitFor(() => expect(again).toBeEnabled());
    await user.click(again);
    await screen.findByRole("heading", { name: "Sign in" });
  });

  it("shows toasts before signing in", async () => {
    stubServer(authState({}));
    render(() => <App />);
    await screen.findByRole("heading", { name: "Sign in" });
    showToast({ title: "Pre-login toast" });
    expect(await screen.findByText("Pre-login toast")).toBeInTheDocument();
  });

  it("says when setup closed without an admin", async () => {
    stubServer(authState({ setup: "closed" }));
    renderGate();
    await screen.findByRole("heading", { name: "Setup is closed" });
    expect(document.title).toBe("Setup is closed · uniwrt");
  });

  it("titles the unreachable screen", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => problem(500, "auth unavailable")),
    );
    renderGate();
    await screen.findByRole("heading", { name: "Can't reach the controller" });
    await waitFor(() => expect(document.title).toBe("Can't reach the controller · uniwrt"));
  });
});
