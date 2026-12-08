export const page = {
  soon: "Arrives in an upcoming release",
  /** What empty pages offer as their next step (D-148). */
  next: {
    adopt: "Adopt a device",
    adoptGateway: "Adopt your gateway",
    setUpRouter: "Set up a new router",
    wifi: "Set up Wi-Fi",
    devices: "All devices",
    clients: "All clients",
  },
  error: {
    title: "This page hit a problem",
    description: "The rest of the app still works. Try again, or reload if it keeps happening.",
    retry: "Try again",
  },
  notFound: {
    title: "Page not found",
    description: "There is nothing at this address. It may have moved, or the link is incomplete.",
    home: "Go to the dashboard",
  },
} as const;
