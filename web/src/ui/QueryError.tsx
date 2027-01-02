import { RotateCw, TriangleAlert } from "lucide";
import { Show } from "solid-js";
import * as strings from "../lib/strings";
import { Button } from "./Button";
import { Icon } from "./Icon";

/** A dead-end query error in place of a page or card's body, with a retry action. */
export function QueryError(props: {
  /** The server's explanation, when it has one. */
  description?: string | undefined;
  /** Called by the Retry button; omitted when retrying cannot help. */
  onRetry?: (() => void) | undefined;
  /** A compact note for a card rather than a whole page. */
  compact?: boolean;
  class?: string;
}) {
  return (
    <div
      role="alert"
      class={[
        "flex flex-col items-center gap-3 text-center",
        props.compact ? "px-4 py-5" : "py-16",
        props.class,
      ]}
    >
      <Icon icon={TriangleAlert} class="size-5 shrink-0 text-crit-text" />
      <div>
        <p class="font-medium text-fg text-sm">{strings.page.error.title}</p>
        <p class="mt-1 text-fg-muted text-sm">
          {props.description || strings.page.error.description}
        </p>
      </div>
      <Show when={props.onRetry}>
        {(retry) => (
          <Button size="sm" icon={RotateCw} onClick={() => retry()()}>
            {strings.page.error.retry}
          </Button>
        )}
      </Show>
    </div>
  );
}
