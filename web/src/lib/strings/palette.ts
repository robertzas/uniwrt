export const palette = {
  open: "Search or run a command",
  title: "Command palette",
  search: "Search",
  placeholder: "Search pages, devices, clients, help and commands…",
  empty: (query: string) => `Nothing matches “${query}”.`,
  groups: {
    navigate: "Go to",
    devices: "Devices",
    clients: "Clients",
    appearance: "Appearance",
    account: "Account",
    help: "Help",
  },
  adopt: "Adopt a device",
  skin: (label: string) => `Use the ${label} skin`,
  theme: (label: string) => `Use the ${label.toLowerCase()} theme`,
  hint: { move: "to move", run: "to run", close: "to close" },
} as const;
