export const steering = {
  title: "Steering",
  description: "Clients this access point steered in the last 24 hours",
  more: (n: number) => `${n.toLocaleString()} more on the events page`,
} as const;

export const notFound = {
  title: "Device not found",
  description: "No adopted device has this ID. It may have been removed.",
} as const;

export const stat = {
  cpu: "CPU",
  memory: "Memory",
  temperature: "Temperature",
  uptime: "Uptime",
  clients: "Wi-Fi clients",
  load: "Load",
  cpuTrend: "CPU use, last 5 minutes",
  memoryTrend: "Memory use, last 5 minutes",
  memoryOf: (total: string) => `of ${total}`,
  loadDetail: "1, 5 and 15 minutes",
  meshPeers: (count: number) => `${count} mesh ${count === 1 ? "peer" : "peers"}`,
} as const;

export const details = {
  title: "Details",
  model: "Model",
  board: "Board",
  firmware: "Firmware",
  inferred: (release: string, kernel: string) =>
    `OpenWrt ${release} (inferred from Linux ${kernel})`,
  target: "Target",
  kernel: "Kernel",
  cpu: "Processor",
  mac: "MAC address",
  address: "Management address",
  mode: "Mode",
  unsupported: "Unsupported",
  unsupportedHint:
    "uniwrt supports OpenWrt 24.10 or later. This device was adopted anyway: some features may not work on its release.",
} as const;

export const radios = {
  title: "Radios",
  planner: "RF planner",
  empty: "This device has no radios.",
  channel: (channel: number) => `Channel ${channel}`,
  width: (mhz: number) => `${mhz} MHz`,
  off: "Off",
  disabled: "Disabled",
  /** Moved by a channel switch; the nightly window restarts it to catch up (D-116). */
  restartPending: "Restarts tonight",
  txPower: "Transmit power",
  noise: "Noise",
  busy: "Channel busy",
  clients: "Clients",
  standard: {
    legacy: "802.11a/b/g",
    ht: "Wi-Fi 4",
    vht: "Wi-Fi 5",
    he: "Wi-Fi 6",
    eht: "Wi-Fi 7",
  },
  mesh: (id: string) => `Mesh ${id}`,
  uplink: (ssid: string) => `Uplink to ${ssid}`,
  /** Its settings fixed by hand (D-155): its own, else its band's on the Wi-Fi page. */
  fixed: (parts: string[]) => `Fixed: ${parts.join(" · ")}`,
  fixedChannel: (channel: number) => `channel ${channel}`,
  fixedPower: (dbm: number) => `${dbm} dBm`,
  turnedOff: "Turned off",
  edit: "Edit",
  editLabel: (radio: string) => `Edit ${radio}`,
  dialog: {
    title: (band: string, radio: string) => `${band} radio ${radio}`,
    description:
      "What you fix here, the RF planner keeps. Saved as the site's next revision: review and apply it.",
    enabled: "Radio on",
    enabledHint: "Off, the radio broadcasts no Wi-Fi network and carries no mesh.",
    channel: "Channel",
    site: (what: string) => `As the band: ${what}`,
    auto: "Auto",
    channelAuto: "Auto: the RF planner or the device chooses",
    channelOption: (channel: number, dfs: boolean, radar: boolean) =>
      `${channel}${dfs ? " · DFS" : ""}${radar ? " · radar heard" : ""}`,
    channelHint:
      "A DFS channel listens for radar each time the radio starts (a minute, ten on weather channels) before clients can join.",
    mesh: "This radio carries the mesh, which keeps it on the mesh's channel.",
    width: "Width",
    widthSite: (mhz: number) => `As the band: ${mhz} MHz, or the RF plan's`,
    widthOption: (mhz: number) => `${mhz} MHz`,
    power: "Transmit power",
    powerAuto: "Auto: the most the country allows, or the RF plan's",
    dbmHint: (max: number) =>
      `Up to ${max} dBm. The country may allow less on some channels, which the radio then uses.`,
    unmanaged:
      "It applies once the device's Radios, Wi-Fi networks and the mesh package is managed (Config tab).",
    observed: "It takes effect once the device is managed: it is in observe mode.",
    save: "Save",
    cancel: "Cancel",
    message: (node: string, radio: string) => `${radio} on ${node} set by hand`,
    messageSite: (node: string, radio: string) => `${radio} on ${node} follows the site again`,
  },
} as const;

export const clients = {
  title: "Wi-Fi clients",
  empty: "No Wi-Fi clients are connected to this device.",
  columns: {
    client: "Client",
    ip: "IP address",
    network: "Network",
    signal: "Signal",
    rate: "Rate (down / up)",
    connected: "Connected",
    traffic: "Traffic",
  },
} as const;

export const charts = {
  title: "Performance",
  cpuMemory: "CPU and memory",
  load: "Load",
  temperature: "Temperature",
  throughput: "Throughput",
  interface: "Interface",
  busy: "Channel utilization",
  noise: "Noise floor",
  stations: "Wi-Fi clients",
  radio: (band: string, name: string) => `${band} · ${name}`,
  empty: "History appears here a minute after the device first reports.",
} as const;

export const tabs = {
  overview: "Overview",
  ports: "Ports",
  mesh: "Mesh",
  config: "Config",
  tools: "Tools",
  terminal: "Terminal",
  uci: "UCI",
} as const;

export const mesh = {
  waiting: "Waiting for the topology.",
  absent: "The topology doesn't show this device yet. It appears once the device reports.",
  path: {
    title: "Path to the gateway",
    description: "How it reaches the gateway, and what reaches the gateway through it",
    gateway: "This is the gateway",
    unreached: "Doesn't reach a gateway",
    dependsOn: "Depends on",
    redundant: "Only the gateway",
    ifDown: "If it goes down",
    lost: "Lose the gateway with it",
  },
  links: {
    title: "Mesh links",
    description: "Its links to other devices, weakest first",
    empty: "No links to other devices: it doesn't mesh, and no cable to another device is seen.",
    label: "Mesh links",
    peer: "To",
    link: "Link",
    health: "Health",
    drops: "Drops (30 min)",
    history: "Quality (24 h)",
    historyOf: (peer: string) => `Quality of the link to ${peer}, last 24 hours`,
    noDrops: "None",
    tq: (percent: string) => `TQ ${percent}`,
  },
  stranded: (port: string) =>
    `${port} carries only the mesh backhaul, but no device answers on it: whatever is plugged in there gets no LAN. Applies keep it so in case the other end comes back; if it is gone for good, opt the port out of the backhaul on the Ports tab.`,
  openPorts: "Open Ports",
  failures: {
    title: "Failed cables",
    description:
      "Cables that failed the backhaul's probe stay plain trunks. Forget one to have the next apply probe it again.",
    label: "Failed cables",
    cable: "Cable",
    why: "Why",
    when: "When",
    forget: "Forget",
    forgetLabel: (port: string, peer: string) => `Forget the failed probe of ${port} to ${peer}`,
    forgotten: "Forgotten: the next apply probes the cable again.",
  },
} as const;

export const schedules = {
  title: "Schedules",
  description: (zone: string) =>
    `The site's restart and LED schedules, as this device follows them (${zone} time). Saved, they need no apply.`,
  observed: "Only managed devices follow schedules: this one is in observe mode.",
  reboot: "Restarts",
  rebootKinds: { site: "The site's", never: "Never", own: "Its own" },
  siteTime: (when: string) => `The site's schedule: ${when}.`,
  siteNone: "The site has no restart schedule (Settings › Site).",
  next: (when: string) => `Next restart: ${when}`,
  noNext: "No restart scheduled.",
  missed: (when: string, why: string) => `Missed on ${when}: ${why}`,
  leds: "LEDs",
  ledsFollow: "Turn its LEDs off with the site's schedule",
  ledsSite: (spans: string) => `The site's LEDs are off ${spans}.`,
  ledsNone: "The site has no LEDs-off schedule (Settings › Site).",
  ledsNow: (lit: number, count: number) =>
    count === 0
      ? "It reports no LEDs."
      : lit === 0
        ? `Its ${count} LEDs are dark.`
        : `${lit} of its ${count} LEDs are lit.`,
  ledsHeld: "The controller holds them off: it lights them again when the schedule ends.",
  ledsFailed: (error: string) => `It couldn't follow the schedule: ${error}`,
  save: "Save",
  cancel: "Cancel",
  saved:
    "The controller follows it from now on, without an apply: nothing changes in the device's configuration.",
  message: (name: string) => `Edit ${name}'s schedules`,
} as const;

export const ssh = {
  title: "SSH hardening",
  description:
    "How the device's SSH server lets people in. uniwrt logs in with its own key either way, and an apply that would shut it out rolls back.",
  observed: "It takes effect once the device is managed: it is in observe mode.",
  keyOnly: "Keys only",
  keyOnlyHint:
    "Passwords no longer log in over SSH: only keys in authorized_keys, uniwrt's among them. The root password still opens LuCI and the console.",
  managementOnly: (network: string) => `SSH on ${network} only`,
  managementOnlyHint: (network: string) =>
    `The server listens on ${network}'s interface alone, so no other network reaches it, not even through the device's address there.`,
  gatewayHint: (network: string) =>
    `uniwrt must log in to the gateway from ${network}: the apply refuses otherwise.`,
  needsNetwork: "Manage the network package first: the binding names its interface.",
  unmanaged:
    "dropbear isn't managed on this device, so this waits: saving manages it. Unchecking it in Packages leaves the device as it is.",
  now: (passwords: boolean, devices: string[]) =>
    `Now: ${passwords ? "passwords log in" : "keys only"}, ${
      devices.length === 0 ? "on every network" : `bound to ${devices.join(", ")}`
    }.`,
  save: "Save",
  cancel: "Cancel",
  saved:
    "Review and apply it to take effect: the apply checks a new login before it keeps the change.",
  message: (name: string) => `Harden SSH on ${name}`,
} as const;

export const role = {
  title: "Role",
  what: {
    gateway:
      "The site's router: its internet connection, routing, firewall, DHCP and DNS. It can serve Wi-Fi too.",
    ap: "A dumb access point: it bridges the site's networks to the gateway and takes its address from the gateway's DHCP. No DHCP server, firewall or WAN of its own.",
    bridge:
      "A wireless bridge: it joins the mesh or a Wi-Fi network and bridges its Ethernet ports, for wired devices far from a cable.",
  },
  change: "Change role",
  adminOnly: "Only admins can change a device's role.",
  dialogTitle: (name: string) => `Change the role of ${name}`,
  label: "Role",
  becomes: {
    gateway:
      "At the next apply it becomes the site's router. Its WAN port carries the internet connection; set it up on the Internet page.",
    ap: "At the next apply its DHCP server, firewall and WAN go, its WAN port joins the bridge, and it takes its address from the gateway. Connect one of its ports to the site's network before you apply; the review shows every change first.",
    bridge:
      "At the next apply it bridges its Ethernet ports over the mesh, with no DHCP server, firewall or WAN of its own.",
  },
  otherGateway: (name: string) => `${name} is the site's gateway. Make it an access point first.`,
  managedGateway:
    "The site's routing runs on this device. Turn its management off, or make another device the gateway, before it changes role.",
  save: "Change role",
  cancel: "Cancel",
  done: (name: string, role: string) => `${name} is now: ${role}`,
  doneHint: "Nothing changed on the device yet. Review and apply to convert it.",
  failed: "The role didn't change",
} as const;

export const management = {
  title: "Management",
  observe:
    "Observe mode: uniwrt watches this device and changes nothing on it. Turn management on to apply the site's configuration to it.",
  managed:
    "uniwrt applies the site's configuration to the packages chosen below. Each apply is a transaction that rolls back by itself unless uniwrt confirms the device is healthy.",
  adminOnly: "Only admins can turn management on or off.",
  turnOn: "Turn management on",
  turnOff: "Turn management off",
  running: "Working on the device…",
  held: {
    observed: "Applies leave this device alone.",
    never: "Nothing has been applied to this device yet.",
    latest: (revision: number) => `Holds the latest revision (${revision}).`,
    copy: (revision: number, head: number) =>
      `Holds revision ${revision}, which the latest revision (${head}) restores.`,
    behind: (revision: number, head: number) =>
      `Holds revision ${revision}; the latest is ${head}.`,
  },
  confirmOn: {
    title: (name: string) => `Turn management on for ${name}?`,
    body: "uniwrt installs its transaction tool and boot guard on the device, a few kilobytes that survive firmware upgrades. Its configuration doesn't change until you apply, and then only in the packages you choose.",
    action: "Turn on",
  },
  confirmOff: {
    title: (name: string) => `Turn management off for ${name}?`,
    body: "uniwrt removes its transaction tool and boot guard and stops applying changes to the device. Its configuration stays as it is.",
    action: "Turn off",
  },
  cancel: "Cancel",
  done: { on: "Management is on", off: "Management is off" },
  failed: "The device's management didn't change",
} as const;

export const wpad = {
  title: "Wi-Fi daemon",
  full: "Full wpad",
  fullHint: "Its access points suggest where clients should roam (802.11v).",
  basic: "Basic wpad",
  basicHint:
    "Its access points tell clients their neighbors (802.11k) but can't suggest where to roam (802.11v). The full wpad adds that.",
  observe: "Turn management on to install the full wpad.",
  adminOnly: "Only admins install packages on devices.",
  install: "Install the full wpad",
  confirm: {
    title: (name: string) => `Install the full wpad on ${name}?`,
    body: "uniwrt downloads the full wpad, and a copy of the current one, to the device first: nothing changes unless both arrive. Then the device swaps them by itself, offline. Its Wi-Fi restarts, so its clients reconnect within about 20 seconds, and a mesh access point loses its uplink meanwhile. If the full wpad doesn't install, the device puts the current one back.",
    after: "Its WLANs get 802.11v at the next apply.",
    action: "Install",
  },
  cancel: "Cancel",
  done: "The full wpad is installed",
  doneHint: "Review and apply to turn 802.11v on.",
  failed: "The full wpad isn't installed",
} as const;

export const backups = {
  title: "Backups",
  hint: "Configuration backups (sysupgrade -b) kept on the controller, sealed: weekly, before every apply or upgrade, and when asked. The newest 10 stay, and the adoption's always.",
  none: "No backups yet.",
  backUp: "Back up now",
  taken: (when: string) => `Taken ${when}`,
  unchanged: (when: string) => `unchanged as of ${when}`,
  reason: {
    adoption: "At adoption",
    upgrade: "Before an upgrade",
    scheduled: "Weekly",
    apply: "Before an apply",
    manual: "On request",
    restore: "Before a restore",
  },
  download: "Download",
  downloadLabel: (when: string) => `Download the backup taken ${when}`,
  restore: "Restore",
  restoreLabel: (when: string) => `Restore the backup taken ${when}`,
  observe: "Turn management on to restore a backup onto this device.",
  adminOnly:
    "Only admins back up, download and restore: a backup holds the device's passwords and keys.",
  confirm: {
    title: (name: string) => `Restore a backup onto ${name}?`,
    body: (when: string) =>
      `The configuration (/etc/config) of the backup taken ${when} goes back onto the device as one transaction: what it holds now is backed up first, and unless the device is as healthy afterwards, it rolls back by itself.`,
    rest: "Passwords, host keys and scripts in the backup are not restored: download it and run sysupgrade -r on the device for those.",
    drift:
      "Afterwards the device differs from the site's configuration until the next apply, which writes the site's back.",
    action: "Restore",
    starting: "Starting…",
  },
  cancel: "Cancel",
  backedUp: (name: string) => `${name} is backed up`,
  backUpFailed: (name: string) => `${name} isn't backed up`,
  restored: (name: string) => `The backup is restored onto ${name}`,
  restoreFailed: (name: string) => `The backup isn't restored onto ${name}`,
} as const;
