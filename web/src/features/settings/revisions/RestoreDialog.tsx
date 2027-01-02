import { useNavigate } from "@solidjs/router";
import { createEffect, createSignal, onCleanup, Show } from "solid-js";
import { api, errorText } from "../../../lib/api";
import * as strings from "../../../lib/strings";
import { Button } from "../../../ui/Button";
import { Dialog, DialogFooter } from "../../../ui/Dialog";
import { JobSuccessNote, RequestError } from "../../../ui/JobOutcome";

const t = strings.settings.revisions.restore;

/**
 * Restoring revision `id` (lifecycle.md, Desired state & revisions): confirmed, it becomes the
 * next revision on `base` (the latest), and the dialog then offers its review and apply.
 */
export function RestoreDialog(props: {
  id: number;
  base: number;
  open: boolean;
  onOpenChange: (open: boolean) => void;
}) {
  const navigate = useNavigate();
  const [sending, setSending] = createSignal(false);
  const [error, setError] = createSignal<string>();
  const [restored, setRestored] = createSignal<number>();
  // Answers from an earlier open (or an unmounted dialog) never touch the current state.
  let attempt = 0;
  onCleanup(() => {
    attempt += 1;
  });
  createEffect(
    () => props.open,
    (open) => {
      if (!open) return;
      attempt += 1;
      setSending(false);
      setError(undefined);
      setRestored(undefined);
    },
  );

  const close = (open: boolean) => {
    if (!open && sending()) return;
    if (!open) {
      attempt += 1;
      setError(undefined);
      setRestored(undefined);
    }
    props.onOpenChange(open);
  };

  const restore = async () => {
    const current = ++attempt;
    setSending(true);
    setError(undefined);
    try {
      const view = await api.revisions.restore(props.id, { base: props.base });
      if (current === attempt) setRestored(view.revision.id);
    } catch (err) {
      if (current === attempt) setError(`${t.failed}: ${errorText(err) ?? ""}`);
    } finally {
      if (current === attempt) setSending(false);
    }
  };

  return (
    <Dialog
      open={props.open}
      onOpenChange={close}
      confirmClose={() => !sending()}
      title={t.title(props.id)}
      description={t.body}
    >
      <div class="flex flex-col gap-3 px-5 pt-2 pb-5">
        <RequestError text={error()} />
        <Show
          when={restored()}
          fallback={
            <DialogFooter>
              <Button variant="ghost" disabled={sending()} onClick={() => close(false)}>
                {t.cancel}
              </Button>
              <Button variant="primary" disabled={sending()} onClick={restore}>
                {t.confirm}
              </Button>
            </DialogFooter>
          }
        >
          {(as) => (
            <>
              <JobSuccessNote text={t.done(props.id, as())} />
              <DialogFooter>
                <Button variant="ghost" onClick={() => close(false)}>
                  {strings.common.close}
                </Button>
                <Button variant="primary" onClick={() => navigate("/changes")}>
                  {t.review}
                </Button>
              </DialogFooter>
            </>
          )}
        </Show>
      </div>
    </Dialog>
  );
}
