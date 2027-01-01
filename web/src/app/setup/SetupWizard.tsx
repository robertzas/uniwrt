import { useNavigate, useSearchParams } from "@solidjs/router";
import { useQuery } from "@tanstack/solid-query";
import { CircleHelp } from "lucide";
import {
  createEffect,
  createMemo,
  createSignal,
  For,
  Match,
  Show,
  Switch,
  snapshot,
  untrack,
  useContext,
} from "solid-js";
import type { Band } from "../../api/gen/Band";
import type { NodeSummary } from "../../api/gen/NodeSummary";
import type { Preset } from "../../api/gen/Preset";
import type { SiteConfig } from "../../api/gen/SiteConfig";
import type { SiteView } from "../../api/gen/SiteView";
import { createWanForm } from "../../features/internet/wanForm";
import { type DraftErrors, errorsOfIssues } from "../../features/networks/draft";
import { ApiError, api, errorText } from "../../lib/api";
import { countryOfLocale } from "../../lib/countries";
import { helpHref } from "../../lib/help";
import { createJobsView } from "../../lib/jobs";
import { LiveContext } from "../../lib/live";
import { safeData } from "../../lib/query";
import { SessionContext } from "../../lib/session";
import { saveSite } from "../../lib/site";
import * as strings from "../../lib/strings";
import { Button } from "../../ui/Button";
import { Card } from "../../ui/Card";
import { Icon } from "../../ui/Icon";
import { RequestError } from "../../ui/JobOutcome";
import { createStaging, ShownContext, StagingContext } from "../../ui/staging";
import { CONTROL_BORDER } from "../../ui/tokens";
import { Wordmark } from "../../ui/Wordmark";
import { SecurityStep, ServicesStep, SystemStep } from "./CardSteps";
import { DevicesStep } from "./DevicesStep";
import { InternetStep } from "./InternetStep";
import { NetworksStep } from "./NetworksStep";
import {
  checkNetworks,
  checkWifi,
  type NetworksDraft,
  networksDraftOf,
  renumbers,
  routerOf,
  type WifiDraft,
  WLAN_ID,
  wifiDraftOf,
  wifiSecrets,
  withGateway,
  withMain,
  withNetworks,
  withSpace,
  withWan,
  withWifi,
  wlanBands,
} from "./plan";
import { ReviewStep } from "./ReviewStep";
import { RouterStep } from "./RouterStep";
import { bandNames, WifiStep } from "./WifiStep";

const t = strings.setup;

type Step =
  | "router"
  | "internet"
  | "networks"
  | "wifi"
  | "security"
  | "services"
  | "system"
  | "devices"
  | "review";
const STEPS: readonly Step[] = [
  "router",
  "internet",
  "networks",
  "wifi",
  "security",
  "services",
  "system",
  "devices",
  "review",
];
type CardStep = "security" | "services" | "system";
type StagedStep = "wifi" | CardStep;
const isCardStep = (step: Step): step is CardStep =>
  step === "security" || step === "services" || step === "system";
const isStagedStep = (step: Step): step is StagedStep => step === "wifi" || isCardStep(step);

/**
 * `/setup`, the gateway's setup wizard (adoption.md, Path E; D-080, D-082, D-159): a full page
 * outside the shell, opened after the admin account is created, and from the dashboard, ⌘K,
 * the adopt dialog and the gateway's page while no apply has reached a gateway. Router →
 * Internet → Networks → Wi-Fi → Security → Services → System → Devices → Review: each step's Continue
 * saves a revision (the card steps' cards save their own, and Continue what they still hold),
 * which nothing applies until the review's Apply, so leaving at any step is safe and coming back
 * (the step is in the URL) resumes from the saved site.
 */
export function SetupWizard() {
  const live = useContext(LiveContext);
  const session = useContext(SessionContext);
  const navigate = useNavigate();
  const site = useQuery(() => ({
    queryKey: ["site", "setup"],
    queryFn: ({ signal }) => api.site.get(signal),
    staleTime: 0,
    refetchOnMount: "always",
    refetchOnWindowFocus: false,
    refetchOnReconnect: false,
  }));
  const presets = useQuery(() => ({
    queryKey: ["isp-presets"],
    queryFn: ({ signal }) => api.wan.presets(signal),
    staleTime: Number.POSITIVE_INFINITY,
  }));
  const [done, setDone] = createSignal(false);
  // Seed the wizard once from the fresh read: later reads (a background refetch) must not
  // dispose its steps and lose their drafts, nor replace them with an error card.
  const [seed, setSeed] = createSignal<{ view: SiteView; list: readonly Preset[] }>();
  createEffect(
    () => {
      if (seed()) return undefined;
      const view = safeData(site);
      const list = safeData(presets);
      return view && list && site.isFetchedAfterMount && !site.isFetching
        ? { view, list }
        : undefined;
    },
    (ready) => {
      if (ready) setSeed(ready);
    },
  );
  const failed = () => seed() === undefined && (site.isError || presets.isError);
  createEffect(
    () => t.title,
    (title) => {
      document.title = `${title} · ${strings.appName}`;
    },
  );

  return (
    <main class="flex min-h-dvh flex-col items-center bg-canvas px-4 py-8 sm:py-12">
      <div class="flex w-full max-w-3xl flex-col gap-6">
        <header class="flex flex-wrap items-center justify-between gap-3">
          <Wordmark />
          <div class="flex items-center gap-2">
            <a
              href={helpHref({
                chapter: "getting-started",
                anchor: "set-up-your-internet-router",
              })}
              class="inline-flex h-8 items-center gap-1.5 rounded-control px-2.5 font-medium text-fg-muted text-sm hover:bg-raised hover:text-fg focus-visible:outline-2 focus-visible:outline-accent"
            >
              <Icon icon={CircleHelp} class="size-4" />
              {t.help}
            </a>
            <Show when={!done()}>
              <Button variant="ghost" size="sm" onClick={() => navigate("/")}>
                {t.skip}
              </Button>
            </Show>
          </div>
        </header>
        <div>
          <h1 class="font-semibold text-2xl tracking-tight">{t.title}</h1>
          <p class="mt-1.5 max-w-2xl text-fg-muted text-sm leading-relaxed">{t.description}</p>
        </div>
        <Switch>
          <Match when={session.user.role !== "admin"}>
            <Card class="p-6">
              <p class="text-fg-muted text-sm">{t.adminsOnly}</p>
            </Card>
          </Match>
          <Match when={failed()}>
            <Card class="flex flex-col items-start gap-3 p-6">
              <RequestError text={t.loadFailed} />
              <Button
                variant="secondary"
                onClick={() => {
                  void site.refetch();
                  void presets.refetch();
                }}
              >
                {t.retry}
              </Button>
            </Card>
          </Match>
          <Match when={live.fleet.ready && seed()}>
            {(data) => (
              <Steps site={data().view} presets={data().list} onDone={() => setDone(true)} />
            )}
          </Match>
          <Match when={true}>
            <Card class="p-6">
              <div role="status" aria-live="polite" class="flex flex-col gap-3">
                <span class="sr-only">{strings.auth.loading}</span>
                <span
                  class="block h-24 animate-pulse rounded-control bg-raised"
                  aria-hidden="true"
                />
              </div>
            </Card>
          </Match>
        </Switch>
      </div>
    </main>
  );
}

/** The browser's time zone, for a site that still has the default. */
function browserZone(current: string): string | undefined {
  if (current !== "UTC") return undefined;
  const zone = Intl.DateTimeFormat().resolvedOptions().timeZone;
  return zone && zone !== "UTC" ? zone : undefined;
}

/** The wizard's steps, mounted once the site and the presets are read: its drafts start there. */
function Steps(props: { site: SiteView; presets: readonly Preset[]; onDone: () => void }) {
  const live = useContext(LiveContext);
  const navigate = useNavigate();
  const [jobs, addJobs] = createJobsView(live);
  const config = untrack(() => snapshot(props.site.config));
  const stored = (path: string) =>
    untrack(() => props.site.secrets.some((s) => s.path === path && s.set));
  const storedPassword = stored("wan/password");
  const storedWifi = stored("wlans/home/passphrase");

  const gateway = (): NodeSummary | undefined =>
    live.fleet.nodes.find((node) => node.role === "gateway");
  const [params, setParams] = useSearchParams<{ step?: string }>();
  // A step past the router needs it managed; until then the wizard stays at the router.
  const step = (): Step => {
    // The Networks step was Addresses (M9.8a).
    const named = params.step === "addresses" ? "networks" : params.step;
    const asked = STEPS.find((s) => s === named) ?? "router";
    return gateway()?.mode === "managed" ? asked : "router";
  };
  const setStep = (next: Step) => setParams({ step: next === "router" ? undefined : next });
  const form = createWanForm({
    current: config.wan,
    storedPassword,
    presets: () => props.presets,
    jobs,
    addJobs,
  });
  /** The latest site the wizard read or saved: the networks the editor added, say. */
  const [view, setView] = createSignal<SiteView>(untrack(() => props.site));
  /** Keeps the newer of what it holds and `read`, so a slow answer never undoes a newer one. */
  const setLatest = (read: SiteView) =>
    setView((held) => (read.revision.id > held.revision.id ? read : held));
  /** The site read again: the saves the embedded cards make move it. */
  const refresh = () =>
    api.site.get().then(setLatest, () => {
      // Kept as it is: the next save, step or head change reads it again.
    });
  // Read outside solid-query: on Solid 2 a query's state can sit in a transition that never
  // settles, which held everything built from it (the review's rows stayed empty).
  createEffect(
    () => live.config.head?.id,
    (id) => {
      if (id !== undefined) void refresh();
    },
  );
  // Each card step (and the Wi-Fi step's mesh and bands cards) keeps its own staging, so going
  // back and forth keeps its drafts and Continue saves the cards of the step it leaves.
  const cardStaging: Record<StagedStep, ReturnType<typeof createStaging>> = {
    wifi: createStaging(),
    security: createStaging(),
    services: createStaging(),
    system: createStaging(),
  };
  /** The edits that step's cards hold, saved; throws when one is refused (the card says why). */
  const saveCards = async (which: StagedStep) => {
    if (!(await cardStaging[which].saveHeld())) throw new Error(t.held);
    // The next step reads what they saved, the socket's word on it or not.
    setLatest(await api.site.get());
  };
  /** Steps whose wizard-level draft differs from what was last saved. */
  const [dirtySteps, setDirtySteps] = createSignal<ReadonlySet<Step>>(new Set());
  const markDirty = (which: Step) =>
    setDirtySteps((now) => (now.has(which) ? now : new Set([...now, which])));
  const markClean = (which: Step) =>
    setDirtySteps((now) => {
      if (!now.has(which)) return now;
      const next = new Set(now);
      next.delete(which);
      return next;
    });
  const [wanSaved, setWanSaved] = createSignal(untrack(() => JSON.stringify(form.draft())));
  const internetDirty = () => JSON.stringify(form.draft()) !== wanSaved();
  /** Whether a step not currently shown has unsaved edits worth saving on a forward jump. */
  const stepDirty = (which: Step): boolean => {
    switch (which) {
      case "internet":
        return internetDirty();
      case "networks":
        return dirtySteps().has(which);
      case "wifi":
        return dirtySteps().has("wifi") || cardStaging.wifi.hasHeld();
      case "security":
      case "services":
      case "system":
        return cardStaging[which].hasHeld();
      case "router":
      case "devices":
      case "review":
        return false;
    }
  };
  const [networks, setNetworks] = createSignal<NetworksDraft>(networksDraftOf(config));
  /** The Networks step's errors show once it was saved; the server's until the next change. */
  const [networksTried, setNetworksTried] = createSignal(false);
  const [networkIssues, setNetworkIssues] = createSignal<DraftErrors>({});
  const networkErrors = (): DraftErrors => ({
    ...(networksTried() ? checkNetworks(networks(), view().config).errors : {}),
    ...networkIssues(),
  });
  const [wifi, setWifi] = createSignal<WifiDraft>(
    wifiDraftOf(config, countryOfLocale(navigator.language)),
  );
  const [wifiTried, setWifiTried] = createSignal(false);
  // A refreshed or saved site updates a step's draft while it has no unsaved edits of its own.
  createEffect(
    () => {
      const latest = view().config;
      return {
        networks:
          dirtySteps().has("networks") || networksTried() ? undefined : networksDraftOf(latest),
        wifi:
          dirtySteps().has("wifi") || wifiTried()
            ? undefined
            : wifiDraftOf(latest, countryOfLocale(navigator.language)),
      };
    },
    ({ networks: nextNetworks, wifi: nextWifi }) => {
      if (nextNetworks) setNetworks(nextNetworks);
      if (nextWifi) setWifi(nextWifi);
    },
  );
  const [zone, setZone] = createSignal(browserZone(config.site.timezone));
  const [picking, setPicking] = createSignal(config.wan.preset === null);
  // Staged steps stay mounted (hidden) once visited, so Back keeps what their cards hold.
  const initialStep = untrack(step);
  const [visitedStaged, setVisitedStaged] = createSignal<ReadonlySet<StagedStep>>(
    new Set(isStagedStep(initialStep) ? [initialStep] : []),
  );
  createEffect(
    () => step(),
    (current) => {
      if (!isStagedStep(current)) return;
      setVisitedStaged((now) => (now.has(current) ? now : new Set([...now, current])));
    },
  );

  // The router's radios, read until its first facts are in.
  const detail = useQuery(() => ({
    queryKey: ["setup-gateway", gateway()?.id] as const,
    queryFn: ({ queryKey, signal }) => api.nodes.get(queryKey[1] ?? 0, signal),
    enabled: gateway() !== undefined,
    refetchInterval: (query) => (query.state.data?.facts ? false : 2000),
  }));
  const radios = createMemo<Band[]>(
    () => safeData(detail)?.facts?.radios.map((radio) => radio.band) ?? [],
  );
  const bands = createMemo(() => wlanBands(radios()));
  const factsLoaded = () =>
    detail.isSuccess && detail.data?.facts !== null && detail.data?.facts !== undefined;
  const chosenWifi = () => (bands().length > 0 && wifi().enabled ? wifi() : undefined);

  /** The main network as saved: what the review shows and the apply carries. */
  const savedMain = () => view().config.networks.find((network) => network.purpose === "default");

  const rows = (): [string, string][] => {
    const config = view().config;
    const lan = routerOf(savedMain()?.ipv4?.address ?? "");
    const home = bands().length > 0 ? config.wlans.find((wlan) => wlan.id === WLAN_ID) : undefined;
    const chosen = home && { ssid: home.ssid, country: config.site.country ?? "" };
    const preset = config.wan.preset
      ? props.presets.find((p) => p.id === config.wan.preset)
      : undefined;
    const others = config.networks
      .filter((network) => network.purpose !== "default")
      .map((network) =>
        [
          network.name,
          network.vlan === null ? strings.networks.untagged : strings.networks.vlan(network.vlan),
          network.ipv4?.address,
        ]
          .filter(Boolean)
          .join(" · "),
      );
    const router = gateway();
    const out: [string, string][] = [
      [t.review.router, [router?.name, router?.model].filter(Boolean).join(" · ")],
      [t.review.internet, preset ? `${preset.name} · ${preset.variant}` : strings.internet.custom],
      [t.review.main, lan ? t.review.addressesOf(lan.subnet, lan.router) : ""],
      [t.review.others, others.length > 0 ? others.join("\n") : t.review.noOthers],
      [
        t.review.wifi,
        chosen ? t.review.wifiOn(chosen.ssid, bandNames(bands()), chosen.country) : t.review.noWifi,
      ],
    ];
    const wlans = config.wlans.filter((wlan) => !chosen || wlan.id !== WLAN_ID);
    if (wlans.length > 0) {
      out.push([t.review.otherWifi, wlans.map((wlan) => wlan.ssid).join("\n")]);
    }
    out.push([t.review.system, t.review.site(config.site.name, config.site.timezone)]);
    const aps = live.fleet.nodes.filter((node) => node.role !== "gateway");
    out.push([
      t.review.aps,
      aps.length > 0
        ? aps
            .map((node) =>
              t.review.device(node.name, strings.devices.role[node.role], node.mode === "managed"),
            )
            .join("\n")
        : t.review.noDevices,
    ]);
    return out;
  };

  /**
   * Saves what one step holds, validating first: nothing advances on a jump past a step while its
   * drafts are unsaved or refused. Resolves false when that step refuses to save.
   */
  const saveStepAt = async (which: Step): Promise<boolean> => {
    switch (which) {
      case "router":
        await saveRouter();
        return true;
      case "internet": {
        const wan = form.outcome(true);
        if (!wan) return false;
        await persist((c) => withWan(c, wan), form.secrets());
        setWanSaved(JSON.stringify(form.draft()));
        return true;
      }
      case "networks": {
        const saved = (await saveNetworks()) !== undefined;
        if (saved) markClean("networks");
        return saved;
      }
      case "wifi": {
        setWifiTried(true);
        // The router's radios decide whether there is a main WLAN: wait for its facts before
        // deciding there are none and leaving the typed credentials behind.
        if (!factsLoaded()) {
          const again = await detail.refetch();
          if (!again.isSuccess || !again.data?.facts) {
            setSaveError(errorText(again.error) ?? t.wifi.loadFailed);
            return false;
          }
        }
        if (bands().length > 0 && Object.keys(checkWifi(wifi(), storedWifi)).length > 0) {
          return false;
        }
        // The Wi-Fi step's cards stay mounted hidden: save their drafts too.
        if (cardStaging.wifi.hasHeld()) await saveCards("wifi");
        // A router without radios leaves its WLAN as the site has it.
        if (bands().length > 0) {
          await persist((c) => withWifi(c, chosenWifi(), bands()), wifiSecrets(chosenWifi()));
        }
        markClean("wifi");
        return true;
      }
      case "security":
      case "services":
      case "system":
        await saveCards(which);
        markClean(which);
        return true;
      case "devices":
      case "review":
        return true;
    }
  };

  const index = () => STEPS.indexOf(step());
  const [saving, setSaving] = createSignal(false);
  const [saveError, setSaveError] = createSignal<string>();

  /**
   * The choices saved as the site's next revision; none when they change nothing. Resolves the
   * site as saved, or as read when nothing changed.
   */
  const persist = async (
    edit: (config: SiteConfig) => SiteConfig,
    secrets?: object,
  ): Promise<SiteView> => {
    const read = await api.site.get();
    const same = JSON.stringify(edit(read.config)) === JSON.stringify(read.config);
    const view =
      !same || secrets
        ? await saveSite(edit, t.review.message, secrets as Record<string, string> | undefined)
        : read;
    setLatest(view);
    return view;
  };

  /** `work`, one at a time, its failure shown under the step; `undefined` when it failed. */
  const attempt = async <T,>(work: () => Promise<T>): Promise<T | undefined> => {
    if (saving()) return undefined;
    setSaving(true);
    setSaveError(undefined);
    try {
      return await work();
    } catch (err) {
      setSaveError(errorText(err));
      return undefined;
    } finally {
      setSaving(false);
    }
  };

  /**
   * A step link or Continue: going forward saves and validates the current step, then every
   * unsaved step it jumps over, in order, so the review always shows (and applies) what is saved;
   * going back leaves the drafts in memory.
   */
  const goTo = async (to: Step) => {
    if (saving() || to === step()) return;
    const from = index();
    const target = STEPS.indexOf(to);
    if (target < from) {
      setStep(to);
      return;
    }
    // The step that refused to save: an invalid skipped draft lands there with its errors shown.
    let failed: Step | undefined;
    const saved = await attempt(async () => {
      for (let i = from; i < target; i++) {
        const next = STEPS[i];
        if (!next) continue;
        if (i !== from && !stepDirty(next)) continue;
        failed = next;
        if (!(await saveStepAt(next))) return false;
      }
      return true;
    });
    if (saved) setStep(to);
    else if (failed && failed !== step()) setStep(failed);
  };

  /**
   * The Networks step's save: `undefined` while its checks fail (they show on the fields), and
   * the server's refusals on their fields too.
   */
  const saveNetworks = async (): Promise<SiteView | undefined> => {
    setNetworksTried(true);
    const draft = networks();
    const { network } = checkNetworks(draft, view().config);
    if (!network) return undefined;
    try {
      const saved = await persist((c) => withNetworks(c, draft.space, network));
      markClean("networks");
      return saved;
    } catch (err) {
      if (err instanceof ApiError && err.issues.length > 0) {
        const refused = err.issues.filter((issue) => issue.severity === "error");
        const { errors } = errorsOfIssues(refused, draft.main.id, draft.main.reservations);
        const space = refused.find((issue) => issue.path === "addressing/ipv4");
        setNetworkIssues(space ? { ...errors, space: space.message } : errors);
      }
      throw err;
    }
  };

  /** The Router step's save; a time zone the controller doesn't know is left out. */
  const saveRouter = async () => {
    const router = gateway();
    if (!router) return;
    try {
      await persist((c) => withGateway(c, router.id, zone()));
    } catch (err) {
      const zoneRefused =
        err instanceof ApiError && err.issues.some((issue) => issue.path === "site/timezone");
      if (!zoneRefused || zone() === undefined) throw err;
      setZone(undefined);
      await persist((c) => withGateway(c, router.id, undefined));
    }
  };

  const [announcement, setAnnouncement] = createSignal("");
  let content: HTMLDivElement | undefined;
  // A step change announces its name and moves focus to its content.
  createEffect(
    () => step(),
    (current) => {
      setAnnouncement(t.steps[current]);
      queueMicrotask(() => content?.focus({ preventScroll: true }));
    },
  );

  return (
    <>
      <ol class="flex flex-wrap gap-x-2 gap-y-1.5 text-sm" aria-label={t.title}>
        <For each={STEPS}>
          {(s, i) => (
            <li
              class={[
                "flex items-center gap-2",
                s === step() ? "font-medium text-fg" : "text-fg-subtle",
              ]}
              aria-current={s === step() ? "step" : undefined}
            >
              <Show when={i() > 0}>
                <span class="h-px w-4 bg-edge sm:w-8" aria-hidden="true" />
              </Show>
              <button
                type="button"
                disabled={saving() || (gateway()?.mode !== "managed" && s !== "router")}
                onClick={() => void goTo(s)}
                class={[
                  "inline-flex items-center gap-2 rounded-control py-0.5 text-left hover:text-fg focus-visible:outline-2 focus-visible:outline-accent disabled:cursor-default disabled:opacity-60",
                  s === step() && "text-fg",
                ]}
              >
                <span
                  class={[
                    "grid size-6 place-items-center rounded-full border text-xs tabular-nums",
                    i() < index()
                      ? "border-accent bg-accent/15 text-accent"
                      : s === step()
                        ? "border-accent text-fg"
                        : CONTROL_BORDER,
                  ]}
                  aria-hidden="true"
                >
                  {i() + 1}
                </span>
                {t.steps[s]}
              </button>
            </li>
          )}
        </For>
      </ol>
      <p role="status" aria-live="polite" class="sr-only">
        {announcement()}
      </p>
      <Card class="p-5 sm:p-7">
        <div
          ref={content}
          // Step changes move focus here.
          tabindex="-1"
          class="outline-none"
        >
          <Switch>
            <Match when={step() === "router"}>
              <RouterStep
                jobs={jobs}
                addJobs={addJobs}
                gateway={gateway()}
                onNext={() => void goTo("internet")}
                onImport={() => navigate("/settings/import")}
              />
            </Match>
            <Match when={step() === "internet"}>
              <InternetStep
                form={form}
                presets={props.presets}
                country={config.site.country ?? (wifi().country || null)}
                storedPassword={storedPassword}
                picking={picking()}
                onPicking={setPicking}
                onBack={() => void goTo("router")}
                onNext={() => void goTo("networks")}
              />
            </Match>
            <Match when={step() === "networks"}>
              <NetworksStep
                draft={networks()}
                errors={networkErrors()}
                view={view()}
                host={gateway()?.host ?? ""}
                nodeName={(id) => live.fleet.nodes.find((node) => node.id === id)?.name ?? `#${id}`}
                onSpace={(space) => {
                  markDirty("networks");
                  setNetworks((now) => withSpace(now, space));
                  setNetworkIssues({});
                }}
                onMain={(next) => {
                  markDirty("networks");
                  setNetworks((now) => withMain(now, next));
                  setNetworkIssues({});
                }}
                save={() => attempt(saveNetworks)}
                onSaved={setLatest}
                onBack={() => void goTo("internet")}
                onNext={() => void goTo("wifi")}
              />
            </Match>
            <Match when={step() === "devices"}>
              <DevicesStep
                nodes={live.fleet.nodes}
                jobs={jobs}
                addJobs={addJobs}
                onBack={() => void goTo("system")}
                onNext={() => void goTo("review")}
              />
            </Match>
            <Match when={step() === "review" && gateway()}>
              {(router) => (
                <ReviewStep
                  gateway={router()}
                  rows={rows()}
                  renumbers={renumbers(router().host, savedMain()?.ipv4?.address ?? "")}
                  jobs={jobs}
                  addJobs={addJobs}
                  onBack={() => void goTo("devices")}
                  onInternet={() => void goTo("internet")}
                  onDone={props.onDone}
                  onLeave={(to) => navigate(to)}
                />
              )}
            </Match>
          </Switch>
          <Show when={visitedStaged().has("wifi")}>
            <div hidden={step() !== "wifi"}>
              <ShownContext value={() => step() === "wifi"}>
                <StagingContext value={cardStaging.wifi.staging}>
                  <Show
                    when={factsLoaded()}
                    fallback={
                      <div class="flex flex-col items-start gap-3">
                        <Show
                          when={detail.isError}
                          fallback={
                            <p role="status" class="text-fg-muted text-sm">
                              {t.wifi.loading}
                            </p>
                          }
                        >
                          <RequestError text={errorText(detail.error) ?? t.wifi.loadFailed} />
                          <Button variant="secondary" onClick={() => void detail.refetch()}>
                            {t.retry}
                          </Button>
                        </Show>
                      </div>
                    }
                  >
                    <WifiStep
                      draft={wifi()}
                      errors={bands().length > 0 ? checkWifi(wifi(), storedWifi) : {}}
                      tried={wifiTried()}
                      stored={storedWifi}
                      bands={bands()}
                      sixGhz={radios().includes("6g")}
                      view={view()}
                      nodes={live.fleet.nodes}
                      onEdited={() => void refresh()}
                      onChange={(next) => {
                        markDirty("wifi");
                        setWifi((now) => ({ ...now, ...next }));
                      }}
                      onBack={() => void goTo("networks")}
                      onNext={() => void goTo("security")}
                    />
                  </Show>
                </StagingContext>
              </ShownContext>
            </div>
          </Show>
          <Show when={visitedStaged().has("security")}>
            <div hidden={step() !== "security"}>
              <ShownContext value={() => step() === "security"}>
                <StagingContext value={cardStaging.security.staging}>
                  <SecurityStep
                    view={view()}
                    gateway={safeData(detail)}
                    onBack={() => void goTo("wifi")}
                    onNext={() => void goTo("services")}
                  />
                </StagingContext>
              </ShownContext>
            </div>
          </Show>
          <Show when={visitedStaged().has("services")}>
            <div hidden={step() !== "services"}>
              <ShownContext value={() => step() === "services"}>
                <StagingContext value={cardStaging.services.staging}>
                  <ServicesStep
                    view={view()}
                    gateway={safeData(detail)}
                    onBack={() => void goTo("security")}
                    onNext={() => void goTo("system")}
                  />
                </StagingContext>
              </ShownContext>
            </div>
          </Show>
          <Show when={visitedStaged().has("system")}>
            <div hidden={step() !== "system"}>
              <ShownContext value={() => step() === "system"}>
                <StagingContext value={cardStaging.system.staging}>
                  <SystemStep
                    view={view()}
                    gateway={safeData(detail)}
                    onBack={() => void goTo("services")}
                    onNext={() => void goTo("devices")}
                  />
                </StagingContext>
              </ShownContext>
            </div>
          </Show>
        </div>
        <Show when={saveError()}>
          <div class="mt-4">
            <RequestError text={saveError()} />
          </div>
        </Show>
      </Card>
    </>
  );
}
