import { createSignal, For, Show } from "solid-js";
import type { RfSettings } from "../../api/gen/RfSettings";
import { errorText } from "../../lib/api";
import { clockText, nightlyTimes } from "../../lib/format";
import * as strings from "../../lib/strings";
import { Checkbox } from "../../ui/Checkbox";
import { showToast } from "../../ui/Toast";
import { CONTROL_BORDER } from "../../ui/tokens";
import type { SaveRfSettings } from "./settings";

const t = strings.rf.plan.nightly;

/**
 * The nightly optimizer (features/wifi.md, RF planner: Apply; D-115): on or off, and when its
 * two-hour window opens, local time. Viewers read them.
 */
export function Nightly(props: { settings: RfSettings; admin: boolean; save: SaveRfSettings }) {
  const [saving, setSaving] = createSignal(false);
  const save = (change: Partial<RfSettings>) => {
    setSaving(true);
    props
      .save(props.settings, change)
      .then(() => showToast({ title: t.saved, tone: "ok" }))
      .catch((error: unknown) =>
        showToast({ title: t.failed, description: errorText(error), tone: "crit" }),
      )
      .finally(() => setSaving(false));
  };
  return (
    <Show
      when={props.admin}
      fallback={
        <span class="text-fg-muted text-xs">
          {props.settings.nightly ? t.at(clockText(props.settings.nightly_at_min)) : t.off}
        </span>
      }
    >
      <div class="flex items-center gap-2" title={t.hint}>
        <Checkbox
          label={t.label}
          checked={props.settings.nightly}
          disabled={saving()}
          onChange={(nightly) => save({ nightly })}
        />
        <Show when={props.settings.nightly}>
          <label class="flex items-center gap-1.5">
            <span class="sr-only">{t.time}</span>
            <select
              class={[
                "h-7 rounded-control border bg-surface px-1.5 text-fg text-xs tabular-nums",
                CONTROL_BORDER,
              ]}
              value={String(props.settings.nightly_at_min)}
              disabled={saving()}
              onChange={(event) => save({ nightly_at_min: Number(event.currentTarget.value) })}
            >
              <For each={nightlyTimes(props.settings.nightly_at_min)}>
                {(minutes) => <option value={String(minutes)}>{clockText(minutes)}</option>}
              </For>
            </select>
          </label>
        </Show>
      </div>
    </Show>
  );
}
