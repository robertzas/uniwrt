import { Router } from "lucide";
import { createEffect, createSignal, Match, onSettled, Show, Switch } from "solid-js";
import type { Job } from "../../../api/gen/Job";
import type { JobId } from "../../../api/gen/JobId";
import type { LocalGatewayView } from "../../../api/gen/LocalGatewayView";
import { api, errorText } from "../../../lib/api";
import type { JobsState } from "../../../lib/jobs";
import { Button } from "../../../ui/Button";
import { Card, CardHeader } from "../../../ui/Card";
import { Checkbox } from "../../../ui/Checkbox";
import { JobErrorNote, RequestError } from "../../../ui/JobOutcome";
import { JobSteps } from "../../../ui/JobSteps";
import * as strings from "../strings";

const l = strings.adopt.local;

/**
 * The router this controller runs on, for admins, until it is adopted (adoption.md, Path F;
 * D-166): adopted as the gateway over loopback in one click, its job's steps shown here.
 */
export function LocalCard(props: { jobs: JobsState; addJobs: (jobs: readonly Job[]) => void }) {
  const [local, setLocal] = createSignal<LocalGatewayView | null>(null);
  const [anyway, setAnyway] = createSignal(false);
  const [busy, setBusy] = createSignal(false);
  const [error, setError] = createSignal<string>();
  const [jobId, setJobId] = createSignal<JobId>();
  const job = () => {
    const id = jobId();
    return id === undefined ? undefined : props.jobs.byId[id];
  };
  const read = async (signal?: AbortSignal) => {
    try {
      setLocal(await api.adopt.local(signal));
    } catch {
      // Off OpenWrt, or unreachable for now: nothing to offer.
    }
  };
  onSettled(() => {
    const controller = new AbortController();
    void read(controller.signal);
    const onVisible = () => {
      if (!document.hidden) void read(controller.signal);
    };
    document.addEventListener("visibilitychange", onVisible);
    return () => {
      controller.abort();
      document.removeEventListener("visibilitychange", onVisible);
    };
  });
  // Once the job ends, read the router again: adopted, it leaves the card; failed, offer a retry.
  createEffect(
    () => job()?.state,
    (state) => {
      if (state === "succeeded" || state === "failed") void read();
    },
  );
  const adopt = async () => {
    setBusy(true);
    setError(undefined);
    try {
      const started = await api.adopt.startLocal(
        anyway() ? { allow_unsupported_release: true } : {},
      );
      props.addJobs([started]);
      setJobId(started.id);
    } catch (err) {
      setError(errorText(err));
    } finally {
      setBusy(false);
    }
  };
  const shown = () => {
    const found = local();
    if (!found) return undefined;
    // Once adopted, the card goes; a failed job keeps it so the retry is here.
    if (found.adopted !== null && job()?.state !== "failed") return undefined;
    return found.adopted === null || job() ? found : undefined;
  };

  return (
    <Show when={shown()}>
      {(found) => (
        <Card class="mx-auto mt-6 max-w-7xl">
          <CardHeader
            title={l.title}
            description={[found().model, found().release].filter(Boolean).join(" · ")}
          />
          <div class="flex flex-col gap-3 px-5 pb-5 text-sm">
            <Switch>
              <Match when={job()}>
                {(running) => (
                  <>
                    <JobSteps job={running()} />
                    <Show when={running().state === "failed" && running().error}>
                      {(why) => (
                        <>
                          <JobErrorNote error={why()} />
                          <div>
                            <Button
                              size="sm"
                              variant="primary"
                              icon={Router}
                              disabled={busy()}
                              onClick={() => {
                                setJobId(undefined);
                                setError(undefined);
                              }}
                            >
                              {strings.adopt.progress.retry}
                            </Button>
                          </div>
                        </>
                      )}
                    </Show>
                  </>
                )}
              </Match>
              <Match when={found().unreachable}>
                {(why) => (
                  <p class="text-fg-muted">
                    <span class="font-medium text-fg">{l.unreachable}: </span>
                    {why()}
                  </p>
                )}
              </Match>
              <Match when={true}>
                <p class="text-fg-muted">{l.description}</p>
                <Show when={found().unsupported}>
                  {(why) => (
                    <div class="flex flex-col gap-2">
                      <p class="text-fg-muted">
                        <span class="font-medium text-fg">{l.unsupported}: </span>
                        {why()}
                      </p>
                      <Checkbox label={l.anyway} checked={anyway()} onChange={setAnyway} />
                    </div>
                  )}
                </Show>
                <RequestError text={error()} />
                <div>
                  <Button
                    size="sm"
                    variant="primary"
                    icon={Router}
                    disabled={busy() || (found().unsupported !== null && !anyway())}
                    onClick={() => void adopt()}
                  >
                    {l.submit}
                  </Button>
                </div>
              </Match>
            </Switch>
          </div>
        </Card>
      )}
    </Show>
  );
}
