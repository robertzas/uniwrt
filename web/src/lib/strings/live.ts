export const live = {
  reconnecting: "Live updates paused. Reconnecting…",
  topicsCap: (max: number) => `At most ${max} live topics can be open at once.`,
  protocolError: (message: string) => `Live updates reported: ${message}`,
} as const;
