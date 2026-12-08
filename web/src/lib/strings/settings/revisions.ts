export const importSection = {
  title: "Import from the devices",
  crumb: "Import",
  drift: {
    title: (pkg: string, name: string) => `Import the drift of ${pkg} on ${name}`,
    crumb: "Import a drift",
    description: (pkg: string, name: string) =>
      `Takes ${pkg} as ${name} holds it now into the site. Every other package of every device is read as the latest revision has it, so the changes below are the drift's alone.`,
    loading: (name: string) => `Reading ${name}`,
    ended:
      "This drift has ended (reverted, overwritten, muted or no longer managed): the import may change nothing.",
    all: "Import everything instead",
    reviewHint: "Applying it confirms the package as the device holds it, which ends the drift.",
  },
  description:
    "Reads the configuration your adopted devices hold into the site, so applying it keeps your network as it is.",
  adminOnly: {
    title: "Only admins import",
    description: "An admin reads the devices' configuration and saves it as a revision.",
  },
  loading: "Reading every adopted device",
  loadingHint:
    "uniwrt logs in to each and reads its configuration, in observe mode too. Nothing changes on them.",
  failed: "The devices could not be read",
  retry: "Try again",
  again: "Read again",
  into: (base: number) => `Into revision ${base}`,
  count: {
    imported: (n: number) => `${n} imported`,
    failed: (n: number) => `${n} failed`,
    unread: (n: number) => `${n} not read`,
    changes: (n: number) =>
      n === 0 ? "Nothing new" : `${n} ${n === 1 ? "change" : "changes"} to the site`,
  },
  ready: (next: number) =>
    `Accepting saves this as revision ${next}. Nothing changes on the devices until you review and apply it.`,
  nothing: "The site holds everything the devices hold already: there is nothing to import.",
  blocked: "Fix the errors below on the devices, then read them again.",
  message: "Revision message",
  messageHint: "Optional; “Imported from the devices” when empty.",
  accept: (next: number) => `Accept as revision ${next}`,
  accepting: "Saving…",
  acceptFailed: "The import could not be saved",
  stale: (head: number) =>
    `Revision ${head} was saved since this preview: read the devices again to import into it.`,
  errors: "Why it can't be accepted",
  warnings: "Warnings",
  showAll: (n: number) => `Show all ${n}`,
  changesTitle: "Changes to the site",
  changesHint: "What the site's configuration becomes; secrets go to the vault, sealed.",
  noChanges: "None: the site already holds this.",
  devices: "Devices",
  done: {
    title: (id: number) => `Imported as revision ${id}`,
    none: "Nothing to save: the site holds this already.",
    body: "Review what applying it changes on each managed device, then apply it.",
    review: "Review changes",
    revisions: "Revisions",
  },
  node: {
    open: (name: string) => `Open ${name}`,
    state: { imported: "Imported", failed: "Failed", unread: "Not read" },
    mode: { observe: "Observe mode", managed: "Managed" },
    confidence: (n: number) => `${n}% in the model`,
    confidenceHint: "The share of its options the site's model holds; the rest is kept as raw UCI.",
    unreadHint: "It keeps the settings the site has for it.",
    issues: "Why it can't be imported",
    warnings: "Warnings",
    siteWarnings: "Kept for later",
    times: (n: number) => `×${n}`,
    sections: "Sections",
    sectionCounts: (mapped: number, raw: number, dropped: number) =>
      [
        mapped > 0 ? `${mapped} mapped` : "",
        raw > 0 ? `${raw} kept raw` : "",
        dropped > 0 ? `${dropped} dropped` : "",
      ]
        .filter(Boolean)
        .join(" · "),
    toggle: (name: string) => `${name}'s sections`,
    fate: { mapped: "Mapped", raw: "Kept raw", dropped: "Dropped" },
    fateHint: {
      mapped: "The site's model holds it.",
      raw: "Kept as it is, as a raw section the site writes back.",
      dropped:
        "Not written on this device: an access point keeps no firewall zones, WAN or DHCP server of its own.",
    },
    kept: (options: string) => `keeps ${options}`,
    renamed: (to: string) => `→ '${to}'`,
    anonymous: (type: string) => `@${type}`,
    residual: "What the first apply would still change",
    residualHint:
      "uniwrt writes these its own way; nothing is lost beyond them. Secrets are masked.",
  },
  banner: {
    title: "The site is still the defaults",
    body: "Import what your devices hold before you manage them, so the first apply keeps your network as it is.",
    action: "Import from the devices",
  },
} as const;

export const revisions = {
  listTitle: "Revisions",
  count: (shown: number, more: boolean) =>
    shown === 0
      ? "None yet"
      : more
        ? `Latest ${shown}`
        : shown === 1
          ? "1 revision"
          : `${shown} revisions`,
  hint: "Every save of the site's configuration is a revision. Restoring one makes it the next revision, which you then review and apply.",
  exportAction: "Export",
  export: {
    title: "Export the site",
    body: "Downloads the latest revision as a JSON file, to keep under version control or import on another controller. Devices are named by MAC address.",
    plain: "Without secrets",
    plainHint: "Passwords and keys are left out; an import keeps the site's own.",
    secret: "With secrets",
    secretHint: "Passwords and keys, sealed under a passphrase you choose.",
    kind: "What to export",
    passphrase: "Passphrase",
    passphraseHint: (min: number) =>
      `At least ${min} characters. Keep it: the file can't be opened without it.`,
    confirm: "Confirm the passphrase",
    tooShort: (min: number) => `At least ${min} characters.`,
    mismatch: "The two passphrases differ.",
    download: "Download",
    downloading: "Exporting…",
    cancel: "Cancel",
    done: (name: string) => `Downloaded ${name}`,
    failed: "The site could not be exported",
  },
  restore: {
    action: "Restore",
    label: (id: number) => `Restore revision ${id}`,
    title: (id: number) => `Restore revision ${id}?`,
    body: "Its configuration becomes the next revision. Nothing changes on the devices until you review and apply it.",
    confirm: "Restore",
    cancel: "Cancel",
    done: (id: number, as: number) => `Revision ${id} restored as revision ${as}`,
    review: "Review and apply",
    failed: "The revision could not be restored",
  },
  loading: "Loading the revisions",
  failed: "The revisions could not be loaded.",
  retry: "Try again",
  empty: "No revisions yet",
  more: "Show older",
  loadingMore: "Loading…",
  moreFailed: "Older revisions could not be loaded.",
  latest: "Latest",
  kind: {
    defaults: "Defaults",
    edit: "Edit",
    restore: "Restore",
    import: "Import",
    file: "From a file",
    remove: "Device removed",
    replace: "Device replaced",
  },
  defaultsTitle: "The defaults",
  restoredTitle: (id: number) => `Restored revision ${id}`,
  untitled: "No message",
  number: (id: number) => `#${id}`,
  by: (author: string) => `by ${author}`,
  byController: "by uniwrt",
  restoredFrom: (id: number) => `copies #${id}`,
  changes: (n: number) => (n === 0 ? "No changes" : n === 1 ? "1 change" : `${n} changes`),
  ago: (duration: string) => `${duration} ago`,
  justNow: "just now",
  toggle: (id: number) => `Revision ${id}`,
  compare: "Compare with",
  parent: (id: number) => `Its parent, #${id}`,
  nothing: "Nothing",
  option: (id: number, title: string) => `#${id} · ${title}`,
  from: (from: number, to: number) => `Changes from #${from} to #${to}`,
  first: "The site's first revision: there is nothing before it to compare with.",
  same: "The two revisions hold the same configuration.",
  diffLoading: "Loading the changes",
  diffFailed: "The changes could not be loaded.",
  op: { added: "Added", removed: "Removed", changed: "Changed" },
  opCounts: (added: number, removed: number, changed: number) =>
    [
      added > 0 ? `${added} added` : "",
      removed > 0 ? `${removed} removed` : "",
      changed > 0 ? `${changed} changed` : "",
    ]
      .filter(Boolean)
      .join(" · "),
  before: "Before",
  after: "After",
  secret: "secret",
  secretHint: "Secrets are kept in the vault and never shown here.",
  secretChanged: "Changed (secret)",
  none: "none",
  on: "on",
  off: "off",
  node: (id: string) => `device ${id}`,
} as const;
