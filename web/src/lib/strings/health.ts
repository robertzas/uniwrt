export const health = {
  checking: "Connecting",
  online: "Online",
  degraded: "Degraded",
  offline: "Unreachable",
  reconnecting: "Reconnecting",
  reconnectingTitle: "Live updates paused. Reconnecting…",
  degradedTitle: (checks: string) =>
    checks === ""
      ? "Some controller readiness checks are failing. See the event log or Settings → Support."
      : `Controller checks failing: ${checks}. See the event log or Settings → Support.`,
  version: (version: string) => `v${version}`,
  details: (commit: string, builtAt: string) => `Commit ${commit}, built ${builtAt}`,
  unreachable: "The controller is not answering. Live data resumes when it is back.",
  trigger: (state: string, version?: string) =>
    version ? `Controller status: ${state}, ${`v${version}`}` : `Controller status: ${state}`,
  popover: {
    title: "Controller status",
    commit: "Commit",
    built: "Built",
    failedChecks: "Failed checks",
    allChecksOk: "All readiness checks pass.",
    storage: "Storage",
    storageOk: "Space is available.",
    storageLow: "Low on space.",
    storageNote: "Exact volume and database sizes are in the support bundle.",
    noStorage: "Storage use has not been sampled yet.",
  },
} as const;
