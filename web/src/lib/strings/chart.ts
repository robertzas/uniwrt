export const chart = {
  range: "Range",
  rangeNames: {
    "1h": "Last hour",
    "6h": "Last 6 hours",
    "24h": "Last 24 hours",
    "7d": "Last 7 days",
    "30d": "Last 30 days",
    "1y": "Last year",
  },
  loading: "Loading",
  empty: "No data in this range.",
  failed: "The data could not be loaded; trying again shortly.",
  zoomHint: "Drag across a chart to zoom in.",
  resetZoom: "Reset zoom",
  window: (from: string, to: string) => `${from} – ${to}`,
  resolution: {
    raw: "15-second averages",
    minute: "1-minute averages",
    hour: "Hourly averages",
  },
  live: "Live samples",
} as const;
