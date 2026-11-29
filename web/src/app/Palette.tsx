import { useNavigate } from "@solidjs/router";
import { createEffect, createMemo, createSignal, untrack, useContext } from "solid-js";
import type { Client } from "../api/gen/Client";
import { api } from "../lib/api";
import { gatewaySetupPending } from "../lib/gatewaySetup";
import type { HelpChapter, HelpTopic } from "../lib/help";
import { LiveContext } from "../lib/live";
import { SessionContext } from "../lib/session";
import { CommandPalette } from "./CommandPalette";
import { appCommands } from "./commands";

export interface PaletteProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  openHelp: (topic?: HelpTopic) => void;
}

/**
 * The ⌘K palette with its commands. The shell loads it the first time it opens, which keeps it
 * out of the initial bundle (D-149).
 */
export function Palette(props: PaletteProps) {
  const navigate = useNavigate();
  const live = useContext(LiveContext);
  const session = useContext(SessionContext);
  // Read each time the palette opens, into a plain signal: nothing waits on it (D-048).
  const [clients, setClients] = createSignal<readonly Client[]>([]);
  createEffect(
    () => props.open,
    (open) => {
      if (!open) return;
      const controller = new AbortController();
      api.clients
        .list(controller.signal)
        // Anything but a list (a proxy's error page, say) must not break the palette.
        .then((list) => setClients(Array.isArray(list) ? list : []))
        .catch(() => {});
      return () => controller.abort();
    },
  );
  const [guide, setGuide] = createSignal<readonly HelpChapter[]>([]);
  createEffect(
    () => props.open,
    (open) => {
      if (!open || untrack(guide).length > 0) return;
      import("../features/help/guide").then((m) => m.guideIndex()).then(setGuide, () => {});
    },
  );
  const commands = createMemo(() =>
    appCommands({
      navigate: (path) => navigate(path),
      devices: live.fleet.nodes,
      clients: clients(),
      signOut: () => void session.signOut(),
      admin: session.user.role === "admin",
      setupPending: live.fleet.ready && gatewaySetupPending(live.fleet.nodes, live.config),
      openHelp: props.openHelp,
      guide: guide(),
    }),
  );
  return (
    <CommandPalette open={props.open} onOpenChange={props.onOpenChange} commands={commands()} />
  );
}
