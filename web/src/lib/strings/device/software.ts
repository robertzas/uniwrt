import { list } from "../helpers";

export const lifecycle = {
  title: "Replace or remove",
  hint: "When the device fails, starts over from its defaults or leaves the network.",
  gatewayHeld: "The other devices depend on the gateway: remove them first, or replace its device.",
  localHeld:
    "This controller runs on this router, so replacing, resetting or decommissioning it would take the controller with it. Move the controller to another host first.",
  cancel: "Cancel",
  close: "Close",
  replace: {
    label: "Replace its device",
    hint: "New hardware, any model, takes over this record: its name, role, settings, floor placement and history carry on.",
    action: "Replace…",
    title: (name: string) => `Replace ${name}'s device`,
    description:
      "Set up the new device with OpenWrt and connect it, then give its address. uniwrt adopts it into this record: radios follow their band, port settings the port's name.",
    submit: "It matches, replace",
    progress: (name: string) => `Replacing ${name}'s device`,
    running:
      "You can close this window: the replacement continues, and this page shows the new device once it is recorded.",
    succeeded:
      "Replaced. The new device is watched in observe mode. Review the moved settings, then turn management on and apply.",
    review: "Review changes",
  },
  reset: {
    label: "Reset to its defaults",
    hint: "firstboot erases the device's settings and restarts it; its record waits and adopts it back by its MAC.",
    action: "Reset…",
    title: (name: string) => `Reset ${name} to its defaults?`,
    body: (mac: string, board: string) =>
      `firstboot erases every setting on the device and restarts it at 192.168.1.1 with no root password. Its record stays and waits for it: the device with MAC ${mac} (${board}) is adopted back into it, with its name, settings and history.`,
    offline: "Until then it is offline, and so are the devices that reach the network through it.",
    submit: "Reset",
    succeeded: "Reset. Its record now waits for the device: this page says how it comes back.",
  },
  retrust: {
    action: "Check the new key…",
    title: (name: string) => `Trust ${name}'s new host key?`,
    reading: "Reading the key it presents now…",
    description:
      "If you reset or reflashed the device yourself, compare its new key with the device's own. uniwrt then checks that it is the same device, by its MAC address and board, before it trusts the key.",
    untouched:
      "If you didn't touch the device, find out why its key changed first: something may be impersonating it.",
    pinned: "Pinned key, no longer presented",
    discard: "Discard the root password you typed?",
    changedAgain:
      "This is not the key it presented when uniwrt stopped connecting. Compare it with the device's own before you go on.",
    same: "The device presents its pinned key again. Trusting it reconnects.",
    submit: "It matches, trust it",
    password: {
      title: "The device no longer trusts uniwrt",
      description:
        "It was reset, so uniwrt adopts it back into this record: give its root password. It comes back in observe mode with its name, settings and history; turn management on to apply its settings again.",
      submit: "Adopt it back",
    },
    progress: (name: string) => `Trusting ${name}'s new host key`,
    running: "You can close this window: the job continues.",
    trusted: "Trusted. uniwrt reconnects with the new key, and the device stays as it was.",
    readopted: "Adopted back in observe mode. Turn management on to apply its settings again.",
  },
  decommission: {
    label: "Decommission",
    hint: "uniwrt removes itself from the device and the device leaves the mesh; then its record and history are deleted.",
    action: "Decommission…",
    title: (name: string) => `Decommission ${name}?`,
    body: "uniwrt removes itself from the device (its tools, scripts and SSH key) and the device leaves the mesh; its other settings stay. Then its record goes: settings, charts and backups. The timeline keeps the event.",
    reach: "uniwrt logs in to the device for this: if it can't be reached, forget it instead.",
    firstboot: "Also reset it to its defaults",
    firstbootHint:
      "firstboot erases every setting and restarts the device at 192.168.1.1 with no root password.",
    password:
      "The device keeps the root password uniwrt set, and the controller forgets it with the record. Note it down first.",
    submit: "Decommission",
  },
  forget: {
    label: "Forget",
    hint: "For a device that can't be reached: its record and history are deleted, and nothing changes on it.",
    action: "Forget…",
    title: (name: string) => `Forget ${name}?`,
    body: "Nothing changes on the device: it keeps its settings, uniwrt's SSH key and tools. Its record goes: settings, charts, backups and the root password the vault keeps. The timeline keeps the event.",
    submit: "Forget",
  },
  removed: {
    done: (name: string, kind: "decommission" | "forget") =>
      kind === "decommission" ? `${name} is decommissioned` : `${name} is forgotten`,
    body: "Its record and history are gone; the timeline keeps the event.",
  },
  awaiting: {
    title: "Waiting for its device",
    body: (mac: string, board: string) =>
      `Reset to its defaults: the device with MAC ${mac} (${board}) is adopted back into this record once uniwrt finds it.`,
    image:
      "Running a uniwrt image (Devices › Set up a device): it calls home by itself once it has booted and reaches the controller.",
    port: (port: string) =>
      `Running a stock image: plug its LAN port into the gateway's adoption port (${port}). It shows up under Waiting for adoption; adopt it there.`,
    manual:
      "Running a stock image: it answers at 192.168.1.1 with no root password. Adopt it there (Devices › Adopt device) from where the controller reaches that address, or give the site an adoption port.",
    stop: "Stop waiting",
    stopHint: "The record stays, offline, until you forget it.",
  },
} as const;

export const packages = {
  title: "Managed packages",
  description:
    "uniwrt owns each chosen UCI package whole and never touches the others. Nothing is chosen at first, so applies leave the device alone until you choose.",
  observeNote: "Your choice takes effect once management is on.",
  later: "Comes in a later release.",
  gatewayOnly: "On the gateway only.",
  save: "Save",
  reset: "Reset",
  saved: (revision: number) => `Saved as revision ${revision}`,
  savedHint: "Apply the site's configuration to change the device.",
  failed: "The choice wasn't saved",
  loading: "Loading the site's configuration",
  names: {
    system: "Hostname, time zone and time sync",
    network: "Interfaces, bridges, VLANs and the WAN",
    wireless: "Radios, Wi-Fi networks and the mesh",
    dhcp: "DHCP and DNS (dnsmasq, odhcpd)",
    firewall: "Zones, forwarding and rules",
    dropbear: "The SSH server",
    usteer: "Band and client steering",
    sqm: "Smart queue management (cake)",
    mwan3: "Failover to a backup line (mwan3)",
    upnpd: "UPnP and NAT-PMP port mapping (miniupnpd)",
    https_dns_proxy: "DNS over HTTPS (https-dns-proxy)",
    ddns: "Dynamic DNS names (ddns-scripts)",
    mdns_repeater: "mDNS reflection between networks (mdns-repeater)",
    stubby: "DNS over TLS (stubby)",
  },
  message: (name: string, added: readonly string[], removed: readonly string[]) =>
    [
      added.length > 0 ? `Manage ${list(added)} on ${name}` : "",
      removed.length > 0
        ? `${added.length > 0 ? "stop" : "Stop"} managing ${list(removed)}${added.length > 0 ? "" : ` on ${name}`}`
        : "",
    ]
      .filter(Boolean)
      .join("; "),
} as const;

export const software = {
  title: "Installed packages",
  description:
    "The software on the device, from its own feeds. Changes run at once: they aren't part of the site's configuration, and a firmware upgrade carries over what you installed.",
  loading: "Reading the packages",
  summary: (n: number, manager: string | null | undefined) =>
    `${n} ${n === 1 ? "package" : "packages"}${manager ? ` · ${manager}` : ""}`,
  readAt: (when: string) => `Read ${when}`,
  notRead:
    "Not read yet: uniwrt reads a device's packages when it adopts it and after each change.",
  observe: "Read-only in observe mode: turn management on to change the device's packages.",
  adminOnly: "Only admins change the packages of devices.",
  requiredUnknown: (why: string) =>
    `Nothing can be removed until uniwrt can tell which packages the site needs here: ${why}`,
  requiredUnknownShort: "uniwrt can't tell yet which packages the site needs here.",
  search: "Search packages",
  shown: {
    label: "Packages shown",
    explicit: (n: number) => `On purpose (${n})`,
    dependency: (n: number) => `Dependencies (${n})`,
    all: (n: number) => `All (${n})`,
  },
  columns: { name: "Package", version: "Version", kind: "Installed", remove: "Remove" },
  kind: { explicit: "On purpose", dependency: "As a dependency" },
  lock: { required: "Required", essential: "Essential" },
  lockWhy: {
    required: "The site's configuration needs it: an apply installs it.",
    essential: "The device needs it to run and to stay reachable.",
  },
  firmware: "Firmware",
  firmwareWhy: "Comes with the firmware: a firmware upgrade upgrades it.",
  remove: (name: string) => `Remove ${name}`,
  none: "No package matches.",
  add: "Add or upgrade…",
  pending: (changes: { install: unknown[]; upgrade: unknown[]; remove: unknown[] }) =>
    [
      changes.remove.length > 0 ? `${changes.remove.length} to remove` : "",
      changes.upgrade.length > 0 ? `${changes.upgrade.length} to upgrade` : "",
      changes.install.length > 0 ? `${changes.install.length} to install` : "",
    ]
      .filter(Boolean)
      .join(" · "),
  clear: "Clear",
  review: "Review changes…",
  running: "Changing the packages: the list is read again once the device is done.",
  done: (name: string) => `The packages of ${name} changed`,
  failed: (name: string) => `The packages of ${name} didn't all change`,
  catalog: {
    title: (name: string) => `Add or upgrade packages on ${name}`,
    description: "From the device's own feeds. Choose, then review the changes on the card.",
    reading: "Reading the device's feeds…",
    readingHint:
      "The device refreshes its package index first, from the internet: this can take a minute.",
    retry: "Try again",
    readAt: (when: string) => `Feeds read ${when}`,
    again: "Read again",
    upgrades: "Upgrades on offer",
    noUpgrades: "Every package is up to date.",
    upgrade: (from: string, to: string) => `${from} → ${to}`,
    available: "Available",
    search: "Search the feeds",
    searchHint: "By name or description.",
    columns: {
      pick: "Install",
      name: "Package",
      version: "Version",
      size: "Size",
      about: "Description",
    },
    install: (name: string) => `Install ${name}`,
    none: "No package matches.",
    chosen: (n: number) =>
      n === 0 ? "Nothing chosen yet" : `${n} ${n === 1 ? "change" : "changes"} chosen`,
    done: "Done",
  },
  confirm: {
    title: (name: string) => `Change the packages of ${name}?`,
    kinds: { remove: "Remove", upgrade: "Upgrade", install: "Install" },
    upgradeFrom: (from: string, to: string) => `${from} → ${to}`,
    space: (size: string) => `The new packages take about ${size} of flash.`,
    check:
      "A dry run checks every change first. If one would remove a package the device needs, leave a package another needs, or not fit in the flash, nothing changes.",
    after:
      "A new package's service starts at once, and nothing rolls back: to undo an install, remove the package.",
    cancel: "Cancel",
    start: (n: number) => `Make ${n} ${n === 1 ? "change" : "changes"}`,
    starting: "Starting…",
    close: "Close",
    done: "Done: the list shows the device's packages as they are now.",
  },
} as const;

export const drift = {
  title: "Drift",
  description:
    "Changes made on the device after uniwrt confirmed it, by anyone but uniwrt (LuCI, uci, an editor).",
  waiting: "Watched once an apply confirms what the device holds.",
  none: "No drift: the managed packages are as uniwrt confirmed them.",
  count: (n: number) => `${n} ${n === 1 ? "package drifted" : "packages drifted"}`,
  drifted: "Drifted",
  acknowledged: "Acknowledged",
  removed: "File removed",
  removedBody: "The file is gone from the device.",
  unreadable: (error: string) => `The device's file doesn't read as UCI: ${error}`,
  changed: (ago: string, revision: number) =>
    `Changed ${ago} ago, after revision ${revision} confirmed it.`,
  acknowledgedBy: (by: string | null, ago: string) =>
    `Acknowledged by ${by ?? "a removed user"} ${ago} ago: accepted as it is until it changes again. The next apply still rewrites it.`,
  import: "Import",
  importHint: "Take the device's version into the site as the next revision",
  overwrite: "Overwrite",
  overwriteHint: "Review an apply that rewrites it as the site has it",
  acknowledge: "Acknowledge",
  acknowledgeHint: "Accept it as it is until the file changes again",
  mute: "Mute",
  muteHint: "Stop watching this package on this device",
  muted: "Not watched",
  mutedBy: (pkg: string, by: string | undefined, ago: string) =>
    `${pkg}, muted by ${by ?? "a removed user"} ${ago} ago`,
  watch: "Watch again",
  done: {
    acknowledged: (pkg: string) => `Acknowledged the drift of ${pkg}`,
    muted: (pkg: string) => `No longer watching ${pkg}`,
    watched: (pkg: string) => `Watching ${pkg} again`,
  },
  failed: "The drift didn't change",
  label: (pkg: string) => `Drift of ${pkg}`,
} as const;
