import { QueryClient, QueryClientProvider, useQuery, useQueryClient } from "@tanstack/solid-query";
import {
  createEffect,
  createSignal,
  Loading,
  lazy,
  Match,
  onSettled,
  Show,
  Switch,
} from "solid-js";
import type { AuthState } from "../api/gen/AuthState";
import type { UserInfo } from "../api/gen/UserInfo";
import { AuthFrame, SignIn } from "../features/auth/SignIn";
import { ApiError, api, errorText, onSessionEnded } from "../lib/api";
import { createLive, LiveContext } from "../lib/live";
import { shouldRetry } from "../lib/query";
import { type Session, SessionContext } from "../lib/session";
import * as strings from "../lib/strings";
import { LiveSocket } from "../lib/ws";
import { Button } from "../ui/Button";
import { showToast, Toaster } from "../ui/Toast";
import { pageTitle } from "./nav";
import { createAppRouter, SETUP_PATH } from "./routes";
import { Shell } from "./Shell";

const Router = createAppRouter();

/** The first-run screen's restore (D-129), loaded only when setup is open. */
const SetupRestore = lazy(() =>
  import("../features/settings/backups/ControllerRestore").then((m) => ({
    default: m.SetupRestore,
  })),
);

export function App() {
  const queryClient = new QueryClient({
    defaultOptions: { queries: { staleTime: 10_000, retry: shouldRetry } },
  });
  return (
    <QueryClientProvider client={queryClient}>
      <Gate />
      <Toaster />
    </QueryClientProvider>
  );
}

const AUTH = ["auth"] as const;

/**
 * Shows the sign-in screens until there is a session, then the app. When the session ends (a 401
 * from the API, or the hub closing with 4401), it drops the app's data and asks to sign in again.
 */
export function Gate() {
  const queryClient = useQueryClient();
  const [notice, setNotice] = createSignal<string>();
  const auth = useQuery(() => ({
    queryKey: AUTH,
    queryFn: ({ signal }) => api.auth.state(signal),
    staleTime: Number.POSITIVE_INFINITY,
    retry: false,
  }));

  const setUser = (user: UserInfo | null) => {
    queryClient.setQueryData<AuthState>(AUTH, (state) =>
      state ? { ...state, user, ...(user && { setup: "done", setup_closes_in_s: null }) } : state,
    );
    if (!user) {
      queryClient.removeQueries({ predicate: (query) => query.queryKey[0] !== AUTH[0] });
    }
  };
  const ended = () => {
    if (!queryClient.getQueryData<AuthState>(AUTH)?.user) return;
    setNotice(strings.account.sessionEnded);
    setUser(null);
  };
  onSettled(() => onSessionEnded(ended));

  // Auth screens (the unreachable notice, the signed-out screens) own the title; a signed-in
  // transition gets the current page's title at once, before its lazy page mounts, and moves
  // focus into the app (or back to the sign-in form when the session ends).
  let lastUser: UserInfo | null | undefined;
  createEffect(
    () =>
      [auth.isError, auth.isSuccess, auth.isSuccess ? (auth.data?.user ?? null) : null] as const,
    ([isError, isSuccess, user]) => {
      if (isError) {
        document.title = `${strings.auth.unreachable.title} · ${strings.appName}`;
        return;
      }
      if (!isSuccess) return;
      if (user && window.location.pathname !== SETUP_PATH) {
        const title = pageTitle(window.location.pathname) ?? strings.appName;
        document.title = `${title} · ${strings.appName}`;
      }
      if (user === lastUser) return;
      const previous = lastUser;
      lastUser = user;
      queueMicrotask(() => {
        if (user) {
          document.querySelector<HTMLElement>("#main")?.focus({ preventScroll: true });
        } else if (previous !== undefined) {
          const screen = document.querySelector<HTMLElement>("main");
          const target = screen?.querySelector<HTMLElement>(
            "input:not([disabled]), button:not([disabled])",
          );
          if (target && (document.activeElement === document.body || !document.activeElement)) {
            target.focus({ preventScroll: true });
          }
        }
      });
    },
  );

  return (
    <Switch fallback={<Splash />}>
      <Match when={auth.isError}>
        <AuthFrame>
          <h1 class="font-semibold text-xl tracking-tight">{strings.auth.unreachable.title}</h1>
          <p class="mt-1.5 mb-6 text-fg-muted text-sm">{strings.auth.unreachable.description}</p>
          <Button class="w-full" onClick={() => auth.refetch()}>
            {strings.auth.unreachable.retry}
          </Button>
        </AuthFrame>
      </Match>
      <Match when={auth.isSuccess}>
        <Loading fallback={<Splash />}>
          <Show
            when={auth.data?.user}
            fallback={
              <Show when={auth.data}>
                {(state) => (
                  <SignIn
                    state={state()}
                    notice={notice()}
                    onSignedIn={(user) => {
                      // The first admin goes on to set up the router (adoption.md, Path E).
                      if (state().setup === "open") {
                        window.history.replaceState(null, "", SETUP_PATH);
                      }
                      setNotice(undefined);
                      setUser(user);
                    }}
                    onRetry={() => auth.refetch()}
                    restore={state().setup === "open" ? <SetupRestore /> : undefined}
                  />
                )}
              </Show>
            }
          >
            {(user) => (
              <SignedIn
                user={user()}
                onSignOut={() => setUser(null)}
                onSessionEnded={() => ended()}
              />
            )}
          </Show>
        </Loading>
      </Match>
    </Switch>
  );
}

function Splash() {
  return (
    <div role="status" class="grid min-h-dvh place-items-center bg-canvas">
      <span class="sr-only">{strings.auth.loading}</span>
      <span class="size-2 animate-pulse rounded-full bg-fg-subtle" aria-hidden="true" />
    </div>
  );
}

/** The app for a signed-in user: one live socket for as long as the session lasts. */
function SignedIn(props: { user: UserInfo; onSignOut: () => void; onSessionEnded: () => void }) {
  const socket = new LiveSocket({ onSessionEnded: () => props.onSessionEnded() });
  onSettled(() => () => socket.close());
  const live = createLive(socket);
  const session: Session = {
    get user() {
      return props.user;
    },
    async signOut() {
      try {
        await api.auth.logout();
      } catch (err) {
        // A 401 means the session is gone already: still signed out. Other failures keep the app
        // signed in, because the server's session cookie is still valid.
        if (!(err instanceof ApiError) || err.status !== 401) {
          showToast({
            title: strings.account.signOutFailed,
            description: errorText(err),
            tone: "crit",
          });
          return;
        }
      }
      socket.close();
      props.onSignOut();
    },
  };

  return (
    <SessionContext value={session}>
      <LiveContext value={live}>
        <Router>
          {(routed) => (
            // The first-run wizard is a page of its own, without the shell.
            <Show
              when={routed.location.pathname !== SETUP_PATH}
              fallback={<Loading fallback={<Splash />}>{routed.children}</Loading>}
            >
              <Shell>{routed.children}</Shell>
            </Show>
          )}
        </Router>
      </LiveContext>
    </SessionContext>
  );
}
