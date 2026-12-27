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
} as const;
