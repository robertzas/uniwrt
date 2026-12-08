export const health = {
  checking: "Connecting",
  online: "Online",
  offline: "Unreachable",
  version: (version: string) => `v${version}`,
  details: (commit: string, builtAt: string) => `Commit ${commit}, built ${builtAt}`,
  unreachable: "The controller is not answering. Live data resumes when it is back.",
} as const;
