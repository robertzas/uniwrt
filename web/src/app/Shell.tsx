import { useLocation } from "@solidjs/router";
import { Dynamic, type JSX } from "@solidjs/web";
import {
  type Component,
  createEffect,
  createMemo,
  createSignal,
  Errored,
  onSettled,
  Show,
  untrack,
  useContext,
} from "solid-js";
import type { HelpPanelProps } from "../features/help/HelpPanel";
import { currentSkin } from "../lib/appearance";
import { HELP_INDEX, type HelpTopic, helpTopic, isHelpPath } from "../lib/help";
import { LiveContext } from "../lib/live";
import { isPaletteShortcut } from "../lib/platform";
import * as strings from "../lib/strings";
import { StatusDot } from "../ui/Badge";
import { Button } from "../ui/Button";
import { Drawer } from "../ui/Dialog";
import { pageTitle } from "./nav";
import type { PaletteProps } from "./Palette";
import { Sidebar } from "./Sidebar";
import { TopBar } from "./TopBar";

/**
 * The app frame: a sidebar (an icon rail in the UniFi-familiar skin) on wide screens, a drawer on
 * phones, the top bar, the ⌘K palette, the help panel (D-151) and the toast region. An error in a
 * page stays in its pane.
 */
export function Shell(props: { children?: JSX.Element }) {
  const live = useContext(LiveContext);
  const [menuOpen, setMenuOpen] = createSignal(false);
  // A route change closes the drawer without returning focus to its opener: the page takes it.
  const [skipMenuReturnFocus, setSkipMenuReturnFocus] = createSignal(false);
  const openMenu = () => {
    setSkipMenuReturnFocus(false);
    setMenuOpen(true);
  };
  const [paletteOpen, setPaletteOpen] = createSignal(false);
  const [announcement, setAnnouncement] = createSignal("");
  let main: HTMLElement | undefined;
  const location = useLocation();
  // Help beside the page: the panel's code and the guide load the first time it opens.
  const [helpOpen, setHelpOpen] = createSignal(false);
  const [helpAsked, setHelpAsked] = createSignal<HelpTopic>();
  const [HelpPanel, setHelpPanel] = createSignal<Component<HelpPanelProps>>();
  const helpPage = () => isHelpPath(location.pathname);
  const pageTopic = createMemo(
    () => helpTopic(location.pathname, location.search) ?? { chapter: HELP_INDEX },
  );
  const openHelp = (topic?: HelpTopic) => {
    setHelpAsked(topic);
    setHelpOpen(true);
    if (!HelpPanel()) {
      import("../features/help/HelpPanel").then(
        (m) => setHelpPanel(() => m.HelpPanel),
        () => setHelpOpen(false),
      );
    }
  };
  const closeHelp = () => {
    const inPanel = document.activeElement?.closest("[data-help-panel]");
    setHelpOpen(false);
    if (inPanel) document.querySelector<HTMLElement>("[data-help-button]")?.focus();
  };
  // The palette's code loads the first time it opens.
  const [Palette, setPalette] = createSignal<Component<PaletteProps>>();
  const openPalette = (open: boolean) => {
    setPaletteOpen(open);
    if (open && !Palette()) {
      import("./Palette").then(
        (m) => setPalette(() => m.Palette),
        () => setPaletteOpen(false),
      );
    }
  };
  const rail = () => currentSkin() === "unifi";

  // A route change moves focus to the page content, announces its title and closes the drawer
  // without letting its focus return pull focus back to the menu button. This runs on mount too,
  // so the first signed-in screen is focused and announced like any later navigation.
  createEffect(
    () => location.pathname,
    (pathname) => {
      setSkipMenuReturnFocus(true);
      setMenuOpen(false);
      const title = pageTitle(pathname) ?? strings.page.notFound.title;
      setAnnouncement(title);
      main?.focus({ preventScroll: true });
    },
  );
  // The panel follows the page; the help center replaces it.
  createEffect(
    () => location.pathname + location.search,
    () => {
      setHelpAsked(undefined);
      if (untrack(helpPage)) setHelpOpen(false);
    },
    { defer: true },
  );
  onSettled(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      const target = event.target;
      const inDialog = target instanceof Element && target.closest('[role="dialog"]') !== null;
      if (isPaletteShortcut(event) && (!inDialog || paletteOpen())) {
        event.preventDefault();
        openPalette(!paletteOpen());
      } else if (isHelpShortcut(event) && !helpPage()) {
        event.preventDefault();
        if (helpOpen()) closeHelp();
        else openHelp();
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  });

  return (
    <div class="flex min-h-dvh">
      <a
        href="#main"
        class="sr-only focus:not-sr-only focus:fixed focus:top-2 focus:left-2 focus:z-50 focus:rounded-control focus:bg-surface focus:px-3 focus:py-1.5 focus:font-medium focus:text-fg focus:text-sm focus:shadow-overlay"
      >
        {strings.common.skip}
      </a>
      <div role="status" aria-live="polite" class="sr-only">
        {announcement()}
      </div>
      <aside class="sticky top-0 hidden h-dvh w-sidebar shrink-0 border-edge border-r bg-surface md:block glass:backdrop-blur-panel">
        <Sidebar rail={rail()} />
      </aside>
      <Drawer
        open={menuOpen()}
        onOpenChange={setMenuOpen}
        returnFocus={!skipMenuReturnFocus()}
        side="left"
        title={strings.nav.label}
        hideTitle
        class="md:hidden"
      >
        <Sidebar />
      </Drawer>
      <div class="flex min-w-0 flex-1 flex-col">
        <TopBar
          onOpenMenu={openMenu}
          onOpenPalette={() => openPalette(true)}
          helpOpen={helpOpen()}
          onToggleHelp={() => (helpOpen() ? closeHelp() : openHelp())}
          socketState={live.socket.state()}
        />
        <Show when={live.socket.state() === "reconnecting"}>
          <div
            role="status"
            class="flex items-center gap-2 border-warn/40 border-b bg-warn/10 px-4 py-1.5 text-warn-text text-xs md:px-8"
          >
            <StatusDot tone="warn" pulse />
            <span>{strings.live.reconnecting}</span>
          </div>
        </Show>
        <Show when={live.socket.lastError()}>
          {(error) => (
            <div
              role="alert"
              class="flex items-center gap-3 border-crit/40 border-b bg-crit/10 px-4 py-1.5 text-crit-text text-xs md:px-8"
            >
              <span class="min-w-0 flex-1">{strings.live.protocolError(error().message)}</span>
              <button
                type="button"
                onClick={() => live.socket.clearError()}
                class="font-medium underline underline-offset-2"
              >
                {strings.common.dismiss}
              </button>
            </div>
          )}
        </Show>
        <main
          id="main"
          ref={main}
          // biome-ignore lint/a11y/noNoninteractiveTabindex: route changes move focus here (skip target).
          tabindex="-1"
          class="flex-1 px-4 py-6 outline-none md:px-8"
        >
          <Errored fallback={(_, reset) => <PageError onRetry={reset} />}>{props.children}</Errored>
        </main>
      </div>
      <Show when={helpOpen() && !helpPage() && HelpPanel()}>
        {(panel) => (
          <Dynamic component={panel()} topic={helpAsked() ?? pageTopic()} onClose={closeHelp} />
        )}
      </Show>
      <Show when={Palette()}>
        {(palette) => (
          <Dynamic
            component={palette()}
            open={paletteOpen()}
            onOpenChange={openPalette}
            openHelp={openHelp}
          />
        )}
      </Show>
    </div>
  );
}

/** `?` outside text fields and dialogs opens or closes help. */
function isHelpShortcut(event: KeyboardEvent): boolean {
  if (event.key !== "?" || event.ctrlKey || event.metaKey || event.altKey) return false;
  const target = event.target;
  if (!(target instanceof HTMLElement)) return true;
  return !(
    target.isContentEditable ||
    /^(INPUT|TEXTAREA|SELECT)$/.test(target.tagName) ||
    target.closest('[role="dialog"]')
  );
}

function PageError(props: { onRetry: () => void }) {
  const text = strings.page.error;
  return (
    <section role="alert" class="mx-auto flex max-w-md flex-col items-center py-20 text-center">
      <h1 class="font-semibold text-lg tracking-tight">{text.title}</h1>
      <p class="mt-2 text-fg-muted text-sm">{text.description}</p>
      <Button variant="primary" class="mt-6" onClick={() => props.onRetry()}>
        {text.retry}
      </Button>
    </section>
  );
}
