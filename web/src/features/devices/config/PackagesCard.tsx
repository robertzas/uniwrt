import { createEffect, createSignal, For, Show, untrack } from "solid-js";
import type { ManagedPackage } from "../../../api/gen/ManagedPackage";
import type { Node } from "../../../api/gen/Node";
import { errorText } from "../../../lib/api";
import { saveSite, useSite } from "../../../lib/site";
import { Button } from "../../../ui/Button";
import { Card, CardHeader } from "../../../ui/Card";
import { Checkbox } from "../../../ui/Checkbox";
import { QueryError } from "../../../ui/QueryError";
import { showToast } from "../../../ui/Toast";
import * as strings from "../strings";
import { changeOf, GATEWAY_ONLY, managedOf, PACKAGES, RENDERED, withManaged } from "./packages";

const p = strings.device.packages;

/**
 * The UCI packages the node lets uniwrt own (D-011), saved as the site's next revision; the site
 * is read again whenever the latest revision changes.
 */
export function PackagesCard(props: { node: Node; admin: boolean }) {
  const site = useSite();
  const saved = () => (site.isSuccess ? managedOf(site.data.config, props.node.id) : []);
  const [chosen, setChosen] = createSignal<readonly ManagedPackage[]>([]);
  const [saving, setSaving] = createSignal(false);
  // Only a real change of the stored managed list resets the checkboxes; a site refetch that
  // carries the same list leaves unsaved edits alone.
  let lastKey: string | undefined;
  createEffect(
    () => `${props.node.id}:${JSON.stringify(saved())}`,
    (key) => {
      if (key === lastKey) return;
      lastKey = key;
      setChosen(untrack(saved));
    },
  );
  const change = () => changeOf(saved(), chosen());
  const changed = () => change().added.length > 0 || change().removed.length > 0;

  /** Why `name` can't be chosen here, if it can't: render doesn't write it (on this node). */
  const unavailable = (name: ManagedPackage) =>
    !RENDERED.includes(name)
      ? p.later
      : GATEWAY_ONLY.includes(name) && props.node.role !== "gateway"
        ? p.gatewayOnly
        : undefined;

  const toggle = (name: ManagedPackage, on: boolean) =>
    setChosen((current) => (on ? [...current, name] : current.filter((other) => other !== name)));

  const save = async () => {
    setSaving(true);
    try {
      const { added, removed } = change();
      // saveSite reads the latest document (and retries once after a 409) before editing.
      const view = await saveSite(
        (config) => withManaged(config, props.node.id, chosen()),
        p.message(props.node.name, added, removed),
      );
      showToast({ title: p.saved(view.revision.id), description: p.savedHint, tone: "ok" });
    } catch (err) {
      showToast({ title: p.failed, description: errorText(err), tone: "crit" });
    } finally {
      setSaving(false);
    }
  };

  return (
    <Card>
      <CardHeader title={p.title} description={p.description} />
      <Show
        when={site.isSuccess}
        fallback={
          <Show
            when={!site.isError}
            fallback={
              <QueryError
                compact
                description={errorText(site.error)}
                onRetry={() => void site.refetch()}
              />
            }
          >
            <p role="status" class="px-4 pb-4 text-fg-subtle text-sm">
              {p.loading}…
            </p>
          </Show>
        }
      >
        <div class="flex flex-col gap-3 px-4 pb-4">
          <ul class="grid gap-x-6 gap-y-2.5 sm:grid-cols-2">
            <For each={PACKAGES}>
              {(name) => (
                <li>
                  <Checkbox
                    label={name}
                    hint={[p.names[name], unavailable(name)].filter(Boolean).join(". ")}
                    checked={chosen().includes(name)}
                    disabled={
                      !props.admin ||
                      saving() ||
                      // A package chosen where it can't be stays clearable.
                      (unavailable(name) !== undefined && !chosen().includes(name))
                    }
                    onChange={(on) => toggle(name, on)}
                  />
                </li>
              )}
            </For>
          </ul>
          <Show when={props.node.mode === "observe" && chosen().length > 0}>
            <p class="text-fg-subtle text-sm">{p.observeNote}</p>
          </Show>
          <Show when={props.admin}>
            <div class="flex justify-end gap-2">
              <Button
                variant="ghost"
                size="sm"
                disabled={!changed() || saving()}
                onClick={() => setChosen(saved())}
              >
                {p.reset}
              </Button>
              <Button variant="primary" size="sm" disabled={!changed() || saving()} onClick={save}>
                {p.save}
              </Button>
            </div>
          </Show>
        </div>
      </Show>
    </Card>
  );
}
