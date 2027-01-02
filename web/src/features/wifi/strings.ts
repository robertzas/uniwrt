/**
 * The wifi feature's strings: the shared table (`lib/strings`) plus the sections only this
 * feature uses, which load with its chunks. Its files import this module as `strings`.
 */
import { profileLabel, STEERING_PROFILES } from "../../lib/strings/helpers";

export * from "../../lib/strings";

export const wifi = {
  title: "Wi-Fi",
  description:
    "The site's wireless networks: who can join them, the network their clients land in, and the radios and devices that broadcast them.",
  loading: "Loading the WLANs",
  adminOnly: "Only admins can change the WLANs.",
  add: "New WLAN",
  edit: "Edit",
  join: "QR code",
  empty: {
    title: "No WLANs yet",
    description:
      "Add a wireless network, and every managed device broadcasts it after the next apply.",
  },
  noCountry:
    "The site has no country yet, so the radios stay on their defaults: a wrong regulatory domain is illegal on the air.",
  setCountry: "Set the country",
  country: (name: string) => `Regulatory domain: ${name}. Change it in Settings.`,
  unmanaged: (names: string) =>
    `uniwrt doesn't manage the wireless package on ${names}, so applying leaves the Wi-Fi there as it is.`,
  devices: "Open Devices",
  basicWpad: (count: number) =>
    `${count === 1 ? "This device runs" : "These devices run"} the basic wpad, so ${count === 1 ? "its" : "their"} access points can't suggest where clients should roam (802.11v). Install the full wpad from the device's Config tab:`,
  steering: {
    title: "Steering",
    description:
      "Moves clients to the better band or access point: the controller asks them, and usteer on the access points tells it where each client is heard. One profile for the site; a WLAN can opt out in its Roaming settings.",
    profiles: STEERING_PROFILES,
    footnote:
      "Only clients with 802.11v are asked to move, and only while the controller runs; others choose for themselves (Aggressive still refuses and sheds them).",
    noWlan: "No WLAN takes part: turn Steer clients on in a WLAN's Roaming settings.",
    basicWpad: (count: number, profile: string) =>
      `${count === 1 ? "This device runs" : "These devices run"} the basic wpad, without 802.11v: ${profile === "aggressive" ? "steering can only refuse or disconnect clients there" : "steering does nothing there"}, and access points can't suggest where to roam. Install the full wpad from the device's Config tab:`,
    message: (label: string) => `Steering: ${label}`,
    save: "Save",
    cancel: "Cancel",
  },
  /** Each band's radio defaults (D-155): channel, width and power, unless a radio sets its own. */
  bands: {
    title: "Radios",
    description:
      "Each band's channel, width and power on every device, unless a radio sets its own on its device's page. The RF planner keeps what you fix here; Auto leaves it to the planner and the devices.",
    band: "Band",
    channel: "Channel",
    width: "Width",
    power: "Transmit power",
    auto: "Auto",
    channelOption: (channel: number, dfs: boolean) => `${channel}${dfs ? " · DFS" : ""}`,
    fixedChannel: (channel: number) => `Channel ${channel}`,
    mhz: (mhz: number) => `${mhz} MHz`,
    dbm: (dbm: number) => `${dbm} dBm`,
    label: (field: string, band: string) => `${field}, ${band}`,
    widthHint:
      "A band's width is the widest its radios use: the RF plan may choose a narrower one. A radio's own width, set on its device's page, is kept.",
    channelHint:
      "A fixed channel puts every radio of the band on it, neighbors included: prefer Auto, or fix one radio on its device's page.",
    edit: "Edit",
    save: "Save",
    cancel: "Cancel",
    message: "Radio defaults changed",
  },
  mesh: {
    title: "Mesh backhaul",
    description:
      "batman-adv links the access points to the gateway over the air and, where two of them share a cable, over that cable too.",
    enabled: "Mesh on",
    enabledHint:
      "Each managed device's mesh radio restarts once to join it, so its Wi-Fi clients reconnect. Devices without batman-adv or 802.11s get them when you apply.",
    off: "The mesh is off, so no cable carries it either: these settings wait until it is on.",
    meshId: "Mesh ID",
    meshIdHint: "The 802.11s mesh's name, which every device shares: 1 to 32 bytes.",
    meshIdError: "A mesh ID is 1 to 32 bytes",
    key: "Key",
    keyHint: "A new key is generated when the mesh turns on. Or type one: 8 to 63 characters.",
    keyKeep: "Leave empty to keep the current one.",
    keyError: "A key is 8 to 63 printable ASCII characters",
    generate: "Generate",
    generateLabel: "Generate a new key",
    band: "Band",
    bands: {
      auto: "Auto",
      "2g": "2.4 GHz",
      "5g": "5 GHz",
      "6g": "6 GHz",
    },
    bandHints: {
      auto: "5 GHz; a device with two 5 GHz radios gives the mesh the one that reaches the highest channel.",
      "2g": "The last resort: slow and crowded. Choose it only where 5 GHz doesn't reach.",
      "5g": "The usual backhaul. On a dual-band device it shares the radio and its airtime with Wi-Fi clients.",
      "6g": "The cleanest spectrum, but every device needs a 6 GHz radio: one without it leaves the mesh.",
    },
    routing: "Routing",
    routings: { batman_v: "BATMAN V", batman_iv: "BATMAN IV" },
    routingHints: {
      batman_v: "Picks paths by measured throughput: the best for most meshes.",
      batman_iv: "Picks paths by packet loss: for meshes that must work with older devices.",
    },
    moves:
      "The mesh's links drop while the devices take this change, all at the same moment, so a device that reaches the gateway over the mesh's Wi-Fi alone drops off for a while. The review names them; the apply rolls everything back if the mesh doesn't come back.",
    cuts: "A device that reaches the gateway over the mesh's Wi-Fi alone would lose the network: the review refuses the apply until it is connected by cable.",
    wired: "Mesh over cables",
    wiredHint:
      "A cable between two managed devices carries the mesh on a VLAN of its own and leaves the LAN: about 4 s without LAN between them when it switches. A port opts out on its device's Ports tab.",
    vlan: "Backhaul VLAN",
    vlanHint: "Only those cables use it; no network may.",
    vlanError: "A VLAN ID is 1 to 4094",
    vlanTaken: (name: string) => `${name} uses this VLAN: choose another`,
    message: (wired: boolean, vlan: number) =>
      wired ? `Mesh over cables on VLAN ${vlan}` : "Mesh over cables off",
    turnedOn: "Mesh on",
    turnedOff: "Mesh off",
    settings: (what: string[]) => `Mesh ${what.join(", ")}`,
    parts: { meshId: "ID", key: "key", band: "band", routing: "routing" },
    save: "Save",
    cancel: "Cancel",
  },
  off: "Off",
  hidden: "Hidden",
  security: {
    wpa2: "WPA2",
    wpa2_wpa3: "WPA2/WPA3",
    wpa3: "WPA3",
    owe: "Open, encrypted (OWE)",
    owe_transition: "Open, encrypted where possible",
    open: "Open",
  } as Record<string, string>,
  securityHint: {
    wpa2: "For old devices that fail on WPA3 networks.",
    wpa2_wpa3: "WPA3 for the devices that can, WPA2 for the rest.",
    wpa3: "The strongest, and what 6 GHz requires. Older devices can't join.",
    owe: "No passphrase, but every client's traffic is encrypted. Devices without OWE can't join.",
    owe_transition:
      "No passphrase. Devices with OWE move to a hidden, encrypted network by themselves; older ones stay unencrypted under the same name. On 6 GHz it is OWE alone.",
    open: "No passphrase and no encryption: anyone nearby can read the traffic.",
  } as Record<string, string>,
  network: (name: string) => `Network ${name}`,
  isolation: "Clients isolated",
  maxClients: (n: number) => `Up to ${n} clients per radio`,
  bandSecurity: (mode: string, band: string) => `${mode} on ${band}`,
  clients: (n: number) => (n === 1 ? "1 client online" : `${n} clients online`),
  scope: {
    all: "All devices",
    only: (names: string) => `Only ${names}`,
    except: (names: string) => `All but ${names}`,
  },
  schedule: {
    on: "on now",
    off: "off now",
  },
  errors: {
    ssid: "A name is 1 to 32 bytes.",
    ssidTransition:
      "In this security mode a name is 29 bytes at most: the encrypted network adds OWE.",
    ssidTaken: "Another WLAN has this name.",
    passphrase: "A passphrase is 8 to 63 printable ASCII characters.",
    bands: "Pick one band at least.",
    sixGhz: "6 GHz requires WPA3 or OWE: pick one, or leave 6 GHz out.",
    nodes: "Pick one device at least.",
    maxClients: "A number from 1 to 2007, or empty for no limit.",
  },
  editor: {
    titleNew: "New WLAN",
    title: (ssid: string) => `WLAN ${ssid}`,
    preset: "Start from",
    presets: { main: "Main", guest: "Guest", iot: "IoT" } as Record<string, string>,
    presetHints: {
      main: "Your own devices, on WPA2/WPA3.",
      guest: "Visitors: no passphrase, encrypted where possible, isolated from each other.",
      iot: "Smart-home devices: WPA2 on 2.4 GHz only.",
    } as Record<string, string>,
    general: "General",
    ssid: "Name (SSID)",
    networkField: "Network",
    networkHint: "Where its clients land: their addresses, VLAN and firewall policy.",
    enabled: "Enabled",
    enabledHint: "Off keeps the WLAN in the site without broadcasting it.",
    securitySection: "Security",
    mode: "Security mode",
    passphrase: "Passphrase",
    passphraseKeep: "Leave empty to keep the current one.",
    passphraseHint: "8 to 63 characters.",
    bands: "Bands",
    bandsHint: "Each device broadcasts it on its radios of these bands.",
    bandSecurityShow: "Different security on a band…",
    bandSecurityLabel: (band: string) => `Security on ${band}`,
    bandSecuritySame: (mode: string) => `Same as the WLAN (${mode})`,
    bandSecurityHint:
      "For devices that can't join the WLAN's mode, such as older 2.4 GHz devices that need WPA2. The name and passphrase stay the same.",
    devices: "Devices",
    scope: "Broadcast on",
    scopes: { all: "All devices", only: "Only these", except: "All but these" } as Record<
      string,
      string
    >,
    noDevices: "No devices are adopted yet.",
    options: "Options",
    hidden: "Hide the name",
    hiddenHint: "Clients must type the name to join. It hides nothing from an attacker.",
    isolation: "Isolate clients",
    isolationHint: "Its clients can't reach each other, only the gateway and the internet.",
    multicastToUnicast: "Multicast to unicast",
    multicastToUnicastHint:
      "Sends group traffic (IPTV, casting) to each client that joined it, at that client's own rate, once IGMP snooping is on. Turn off for devices that miss it.",
    maxClients: "Clients per radio",
    maxClientsHint: "The most a radio takes; empty for no limit.",
    roaming: "Roaming",
    fast: "Fast roaming (802.11r)",
    fastModes: { auto: "Auto", on: "On", off: "Off" } as Record<string, string>,
    fastAuto: (on: boolean) =>
      `Auto: on for WPA2; off for WPA3 and the transition mode, where some clients fail with it. Now ${on ? "on" : "off"}.`,
    fastOn:
      "Clients move between access points without a new handshake: calls and video don't drop.",
    fastOff: "Clients authenticate again at each access point they move to.",
    fastWpa3:
      "Some clients fail to join WPA3 networks with fast roaming: turn it off if a device can't connect.",
    fastNeedsPassphrase: "Needs a passphrase: this security mode roams without it.",
    hints: "Roaming hints (802.11k/v)",
    hintsHint:
      "Access points tell clients their neighbors and suggest better ones. Devices without the full wpad offer the neighbors only.",
    steer: "Steer clients",
    steerHint: (profile: string) =>
      profile === "off"
        ? "Takes part when the site's steering is on (Steering, on the Wi-Fi page). Turn it off for devices that roam badly, such as smart-home gadgets."
        : `The site's steering (${profileLabel(profile)}) moves its clients to a better band or access point. Turn it off for devices that roam badly, such as smart-home gadgets.`,
    schedule: "Schedule",
    scheduled: "Only on at certain times",
    scheduledHint: (zone: string) =>
      `The controller turns the WLAN off outside these times (${zone} time). It stays as it is while the controller is down.`,
    delete: "Delete",
    confirmDelete: (ssid: string) =>
      `Delete ${ssid}? Its clients lose their connection at the next apply.`,
    discard: "Discard your unsaved changes?",
    cancel: "Cancel",
    save: "Save",
    close: "Close",
    message: (ssid: string) => `Edit WLAN ${ssid}`,
    messageNew: (ssid: string) => `Add WLAN ${ssid}`,
    messageDelete: (ssid: string) => `Delete WLAN ${ssid}`,
  },
  qr: {
    title: (ssid: string) => `Join ${ssid}`,
    hint: "Point a phone's camera at the code to join.",
    loading: "Reading the passphrase",
    passphrase: "Passphrase",
    audited: "Showing the passphrase is written to the audit log.",
    close: "Close",
  },
} as const;
