import { createEffect, createSignal, untrack } from "solid-js";
import { ApiError, api } from "../../lib/api";
import { Button } from "../../ui/Button";
import { confirmDiscard, Dialog, DialogFooter } from "../../ui/Dialog";
import { TextField } from "../../ui/TextField";
import { showToast } from "../../ui/Toast";
import * as strings from "./strings";

const r = strings.client.renameDialog;

/** Gives the client an alias (or takes it away); the live view shows the new name. */
export function RenameDialog(props: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  mac: string;
  alias: string | null;
  placeholder: string;
}) {
  const [name, setName] = createSignal("");
  const [error, setError] = createSignal<string>();
  const [saving, setSaving] = createSignal(false);
  // Seed the field when the dialog opens (not on a live alias update while it is open).
  createEffect(
    () => props.open,
    (open, wasOpen) => {
      if (open && !wasOpen) {
        setName(untrack(() => props.alias ?? ""));
        setError(undefined);
      }
    },
  );
  const save = async (event: SubmitEvent) => {
    event.preventDefault();
    setSaving(true);
    try {
      await api.clients.rename(props.mac, { alias: name().trim() || null });
      showToast({ title: r.saved, tone: "ok" });
      props.onOpenChange(false);
    } catch (err) {
      setError(err instanceof ApiError ? err.message : r.failed);
    } finally {
      setSaving(false);
    }
  };
  const dirty = () => name() !== (props.alias ?? "");
  const canClose = () =>
    confirmDiscard({ busy: saving(), dirty: dirty(), message: strings.common.discard });
  const close = () => {
    if (canClose()) props.onOpenChange(false);
  };
  return (
    <Dialog
      open={props.open}
      onOpenChange={props.onOpenChange}
      confirmClose={canClose}
      title={r.title}
      description={r.description}
    >
      <form class="flex flex-col gap-4 px-5 pt-2 pb-5" onSubmit={save}>
        <TextField
          label={r.label}
          value={name()}
          onInput={setName}
          hint={r.hint}
          error={error()}
          autofocus
        />
        <DialogFooter>
          <Button type="button" variant="ghost" onClick={close}>
            {r.cancel}
          </Button>
          <Button type="submit" variant="primary" disabled={saving()}>
            {r.save}
          </Button>
        </DialogFooter>
      </form>
    </Dialog>
  );
}
