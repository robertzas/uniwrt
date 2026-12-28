/**
 * The devices feature's strings: the shared table (`lib/strings`) plus the sections only this
 * feature uses, which load with its chunks. Its files import this module as `strings`.
 */

export * from "../../lib/strings";

export const adopt = {
  open: "Adopt device",
  title: "Adopt a device",
  description:
    "uniwrt logs in over SSH, installs its key and watches the device read-only. Nothing else changes on it.",
  address: "Address",
  addressHint:
    "The device's IP address or host name, such as 192.168.1.2 (add :port for another SSH port).",
  addressInvalid: "Enter an IP address or a host name.",
  password: "Root password",
  passwordHint:
    "Used once to install uniwrt's SSH key. Leave it empty if the device trusts that key already.",
  remember: "Keep the password in the vault",
  rememberHint: "For emergencies: an admin can look it up later.",
  cancel: "Cancel",
  back: "Back",
  next: "Continue",
  probing: "Reading the host key…",
  confirm: {
    title: "Confirm the device's identity",
    description:
      "Check that this is the key of your device. uniwrt pins it, and will only ever talk to a device that presents it.",
    fingerprint: (algorithm: string) => `${algorithm} host key fingerprint`,
    howTo: "To compare, run this on the device:",
    command: "dropbearkey -y -f /etc/dropbear/dropbear_ed25519_host_key",
    name: "Name",
    nameHint: "Optional: the device's hostname is used otherwise.",
    role: "Role",
    roleAuto: "Detect",
    roleAutoHint:
      "A gateway if it has a WAN uplink with the default route, otherwise an access point.",
    roleBridgeHint:
      "A wireless bridge: it joins the mesh and bridges its Ethernet ports, for wired devices far from a cable.",
    submit: "It matches, adopt",
    starting: "Starting…",
  },
  /** The router this controller runs on (adoption.md, Path F; D-166). */
  local: {
    title: "This router runs the controller",
    description:
      "Adopt it as the gateway: the controller logs in over loopback with its own key, so there is no password or host key to check. It starts in observe mode.",
    unreachable: "It can't be adopted over loopback",
    unsupported: "Its release isn't supported",
    anyway: "Adopt it anyway",
    submit: "Adopt this router",
  },
  progress: {
    title: (target: string) => `Adopting ${target}`,
    running: "You can close this window: adoption continues, and the device appears in the list.",
    succeeded: "Adopted. The device is watched in observe mode.",
    open: "Open the device",
    another: "Adopt another",
    close: "Close",
    retry: "Try again",
  },
  batch: {
    title: (count: number) => `Adopt ${count} ${count === 1 ? "device" : "devices"}`,
    description:
      "Compare each fingerprint with the device's own key, then give the root password they share.",
    passwordHint: "The same for every device. Leave it empty if they trust uniwrt's key already.",
    progressTitle: "Adoption progress",
    submit: (count: number) => `Adopt ${count} ${count === 1 ? "device" : "devices"}`,
    refused: "Not started",
    done: (ok: number, total: number) => `${ok} of ${total} adopted`,
    anyway: (count: number) => `Adopt ${count === 1 ? "it" : `these ${count}`} anyway`,
    anywayHint: (count: number) =>
      `${count === 1 ? "One device runs" : `${count} devices run`} a release uniwrt doesn't support (OpenWrt 24.10 or later). Adopted anyway, some features may not work on ${count === 1 ? "it" : "them"}.`,
  },
} as const;

/** The gateway's adoption port (adoption.md, Path C; D-155), on its Ports tab. */
export const adoptionPort = {
  title: "Adoption port",
  description:
    "A gateway port set aside to adopt factory-default OpenWrt routers on the bench, isolated from your networks. Plug a new router's LAN port into it, and it shows up under Devices › Waiting for adoption.",
  none: "None",
  current: (port: string, address: string) => `${port}, the gateway at ${address}`,
  off: "No port is set aside. Factory-default routers can still be adopted at 192.168.1.1 from Devices.",
  port: "Port",
  address: "The gateway's address there",
  addressHint: "In 192.168.1.0/24, where factory-default OpenWrt answers at 192.168.1.1.",
  addressErrors: {
    format: "Enter an address from 192.168.1.2 to 192.168.1.254",
    factory: "192.168.1.1 is the factory-default router's own address: pick another",
  },
  noPorts:
    "This gateway's LAN ports sit on a switch chip (swconfig), which the adoption port can't use.",
  leaves: (port: string) =>
    `${port} stops carrying your networks: a device plugged into it now loses its connection.`,
  overlap:
    "No network may use 192.168.1.0/24 while the site has an adoption port: renumber it first if one does.",
  edit: "Edit",
  save: "Save",
  cancel: "Cancel",
  message: (port: string) => `Adoption port ${port}`,
  removed: "Adoption port removed",
  /** On the Waiting for adoption card. */
  setUp: "Set up an adoption port",
  setUpHint: "to adopt factory-default routers on the bench.",
  on: (port: string) => `Adoption port: ${port} on the gateway`,
  open: "Ports tab",
} as const;

export const ports = {
  /** The gateway's port set aside for adoptions, which carries no network. */
  adoption: "Adoption port",
  title: "Ethernet ports",
  description:
    "Which networks each port carries. A trunk carries the default network untagged and every VLAN tagged; an access port carries one network only.",
  loading: "Loading the ports",
  none: "board.json lists no LAN ports on this device.",
  unmanaged:
    "uniwrt doesn't manage this device's network package, so applying leaves its ports as they are. Choose network in the Config tab first.",
  port: "Port",
  link: "Link",
  down: "No link",
  speed: (mbps: number | null) =>
    mbps === null ? "Up" : mbps >= 1000 ? `${mbps / 1000} Gb/s` : `${mbps} Mb/s`,
  native: "Untagged",
  nativeNone: "None",
  tagged: "Tagged",
  taggedModes: { all: "All VLANs", none: "None", only: "Some" } as Record<string, string>,
  trunk: "Trunk",
  access: (name: string) => `Access: ${name}`,
  off: "Carries nothing",
  custom: "Custom",
  missing: "Not on this device: render leaves it out",
  noVlans: "No network has a VLAN yet, so ports carry the default network only.",
  backhaul: "Mesh backhaul",
  backhaulOn: "Allowed",
  backhaulOff: "Opted out",
  backhaulToggle: (port: string) => `Mesh backhaul on ${port}`,
  backhaulNote:
    "Mesh backhaul: when a port is a cable to another managed device, batman-adv may take it over (it leaves the LAN). Opt a port out to keep it a plain port.",
  wiredOff:
    "The site's mesh doesn't run over cables (Wi-Fi page), so no port carries the backhaul.",
  switchPort: "A switch port can't carry it",
  edit: "Edit",
  cancel: "Cancel",
  save: "Save",
  adminOnly: "Only admins can change the ports.",
  message: (node: string) => `Ports of ${node}`,
} as const;

/** Strings only the radio dialog uses. */
export const radioDialog = {
  discard: "Discard your unsaved changes?",
} as const;
