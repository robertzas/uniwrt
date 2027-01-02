import { useLocation } from "@solidjs/router";
import { CircleHelp, Menu, Search } from "lucide";
import { Show } from "solid-js";
import { isHelpPath } from "../lib/help";
import { paletteShortcut } from "../lib/platform";
import * as strings from "../lib/strings";
import type { SocketState } from "../lib/ws";
import { Icon } from "../ui/Icon";
import { Kbd } from "../ui/Kbd";
import { CONTROL_BORDER } from "../ui/tokens";
import { AlertsBell } from "./AlertsBell";
import { DriftChip } from "./DriftChip";
import { HealthBadge } from "./HealthBadge";
import { pageTitle } from "./nav";
import { PendingChanges } from "./PendingChanges";

export function TopBar(props: {
  onOpenMenu: () => void;
  onOpenPalette: () => void;
  helpOpen: boolean;
  onToggleHelp: () => void;
  socketState?: SocketState;
}) {
  const location = useLocation();
  const title = () => pageTitle(location.pathname) ?? strings.page.notFound.title;

  return (
    <header class="sticky top-0 z-30 flex h-14 min-w-0 shrink-0 items-center gap-2 border-edge border-b bg-canvas/80 px-2 backdrop-blur sm:gap-3 sm:px-4 md:px-8 glass:bg-transparent glass:backdrop-blur-panel">
      <button
        type="button"
        onClick={() => props.onOpenMenu()}
        aria-label={strings.nav.open}
        class="-ml-1.5 grid size-9 shrink-0 place-items-center rounded-control text-fg-muted hover:bg-raised hover:text-fg md:hidden"
      >
        <Icon icon={Menu} class="size-5" />
      </button>
      <span class="min-w-0 flex-1 truncate font-medium text-sm">{title()}</span>
      <div class="ml-auto flex min-w-0 shrink-0 items-center gap-1 sm:gap-2">
        <button
          type="button"
          onClick={() => props.onOpenPalette()}
          aria-label={strings.palette.open}
          aria-keyshortcuts={paletteShortcut === "⌘K" ? "Meta+K" : "Control+K"}
          class={[
            "flex h-8 shrink-0 items-center gap-2 rounded-control border bg-surface px-2.5 text-fg-subtle text-sm transition-colors hover:bg-raised hover:text-fg max-sm:w-8 max-sm:justify-center sm:w-56",
            CONTROL_BORDER,
          ]}
        >
          <Icon icon={Search} class="size-4 shrink-0" />
          <span class="hidden sm:inline">{strings.palette.search}</span>
          <span class="ml-auto hidden sm:inline-flex">
            <Kbd>{paletteShortcut}</Kbd>
          </span>
        </button>
        <DriftChip />
        <PendingChanges />
        {/* Help for this page (D-151); the help center is its own help. */}
        <Show when={!isHelpPath(location.pathname)}>
          <button
            type="button"
            data-help-button
            onClick={() => props.onToggleHelp()}
            aria-label={strings.help.open}
            aria-expanded={props.helpOpen ? "true" : "false"}
            aria-keyshortcuts="?"
            title={`${strings.help.open} (?)`}
            class="grid size-8 shrink-0 place-items-center rounded-control text-fg-muted hover:bg-raised hover:text-fg aria-expanded:bg-raised aria-expanded:text-fg"
          >
            <Icon icon={CircleHelp} class="size-[18px]" />
          </button>
        </Show>
        <AlertsBell />
        <HealthBadge socket={props.socketState} />
      </div>
    </header>
  );
}
