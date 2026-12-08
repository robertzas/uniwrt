export const nav = {
  label: "Main",
  open: "Open navigation",
  close: "Close navigation",
  dashboard: {
    label: "Dashboard",
    description: "Network health, internet quality and recent events at a glance.",
  },
  topology: {
    label: "Topology",
    description: "A live map of the gateway, the mesh access points and every client.",
  },
  devices: {
    label: "Devices",
    description: "Adopt routers and access points, then manage each one or the whole fleet.",
  },
  clients: {
    label: "Clients",
    description: "Every connected client, with signal, roaming history and traffic.",
  },
  wifi: {
    label: "Wi-Fi",
    description: "Wireless networks, bands, roaming, steering and the mesh.",
  },
  networks: {
    label: "Networks",
    description: "LAN, VLANs, DHCP and DNS for every network segment.",
  },
  internet: {
    label: "Internet",
    description: "WAN setup with ISP presets, connectivity tests and failover.",
  },
  security: {
    label: "Security",
    description: "Firewall zones, port forwards and node hardening.",
  },
  vpn: {
    label: "VPN",
    description: "WireGuard for phones, laptops and other sites, and Tailscale on the gateway.",
  },
  insights: { label: "Insights" },
  logs: {
    label: "Logs",
    description: "Search and live-tail the logs of every node, with explanations.",
  },
  events: {
    label: "Events",
    description:
      "What happened across the network: devices, internet, mesh, clients and warnings worth knowing.",
  },
  alerts: {
    label: "Alerts",
    description:
      "What needs attention now, what fired before, the rules that watch the network and maintenance windows.",
  },
  metrics: {
    label: "Metrics",
    description: "Throughput, latency and resource use over time.",
  },
  rf: {
    label: "RF",
    description: "Channel occupancy, interference and how your devices hear each other.",
  },
  floorPlans: {
    label: "Floor plans",
    description: "Place access points on a floor plan and see the coverage.",
  },
  updates: {
    label: "Updates",
    description: "Firmware for every node, rolled out in safe waves.",
  },
  settings: {
    label: "Settings",
    description: "The site, notifications, revisions, backups, users and support.",
  },
} as const;
