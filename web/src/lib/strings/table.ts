export const table = {
  scrollHint:
    "Scroll the table with the arrow keys, Page Up, Page Down, Home or End. Show all rows to browse them without scrolling.",
  showAll: (count: number) => `Show all ${count.toLocaleString()} rows`,
  showFewer: "Show fewer rows",
} as const;
