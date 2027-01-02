/**
 * The security feature's strings: the shared table (`lib/strings`) plus the sections only this
 * feature uses, which load with its chunks. Its files import this module as `strings`.
 */
export * from "../../lib/strings";

export const security = {
  title: "Security",
  description:
    "The gateway's firewall: which networks reach which, the ports open to the internet, and UPnP.",
  loading: "Loading the firewall",
  adminOnly: "Only admins can change the firewall.",
  noGateway: {
    title: "No gateway yet",
    description: "Adopt your main router first: its firewall guards the networks.",
  },
  unmanaged: (name: string) =>
    `uniwrt doesn't manage the firewall package on ${name}, so applying leaves its firewall as it is. Choose it in its configuration first.`,
  manage: "Open its configuration",
  edit: "Edit",
  cancel: "Cancel",
  save: "Save",
  close: "Close",
  matrix: {
    title: "Traffic between networks",
    description:
      "Each row's clients may open connections to the columns marked Allow. Replies to connections the other side opened always pass.",
    label: "Traffic between networks",
    from: "From",
    internet: "Internet",
    allow: "Allow",
    block: "Block",
    repliesOnly: "Replies only",
    self: "Same network",
    /** A cell's name, such as `Guest to Default: Block`. */
    cell: (from: string, to: string, state: string) => `${from} to ${to}: ${state}`,
    changed: "Changed from the purpose's default",
    reset: "Reset to defaults",
    legend:
      "Clients on Guest, IoT and custom networks reach the gateway for addresses and names only; the default and management networks reach everything.",
    message: "Traffic between networks",
    /** The tunnels' zones, rows like the default network's (D-140). */
    zones: { vpn: "WireGuard VPN", tailscale: "Tailscale" },
    tunnels: "WireGuard and Tailscale peers start out like the default network.",
  },
  forwards: {
    title: "Port forwards",
    description:
      "Ports on the internet address that lead to a host on your networks. Give the hosts a fixed address (Fix IP on the client's page).",
    add: "New forward",
    none: "No port forwards.",
    off: "Off",
    noReflection: "Not from inside",
    onlyFrom: (source: string) => `Only from ${source}`,
    edit: (name: string) => `Edit ${name}`,
    proto: { tcp: "TCP", udp: "UDP", tcp_udp: "TCP and UDP" } as Record<string, string>,
    to: (host: string, ports: string) => `${host} port ${ports}`,
    dmzTitle: "DMZ host",
    dmzDescription:
      "Gets every connection from the internet that no forward claims. Its every service is exposed, so prefer forwards.",
    dmzNone: "No DMZ host.",
    dmzHost: "Host address",
    dmzRemove: "Remove the DMZ host",
    dmzConfirm: {
      title: "Remove the DMZ host?",
      body: (host: string) =>
        `Connections from the internet that no forward claims stop reaching ${host}. Services it runs for the internet stop working once you apply.`,
      confirm: "Remove",
      cancel: "Cancel",
    },
    dmzMessage: (host: string | null) => (host ? `DMZ host ${host}` : "DMZ host removed"),
  },
  forward: {
    titleNew: "New port forward",
    title: (name: string) => `Port forward ${name}`,
    name: "Name",
    nameHint: "Such as Game server.",
    enabled: "On",
    enabledHint: "An off forward stays saved but opens nothing.",
    proto: "Protocol",
    ports: "Internet ports",
    portsHint: "A port, such as 443, or a range, such as 27015-27030.",
    to: "Host",
    toHint: "The address of a host on one of your networks.",
    toPort: "Host port",
    toPortHint: "Empty is the same port. A range keeps its length.",
    source: "Only from",
    sourceHint: "An address or subnet, such as 203.0.113.0/24; empty is anywhere.",
    reflection: "Reachable from inside too",
    reflectionHint:
      "Hosts on your networks reach it through the internet address too (NAT reflection).",
    delete: "Delete forward",
    discard: "Discard your unsaved changes?",
    confirmDelete: (name: string) => `Delete ${name}? Its ports close once applied.`,
    message: (name: string) => `Port forward ${name}`,
    messageNew: (name: string) => `New port forward ${name}`,
    messageDelete: (name: string) => `Port forward ${name} deleted`,
    errors: {
      name: "A name of 1 to 48 characters",
      nameSpaces: "A name has no spaces around it",
      nameDmz: "The DMZ host has this name",
      nameTaken: "Another forward has this name",
      ports: "A port 1 to 65535, or a range such as 8000-8100",
      toPort: "The host's ports are 1 to 65535",
      ip: "Not an IPv4 address",
      offNetworks: "Not on any of your networks",
      gateway: "The gateway's own address",
      notHost: (subnet: string) => `Not a host's address in ${subnet}`,
      source: "An address or a subnet, such as 203.0.113.0/24",
      clash: (name: string) => `${name} already forwards these ports`,
    },
  },
  upnp: {
    title: "UPnP and NAT-PMP",
    description:
      "Lets games, consoles and calls open ports for themselves, and only for themselves, from port 1024 up.",
    enabled: "Let clients open ports",
    networks: "On these networks",
    noNetworks: "Choose at least one network",
    noIpv4: "No IPv4",
    unmanaged: (name: string) =>
      `${name} doesn't manage the upnpd package yet: choose it in its configuration, and the apply installs miniupnpd.`,
    message: (on: boolean) => (on ? "UPnP on" : "UPnP off"),
    networksMessage: "UPnP networks",
    mappings: "Open ports",
    mappingsLabel: "Ports opened through UPnP",
    mappingsNone: "No client has opened a port.",
    mappingsOff: "UPnP is off.",
    mappingsHint: "Read from the gateway every minute.",
    columns: {
      proto: "Protocol",
      port: "Port",
      client: "Client",
      clientPort: "Client port",
      description: "For",
      expires: "Expires in",
    },
    never: "Never",
  },
  errors: {
    refused: "The site refused the change:",
  },
} as const;
