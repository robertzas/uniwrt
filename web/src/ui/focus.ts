import { createEffect, createSignal } from "solid-js";
export function focusOnMount(element: HTMLElement) {
  queueMicrotask(() => {
    if (element.isConnected) element.focus({ preventScroll: true });
  });
}

/**
 * Step changes in a wizard dialog: move focus to the step's container (`ref` and
 * `tabindex="-1"`) and announce its title through a `role="status"` live region. The first step
 * keeps the dialog's initial focus.
 */
export function createStepFocus(step: () => string, title: () => string) {
  const [announcement, setAnnouncement] = createSignal("");
  let content: HTMLDivElement | undefined;
  let last: string | undefined;
  createEffect(
    () => ({ step: step(), title: title() }),
    ({ step: current, title: text }) => {
      setAnnouncement(text);
      if (last === current) return;
      const changed = last !== undefined;
      last = current;
      if (!changed) return;
      queueMicrotask(() => content?.focus({ preventScroll: true }));
    },
  );
  return {
    announcement,
    ref: (element: HTMLDivElement) => {
      content = element;
    },
  };
}
