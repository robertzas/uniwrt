import { createMemo, createSignal, For, Show, untrack } from "solid-js";
import type { Network } from "../../api/gen/Network";
import type { SiteView } from "../../api/gen/SiteView";
import { ApiError, errorText } from "../../lib/api";
import { saveSite } from "../../lib/site";
import * as strings from "../../lib/strings";
import { Button } from "../../ui/Button";
import { confirmDiscard, Dialog, DialogFooter } from "../../ui/Dialog";
import { focusFirstInvalid } from "../../ui/FormField";
import { focusOnMount } from "../../ui/focus";
import { RequestError } from "../../ui/JobOutcome";
import { SavedRevision } from "../../ui/SavedRevision";
import { ApplyNote } from "./ApplyNote";
import {
  type DraftErrors,
  draftOf,
  errorsOfIssues,
  type NetworkDraft,
  networkOf,
  usesOf,
  withNetwork,
} from "./draft";
import { NetworkForm } from "./NetworkForm";

const t = strings.networks.editor;

/**
 * A network's editor (network.md, Networks): its fields (`NetworkForm`) in a dialog. A save is the site's next revision; the server's issues come
 * back on their fields.
 */
export function NetworkEditor(props: {
  view: SiteView;
  network: Network;
  isNew: boolean;
  nodeName: (id: number) => string;
  onClose: () => void;
  /** Called with the saved site instead of showing the saved revision (the setup wizard). */
  onSaved?: (view: SiteView) => void;
}) {
  const [draft, setDraft] = createSignal<NetworkDraft>(untrack(() => draftOf(props.network)));
  const initial = untrack(() => draftOf(props.network));
  const dirty = () => JSON.stringify(draft()) !== JSON.stringify(initial);
  const [errors, setErrors] = createSignal<DraftErrors>({});
  const [other, setOther] = createSignal<string[]>([]);
  const [failure, setFailure] = createSignal<string>();
  const [busy, setBusy] = createSignal(false);
  const [saved, setSaved] = createSignal<number>();
  const [deleting, setDeleting] = createSignal(false);
  const others = () => props.view.config.networks.filter((n) => n.id !== props.network.id);
  const isDefault = () => props.network.purpose === "default";
  const uses = createMemo(() =>
    props.isNew ? [] : usesOf(props.view.config, props.network.id, props.nodeName),
  );
  const change = (next: Partial<NetworkDraft>) => {
    setDraft((now) => ({ ...now, ...next }));
    setErrors({});
    setOther([]);
  };

  const store = async (edit: Network | { remove: string }, message: string) => {
    setBusy(true);
    setFailure(undefined);
    try {
      const view = await saveSite((config) => withNetwork(config, edit), message);
      if (props.onSaved) props.onSaved(view);
      else setSaved(view.revision.id);
    } catch (err) {
      if (err instanceof ApiError && err.issues.length > 0) {
        const mapped = errorsOfIssues(
          err.issues.filter((issue) => issue.severity === "error"),
          draft().id.trim(),
          draft().reservations,
        );
        setErrors(mapped.errors);
        setOther(mapped.other);
        setFailure(err.message);
      } else {
        setFailure(errorText(err));
      }
    } finally {
      setBusy(false);
    }
  };

  const save = () => {
    const mesh = props.view.config.mesh;
    const backhaul = mesh.enabled ? mesh.wired_vlan : undefined;
    const { network, errors: found } = networkOf(draft(), others(), props.isNew, backhaul);
    if (!network) {
      setErrors(found);
      return;
    }
    void store(
      network,
      props.isNew ? strings.networks.editor.messageNew(network.name) : t.message(network.name),
    );
  };

  const canClose = () =>
    confirmDiscard({
      busy: busy(),
      dirty: saved() === undefined && dirty(),
      message: t.discard,
    });

  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) props.onClose();
      }}
      confirmClose={canClose}
      title={props.isNew ? t.titleNew : t.title(props.network.name)}
      size="lg"
    >
      <Show
        when={saved() === undefined}
        fallback={
          <div class="flex flex-col gap-4 px-5 pb-5">
            <SavedRevision revision={saved() ?? 0} />
            <DialogFooter>
              <Button
                onClick={() => {
                  if (canClose()) props.onClose();
                }}
              >
                {t.close}
              </Button>
            </DialogFooter>
          </div>
        }
      >
        <form
          class="flex flex-col gap-6 px-5 pt-1 pb-5"
          onSubmit={(event) => {
            event.preventDefault();
            const form = event.currentTarget;
            save();
            focusFirstInvalid(form);
          }}
        >
          <NetworkForm
            draft={draft()}
            errors={errors()}
            network={props.network}
            isNew={props.isNew}
            config={props.view.config}
            change={change}
          />
          <Show when={props.isNew}>
            <ApplyNote
              purpose={draft().purpose}
              vlan={draft().vlan}
              firstVlan={!others().some((network) => network.vlan !== null)}
            />
          </Show>
          <Show when={failure()}>
            <div class="flex flex-col gap-1">
              <RequestError text={failure()} />
              <For each={other()}>
                {(message) => <p class="text-crit-text text-xs">{message}</p>}
              </For>
            </div>
          </Show>
          <Show when={deleting()}>
            <div
              class="rounded-control border border-crit/40 bg-crit/10 px-3 py-2.5 text-sm"
              role="alert"
            >
              <Show when={uses().length === 0} fallback={<p>{t.used(uses().join(", "))}</p>}>
                <p>{t.confirmDelete(props.network.name)}</p>
                <div class="mt-2 flex gap-2">
                  <Button
                    size="sm"
                    variant="primary"
                    ref={focusOnMount}
                    disabled={busy()}
                    onClick={() =>
                      void store({ remove: props.network.id }, t.messageDelete(props.network.name))
                    }
                  >
                    {t.delete}
                  </Button>
                  <Button size="sm" variant="ghost" onClick={() => setDeleting(false)}>
                    {t.cancel}
                  </Button>
                </div>
              </Show>
            </div>
          </Show>
          <DialogFooter>
            <Show when={!props.isNew && !isDefault() && !deleting()}>
              <Button variant="ghost" onClick={() => setDeleting(true)} disabled={busy()}>
                {t.delete}
              </Button>
            </Show>
            <span class="flex-1" />
            <Button
              variant="ghost"
              onClick={() => {
                if (canClose()) props.onClose();
              }}
              disabled={busy()}
            >
              {t.cancel}
            </Button>
            <Button type="submit" variant="primary" disabled={busy()}>
              {t.save}
            </Button>
          </DialogFooter>
        </form>
      </Show>
    </Dialog>
  );
}
