/** A labelled form control and the native inputs' classes, shared by the forms. */
import type { JSX } from "@solidjs/web";
import { createEffect, createSignal, createUniqueId, Show } from "solid-js";
import { CONTROL_BORDER } from "./tokens";

/** A native select in the toolbar's style. */
export const SELECT = [
  "h-9 w-full cursor-pointer rounded-control border bg-canvas pr-7 pl-2.5 text-fg text-sm focus-visible:outline-2 focus-visible:outline-accent disabled:opacity-60 aria-invalid:border-crit",
  CONTROL_BORDER,
].join(" ");

/** A text or number input in the forms' style. */
export const INPUT = [
  "h-9 w-full rounded-control border bg-canvas px-2.5 text-fg text-sm outline-none transition-[border-color,box-shadow] placeholder:text-fg-subtle focus:border-accent focus:ring-2 focus:ring-accent/30 disabled:opacity-60 aria-invalid:border-crit",
  CONTROL_BORDER,
].join(" ");

/** Focus the first field marked invalid, after Solid has applied the errors to the controls. */
export function focusFirstInvalid(form: HTMLFormElement | null | undefined) {
  setTimeout(() => {
    const invalid = form?.querySelector<HTMLElement>('[aria-invalid="true"]');
    invalid?.focus();
  }, 0);
}

/**
 * A labelled control in a form: the label above, a hint or an error below. The first input,
 * select or textarea inside gets a generated id when it has none, `aria-describedby` pointing at
 * the note, and `aria-invalid` while an error shows; the error is announced as an alert.
 */
export function FormField(props: {
  label: string;
  for?: string;
  hint?: string | undefined;
  error?: string | undefined;
  children: JSX.Element;
  class?: string;
}) {
  const generated = createUniqueId();
  const id = () => props.for ?? generated;
  const noteId = () => `${id()}-note`;
  const [root, setRoot] = createSignal<HTMLDivElement>();
  let label: HTMLLabelElement | undefined;

  createEffect(
    () => ({ root: root(), error: props.error, hint: props.hint, id: id() }),
    ({ root, error, hint, id }) => {
      if (!root) return;
      const control = root.querySelector<HTMLElement>("input, select, textarea");
      if (!control) return;
      if (!control.id) control.id = id;
      if (label) label.htmlFor = control.id;
      const note = error ?? hint;
      if (note) control.setAttribute("aria-describedby", `${id}-note`);
      else control.removeAttribute("aria-describedby");
      if (error) control.setAttribute("aria-invalid", "true");
      else control.removeAttribute("aria-invalid");
    },
  );

  return (
    <div ref={setRoot} class={["flex min-w-0 flex-col gap-1.5", props.class]}>
      <label ref={label} for={id()} class="font-medium text-fg text-sm">
        {props.label}
      </label>
      {props.children}
      <Show when={props.error ?? props.hint}>
        {(text) => (
          <p
            id={noteId()}
            role={props.error ? "alert" : undefined}
            class={["text-xs", props.error ? "text-crit-text" : "text-fg-subtle"]}
          >
            {text()}
          </p>
        )}
      </Show>
    </div>
  );
}
