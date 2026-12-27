import { ArrowLeft, Maximize2, X } from "lucide";
import { createEffect, createSignal, onCleanup, onSettled, Show } from "solid-js";
import { type HelpTopic, helpHref } from "../../lib/help";
import * as strings from "../../lib/strings";
import { Icon } from "../../ui/Icon";
import { Article } from "./Article";
import { ChapterStatus } from "./ChapterStatus";
import { createGuide } from "./guide";

const t = strings.help;

export interface HelpPanelProps {
  /** The page's section (or what the palette asked for); the panel follows it. */
  topic: HelpTopic;
  onClose: () => void;
}

const button =
  "grid size-8 shrink-0 place-items-center rounded-control text-fg-muted hover:bg-raised hover:text-fg";

/** Below `lg` the panel is a modal sheet; on wider screens it sits beside the page. */
function usePhoneSheet() {
  const query = window.matchMedia("(max-width: 1023px)");
  const [sheet, setSheet] = createSignal(query.matches);
  const update = () => setSheet(query.matches);
  query.addEventListener("change", update);
  onCleanup(() => query.removeEventListener("change", update));
  return sheet;
}

/**
 * Help beside the page (D-151): the guide at the page's section, in a column on the right of wide
 * screens and a modal sheet from the bottom edge below `lg`; the page stays usable on wide
 * screens, and is inert behind the sheet on phones. Its links move through the guide in the
 * panel, **Back** returns, focus moves to the new chapter and its title is announced, and Escape
 * closes it from anywhere while open. The help center opens the same section as a page.
 */
export function HelpPanel(props: HelpPanelProps) {
  const [trail, setTrail] = createSignal<readonly HelpTopic[]>([]);
  const [announcement, setAnnouncement] = createSignal("");
  /** Incremented only by navigation inside the panel, never by an external topic change. */
  const [focusRequest, setFocusRequest] = createSignal(0);
  /** The chapter key whose HTML is currently loaded; waits out a stale chapter on navigation. */
  const [loadedTopic, setLoadedTopic] = createSignal<string>();
  const topicKey = (topic: HelpTopic) => topic.chapter;
  const current = () => trail().at(-1) ?? props.topic;
  const guide = createGuide(() => current().chapter);
  const sheet = usePhoneSheet();
  let panel: HTMLElement | undefined;
  let body: HTMLDivElement | undefined;
  let handledRequest = 0;
  let lastState: string | undefined;

  // Another page (or a palette entry) starts the panel over at its section, without stealing focus.
  createEffect(
    () => props.topic,
    () => {
      setTrail([]);
    },
    { defer: true },
  );

  // Remember which topic's HTML the guide has ready, so an in-panel move never focuses the old one.
  createEffect(
    () => ({ state: guide.chapter().state, key: topicKey(current()) }),
    ({ state, key }) => {
      if (state !== "ready") setLoadedTopic(undefined);
      else if (lastState !== "ready") setLoadedTopic(key);
      lastState = state;
    },
  );

  // On phones the sheet is modal: everything else in the shell is inert while it is open.
  createEffect(
    () => sheet(),
    (modal) => {
      const el = panel;
      if (!modal || !el) return;
      const siblings = [...(el.parentElement?.children ?? [])].filter(
        (sibling): sibling is HTMLElement => sibling instanceof HTMLElement && sibling !== el,
      );
      for (const sibling of siblings) sibling.setAttribute("inert", "");
      return () => {
        for (const sibling of siblings) sibling.removeAttribute("inert");
      };
    },
  );

  // After an in-panel link or Back, innerHTML replaces the old link: move focus into the new
  // chapter and announce its title so it is not lost to the body.
  createEffect(
    () => {
      const request = focusRequest();
      const topic = current();
      if (request === 0 || request === handledRequest) return undefined;
      if (guide.chapter().state !== "ready") return undefined;
      if (loadedTopic() !== topicKey(topic)) return undefined;
      return { request, topic };
    },
    (pending) => {
      if (!pending) return;
      handledRequest = pending.request;
      const { topic } = pending;
      const anchored = topic.anchor
        ? body?.querySelector<HTMLElement>(`[data-anchor="${CSS.escape(topic.anchor)}"]`)
        : null;
      const target =
        anchored ?? body?.querySelector<HTMLElement>("h1, h2, h3, h4, h5, h6") ?? panel;
      const title = target?.textContent?.trim() || guide.title() || t.title;
      setAnnouncement(title);
      requestAnimationFrame(() => {
        if (!target) return;
        if (target !== panel) target.setAttribute("tabindex", "-1");
        target.focus({ preventScroll: true });
      });
    },
  );

  const visit = (next: readonly HelpTopic[]) => {
    setTrail(next);
    setFocusRequest((request) => request + 1);
  };

  onSettled(() => {
    panel?.focus({ preventScroll: true });
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.defaultPrevented) return;
      if (event.key === "Escape") {
        const target = event.target instanceof Element ? event.target : null;
        const otherDialog = target?.closest('[role="dialog"]');
        if (otherDialog && otherDialog !== panel) return;
        event.preventDefault();
        props.onClose();
        return;
      }
      if (event.key !== "Tab" || !sheet() || !panel) return;
      const focusable = [
        ...panel.querySelectorAll<HTMLElement>(
          'a[href], button:not([disabled]), input:not([disabled]), select:not([disabled]), textarea:not([disabled]), [tabindex]:not([tabindex="-1"])',
        ),
      ].filter((element) => !element.hasAttribute("hidden"));
      const first = focusable[0];
      const last = focusable.at(-1);
      if (!first || !last) {
        event.preventDefault();
        panel.focus();
        return;
      }
      const active = document.activeElement;
      const inside = active instanceof Node && panel.contains(active);
      if (event.shiftKey && (active === first || active === panel || !inside)) {
        event.preventDefault();
        last.focus();
      } else if (!event.shiftKey && (active === last || active === panel || !inside)) {
        event.preventDefault();
        first.focus();
      }
    };
    document.addEventListener("keydown", onKeyDown);
    return () => document.removeEventListener("keydown", onKeyDown);
  });

  return (
    // biome-ignore lint/a11y/useAriaPropsSupportedByRole: role is "dialog" with aria-modal on phones, complementary beside the page on wide screens.
    <aside
      ref={(el) => {
        panel = el;
      }}
      data-help-panel
      role={sheet() ? "dialog" : "complementary"}
      aria-modal={sheet() ? "true" : undefined}
      tabindex={-1}
      aria-label={t.title}
      class="z-40 flex flex-col border-edge bg-surface outline-none glass:backdrop-blur-panel max-lg:fixed max-lg:inset-x-0 max-lg:bottom-0 max-lg:h-[min(75dvh,44rem)] max-lg:animate-sheet-in max-lg:rounded-t-card max-lg:border-t max-lg:pb-[env(safe-area-inset-bottom)] max-lg:shadow-overlay lg:sticky lg:top-0 lg:h-dvh lg:w-[26rem] lg:shrink-0 lg:border-l"
    >
      <div role="status" aria-live="polite" class="sr-only">
        {announcement()}
      </div>
      <header class="flex h-14 shrink-0 items-center gap-1 border-edge border-b px-2">
        <Show when={trail().length > 0}>
          <button
            type="button"
            aria-label={t.back}
            title={t.back}
            class={button}
            onClick={() => visit(trail().slice(0, -1))}
          >
            <Icon icon={ArrowLeft} class="size-4" />
          </button>
        </Show>
        <div class="min-w-0 flex-1 px-2">
          <p class="font-semibold text-sm leading-tight">{t.title}</p>
          <p class="h-4 truncate text-fg-subtle text-xs">{guide.title()}</p>
        </div>
        <a
          href={helpHref(current())}
          aria-label={t.openCenter}
          title={t.openCenter}
          class={button}
          onClick={() => props.onClose()}
        >
          <Icon icon={Maximize2} class="size-4" />
        </a>
        <button
          type="button"
          aria-label={t.close}
          title={t.close}
          class={button}
          onClick={() => props.onClose()}
        >
          <Icon icon={X} class="size-4" />
        </button>
      </header>
      <div ref={body} class="min-h-0 flex-1 overflow-y-auto overscroll-contain px-5 py-4">
        <ChapterStatus guide={guide}>
          {(html) => (
            <Article
              html={html()}
              anchor={current().anchor}
              scroller={() => body}
              onNavigate={(topic) => visit([...trail(), topic])}
            />
          )}
        </ChapterStatus>
      </div>
    </aside>
  );
}
