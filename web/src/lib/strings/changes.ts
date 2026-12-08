import { list } from "./helpers";

/** The pending-changes tray and the review page, `/changes` (lifecycle.md, Render → diff → apply). */
export const changes = {
  title: "Review changes",
  description: "What applying the latest revision does to each device, read from them just now.",
  drift: {
    label: (n: number) =>
      `Drift: ${n} ${n === 1 ? "package changed" : "packages changed"} on the devices`,
    text: "Drift",
    title: "Drift",
    hint: "Changed on the devices after uniwrt confirmed them.",
    since: (ago: string) => `${ago} ago`,
    removed: "removed",
    review: "Review & overwrite",
  },
  viewer: {
    title: "Pending changes",
    description: (n: number) =>
      `Revision ${n} hasn't reached these managed devices yet. An admin reviews and applies it.`,
    none: {
      title: "Nothing to apply",
      description: "Every managed device runs the latest revision.",
    },
    never: "Not applied yet",
    at: (revision: number) => `Runs revision ${revision}`,
  },
  tray: {
    text: "Review changes",
    label: (count: number) =>
      `Pending changes: ${count} ${count === 1 ? "device" : "devices"} to update`,
    applying: "Applying…",
    applyingLabel: "Changes are being applied: follow them",
  },
  command: "Review and apply changes",
  loading: "Reading every managed device",
  loadingHint:
    "uniwrt logs in to each to compare what it runs with what it would render. Nothing changes yet.",
  failed: "The changes could not be planned",
  retry: "Try again",
  again: "Review again",
  stale: (head: number) =>
    `Revision ${head} was saved since this review: review again to apply it.`,
  revision: (id: number, title: string) => `Revision ${id} · ${title}`,
  by: (author: string | null, when: string) => `${author ?? "uniwrt"} · ${when}`,
  count: {
    change: (n: number) => `${n} ${n === 1 ? "device changes" : "devices change"}`,
    unchanged: (n: number) => `${n} up to date`,
    skipped: (n: number) => `${n} in observe mode`,
    refused: (n: number) => `${n} can't apply`,
  },
  apply: (id: number) => `Apply revision ${id}`,
  applying: "Starting…",
  applyFailed: "The apply could not start",
  applyHint:
    "Every device stages the change and applies it with a timer armed. Unless every device passes its checks, all of them roll back by themselves.",
  nothing: (id: number) =>
    `No device changes. Applying records that every managed device holds revision ${id}.`,
  noneManaged: {
    title: "No device is managed yet",
    description:
      "Applies leave devices in observe mode alone. Turn management on in a device's Config tab, and choose the packages uniwrt writes.",
    action: "Open the devices",
  },
  refused: {
    title: "Some devices can't take these changes",
    hint: "Nothing applies until every managed device can. Fix what is listed below, then review again.",
  },
  discard: {
    action: "Discard changes",
    title: (id: number) => `Go back to revision ${id}?`,
    body: (id: number) =>
      `Revision ${id} is what the devices hold. Its configuration becomes the next revision, so nothing is pending; the discarded changes stay in the history.`,
    confirm: "Discard changes",
    cancel: "Cancel",
    message: (id: number) => `Discarded the changes after revision ${id}`,
    done: (id: number) => `Back to revision ${id}`,
    failed: "The changes could not be discarded",
  },
  impact: {
    title: "Impact",
    wireless: (names: string) => `Wi-Fi restarts on ${names}: clients reconnect within seconds.`,
    channels: (names: string) =>
      `Radio channels move on ${names}, one device at a time: clients follow the switch, or reconnect where a radio can't announce it.`,
    network: (names: string) =>
      `The network restarts on ${names}: traffic pauses for a few seconds.`,
    dhcp: (names: string) => `DHCP and DNS restart on ${names}.`,
    firewall: (names: string) => `The firewall reloads on ${names}.`,
    system: (names: string) => `System settings change on ${names}.`,
    other: (pkg: string, names: string) => `${pkg} changes on ${names}.`,
    serviceOn: (service: string, names: string) =>
      `${service} starts on ${names}, and at every boot.`,
    serviceOff: (service: string, names: string) =>
      `${service} stops on ${names}, and no longer starts at boot.`,
    address: (name: string, from: string, to: string) =>
      `${name} moves from ${from} to ${to}; uniwrt follows it.`,
    drift: (n: number, names: string) =>
      `Overwrites ${n === 1 ? "a change" : `${n} changes`} made by hand on ${names}.`,
    warnings: (n: number) => `${n} ${n === 1 ? "warning" : "warnings"} below.`,
    rollback: (duration: string) =>
      `Safe to try: a device that isn't confirmed within ${duration} rolls back by itself.`,
    names: (names: readonly string[]) =>
      names.length > 3
        ? `${names.length} devices`
        : names.length <= 1
          ? (names[0] ?? "")
          : `${names.slice(0, -1).join(", ")} and ${names.at(-1)}`,
  },
  order: "In the order they apply",
  leftAlone: "Left alone",
  node: {
    action: {
      change: "Changes",
      unchanged: "Up to date",
      skipped: "Observe mode",
      refused: "Can't apply",
    },
    hops: (n: number) => `${n} ${n === 1 ? "hop" : "hops"} from the gateway`,
    timer: (duration: string) => `Rolls back after ${duration} unless confirmed`,
    open: (name: string) => `Open ${name}`,
    issues: "Why it can't apply",
    warnings: "Warnings",
    services: "Started at boot",
    installs: "Installs first",
    installsHint:
      "From OpenWrt's package feeds, before anything else changes; a rollback keeps them installed, their services off.",
    on: "on",
    off: "off",
    address: (from: string, to: string) => `Reached at ${to} once applied (now ${from})`,
    renumbering: (from: string, to: string) =>
      `uniwrt sits on this network: it keeps ${from} beside ${to} until uniwrt's host has an address on ${to}, then drops it`,
    renumberingHint:
      "The gateway's LAN ports go down for a few seconds so wired devices ask for a new address. uniwrt's host must get its address from the gateway's DHCP; behind a switch, renew its lease while the apply checks. Otherwise everything rolls back.",
    wanLast: "The WAN changes last, on its own: if it fails, only the WAN rolls back",
    air: "Only its radio channels change: they move after the other devices, one device at a time, without dropping clients where the radio can announce the switch",
    airHint:
      "A channel switch announcement (CSA) moves the radio and its clients follow. Where a radio can't announce it (a DFS channel that needs its radar check, Wi-Fi 7, or a device with more than access points on that radio), the device reloads its Wi-Fi instead, and its clients reconnect. The radio restarts once more, on the channel it already uses, the next time its Wi-Fi settings reload.",
    packages: (n: number) => `${n} ${n === 1 ? "package changes" : "packages change"}`,
    noPackages: "Only services change.",
    drift: (packages: readonly string[]) =>
      `Overwrites the drift of ${list(packages)}: changed on the device after uniwrt confirmed ${packages.length === 1 ? "it" : "them"}.`,
    drifted: "Drift",
    driftHint: "Changed on the device after uniwrt confirmed it; this apply rewrites it.",
    raw: {
      toggle: "Raw overrides",
      count: (n: number) => `${n} ${n === 1 ? "section" : "sections"}`,
      hint: "UCI the site keeps for this device: a whole section is written as it is; a merge sets and deletes options on its section, and a removal deletes the section. In a package uniwrt doesn't manage, they patch the device's own file.",
      whole: "Whole section",
      merged: "Merged",
      removed: "Removed",
      where: "where",
      deleted: "delete",
      secret: "secret",
      secretHint: "Sealed in the vault; the device receives the real value.",
    },
  },
  diff: {
    toggle: (pkg: string) => `The ${pkg} package`,
    added: "Added",
    removed: "Removed",
    changed: "Changed",
    moved: "Moved",
    renamed: (from: string) => `was ${from}`,
    count: (added: number, removed: number, changed: number) =>
      [
        added > 0 ? `${added} added` : "",
        removed > 0 ? `${removed} removed` : "",
        changed > 0 ? `${changed} changed` : "",
      ]
        .filter(Boolean)
        .join(" · "),
    secret: "secret",
    secretHint: "Secrets are masked here; the device receives the real value.",
    movedHint: "Its place among the sections of its type changes.",
    none: "(none)",
  },
  progress: {
    title: (id: number) => `Applying revision ${id}`,
    running:
      "You can leave this page: the apply continues, and the top bar shows it until it ends.",
    succeeded: (id: number) => `Revision ${id} is applied and confirmed.`,
    devices: "Devices",
    state: {
      pending: "Waiting",
      unchanged: "Up to date",
      skipped: "Observe mode",
      staged: "Staged",
      applied: "Applied, checking",
      verified: "Passed its checks",
      confirmed: "Confirmed",
      rolled_back: "Rolled back",
      backed_up: "Backed up",
      failed: "Failed",
    },
    history: "Open the history",
    done: { ok: (id: number) => `Revision ${id} applied`, failed: "The apply failed" },
  },
} as const;
