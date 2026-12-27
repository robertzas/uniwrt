import { createMemo, createSignal, For, Show } from "solid-js";
import type { SiteView } from "../../../api/gen/SiteView";
import { ApiError, errorText } from "../../../lib/api";
import { countries } from "../../../lib/countries";
import { saveSite, useSite } from "../../../lib/site";
import * as strings from "../../../lib/strings";
import { Button } from "../../../ui/Button";
import { Card, CardHeader } from "../../../ui/Card";
import { FormField, focusFirstInvalid, SELECT } from "../../../ui/FormField";
import { RequestError } from "../../../ui/JobOutcome";
import { QueryError } from "../../../ui/QueryError";
import { SavedRevision } from "../../../ui/SavedRevision";
import { useHeldEdit } from "../../../ui/staging";
import { TextField } from "../../../ui/TextField";
import { CertificateCard } from "./CertificateCard";
import { SchedulesCard } from "./SchedulesCard";

const t = strings.settings.site;

/** The site's settings as typed. */
export interface SiteDraft {
  name: string;
  country: string;
  timezone: string;
}

/** The IANA zones the browser knows, with `current` among them (the server has the last word). */
export function zones(current: string): string[] {
  const known =
    typeof Intl.supportedValuesOf === "function" ? Intl.supportedValuesOf("timeZone") : [];
  return [...new Set(["UTC", current, ...known])].sort((a, b) => a.localeCompare(b));
}

/**
 * Settings › Site (D-083): the site's name, its country (the radios' regulatory domain) and its
 * time zone (the devices' clocks, the schedules), then its schedules (D-138), then the controller's
 * HTTPS certificate and local CA (M9.5d). A save is the site's next revision.
 */
export function SiteTab(props: { admin: boolean }) {
  const site = useSite();
  /** The site document once it loaded; reading `site.data` after a failure would throw. */
  const siteView = () => (site.isSuccess ? site.data : undefined);
  return (
    <div class="flex flex-col gap-4">
      <Card aria-label={t.title}>
        <CardHeader title={t.title} description={t.description} />
        <Show
          when={siteView()}
          fallback={
            <div class="px-4 pb-4">
              <Show
                when={!site.isError}
                fallback={
                  <QueryError
                    compact
                    description={site.error?.message}
                    onRetry={() => void site.refetch()}
                  />
                }
              >
                <p role="status" class="text-fg-muted text-sm">
                  {t.loading}…
                </p>
              </Show>
            </div>
          }
        >
          {(view) => <SiteForm view={view()} admin={props.admin} />}
        </Show>
      </Card>
      <Show when={siteView()}>{(view) => <SchedulesCard view={view()} admin={props.admin} />}</Show>
      <CertificateCard />
    </div>
  );
}

/** The site's name, country and time zone: a save is the site's next revision. */
export function SiteForm(props: { view: SiteView; admin: boolean }) {
  const stored = (): SiteDraft => ({
    name: props.view.config.site.name,
    country: props.view.config.site.country ?? "",
    timezone: props.view.config.site.timezone,
  });
  const [edits, setEdits] = createSignal<Partial<SiteDraft>>({});
  // The setup wizard's Continue saves what this holds (D-159).
  useHeldEdit({ held: () => dirty(), save: () => save() });
  const draft = (): SiteDraft => ({ ...stored(), ...edits() });
  const [errors, setErrors] = createSignal<Partial<Record<keyof SiteDraft, string>>>({});
  const [failure, setFailure] = createSignal<string>();
  const [busy, setBusy] = createSignal(false);
  const [saved, setSaved] = createSignal<number>();
  const list = createMemo(countries);
  const zoneList = createMemo(() => zones(stored().timezone));
  const dirty = () => {
    const now = draft();
    const was = stored();
    return now.name !== was.name || now.country !== was.country || now.timezone !== was.timezone;
  };
  const change = (next: Partial<SiteDraft>) => {
    setEdits((now) => ({ ...now, ...next }));
    setErrors({});
    setSaved(undefined);
  };

  const save = async () => {
    const now = draft();
    const name = now.name.trim();
    if (name.length === 0 || name.length > 64) {
      setErrors({ name: t.nameError });
      return;
    }
    setBusy(true);
    setFailure(undefined);
    try {
      const view = await saveSite(
        (config) => ({
          ...config,
          site: { ...config.site, name, country: now.country || null, timezone: now.timezone },
        }),
        t.message,
      );
      setEdits({});
      setSaved(view.revision.id);
    } catch (err) {
      if (err instanceof ApiError && err.issues.length > 0) {
        const found: Partial<Record<keyof SiteDraft, string>> = {};
        for (const issue of err.issues.filter((issue) => issue.severity === "error")) {
          const field = issue.path.replace(/^site\//, "") as keyof SiteDraft;
          if (field in now) found[field] = issue.message;
        }
        setErrors(found);
        setFailure(err.message);
      } else {
        setFailure(errorText(err));
      }
    } finally {
      setBusy(false);
    }
  };

  return (
    <form
      class="flex flex-col gap-4 px-4 pt-1 pb-4"
      onSubmit={(event) => {
        event.preventDefault();
        const form = event.currentTarget;
        void save();
        focusFirstInvalid(form);
      }}
    >
      <div class="grid gap-4 sm:grid-cols-2">
        <TextField
          label={t.name}
          name="site-name"
          autocomplete="off"
          value={draft().name}
          onInput={(name) => change({ name })}
          error={errors().name}
          disabled={!props.admin}
        />
        <span class="hidden sm:block" />
        <FormField
          label={t.country}
          for="site-country"
          hint={t.countryHint}
          error={errors().country}
        >
          <select
            id="site-country"
            class={SELECT}
            value={draft().country}
            disabled={!props.admin}
            onChange={(event) => change({ country: event.currentTarget.value })}
          >
            <option value="">{t.pickCountry}</option>
            <For each={list()}>{(c) => <option value={c.code}>{c.name}</option>}</For>
          </select>
        </FormField>
        <FormField
          label={t.timezone}
          for="site-timezone"
          hint={t.timezoneHint}
          error={errors().timezone}
        >
          <select
            id="site-timezone"
            class={SELECT}
            value={draft().timezone}
            disabled={!props.admin}
            onChange={(event) => change({ timezone: event.currentTarget.value })}
          >
            <For each={zoneList()}>{(zone) => <option value={zone}>{zone}</option>}</For>
          </select>
        </FormField>
      </div>
      <RequestError text={failure()} />
      <Show when={saved()}>{(revision) => <SavedRevision revision={revision()} />}</Show>
      <Show when={props.admin} fallback={<p class="text-fg-subtle text-xs">{t.adminOnly}</p>}>
        <div class="flex justify-end">
          <Button type="submit" variant="primary" disabled={busy() || !dirty()}>
            {t.save}
          </Button>
        </div>
      </Show>
    </form>
  );
}
