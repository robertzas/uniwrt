export const auth = {
  username: "Username",
  password: "Password",
  showPassword: "Show password",
  hidePassword: "Hide password",
  tooMany: (seconds: number) => `Too many attempts. Try again in ${seconds} s.`,
  signIn: {
    title: "Sign in",
    description: "Welcome back. Sign in to manage your network.",
    submit: "Sign in",
    pending: "Signing in…",
  },
  trust: {
    link: "Trust this controller's certificate",
    body: "Your browser warns because the controller signs its own certificate. Download its CA, check the fingerprint, and install it as a trusted root on this device: the warning is gone for good.",
    download: "Download the CA",
    fingerprint: "SHA-256 fingerprint",
    loading: "Reading the fingerprint…",
    failed: "The fingerprint could not be read.",
  },
  setup: {
    title: "Create the admin account",
    description:
      "This controller has no users yet. The account you create here manages the whole network.",
    confirm: "Confirm password",
    mismatch: "The passwords don't match.",
    minChars: (count: number) => `At least ${count} characters. A long passphrase works best.`,
    closesIn: (minutes: number) =>
      `Setup stays open for ${minutes} more ${minutes === 1 ? "minute" : "minutes"}.`,
    submit: "Create account",
    pending: "Creating…",
  },
  closed: {
    title: "Setup is closed",
    description:
      "For safety, first-run setup stays open only for 10 minutes after the controller starts. Restart the controller, then reload this page.",
    retry: "Check again",
  },
  unreachable: {
    title: "Can't reach the controller",
    description: "It may be restarting. This page tries again when you ask.",
    retry: "Try again",
  },
  loading: "Loading",
} as const;
