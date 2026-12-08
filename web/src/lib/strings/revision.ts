/** A change saved as the site's next revision (`ui/SavedRevision`). */
export const revision = {
  saved: (revision: number) =>
    `Saved as revision ${revision}. Review and apply it to change the devices.`,
  review: "Review and apply",
  staged: (revision: number) =>
    `Saved as revision ${revision}. The setup's review applies it with the rest.`,
} as const;
