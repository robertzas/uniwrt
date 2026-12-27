export const account = {
  label: "Account",
  signOut: "Sign out",
  role: { admin: "Administrator", viewer: "Viewer" },
  sessionEnded: "Your session ended. Sign in again to continue.",
  /** Changing your own password (security.md, Users; D-153). */
  password: {
    open: "Change password…",
    title: "Change your password",
    description: "Your other sessions end. This one stays signed in.",
    current: "Current password",
    new: "New password",
    confirm: "New password again",
    minChars: (count: number) => `At least ${count} characters.`,
    tooShort: (count: number) => `Use at least ${count} characters.`,
    mismatch: "The passwords don't match.",
    cancel: "Cancel",
    discard: "Discard your changes to the password?",
    submit: "Change password",
    pending: "Changing…",
    done: "Password changed",
    doneHint: "Your other sessions ended.",
  },
} as const;
