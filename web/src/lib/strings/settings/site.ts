export const tabs = {
  site: "Site",
  notifications: "Notifications",
  revisions: "Revisions",
  backups: "Backups",
  users: "Users",
  support: "Support",
} as const;

/** Settings → Users (security.md, Users; D-153). */
export const users = {
  title: "Users",
  description: "Who can sign in, and what each can do.",
  count: (users: number, admins: number) =>
    `${users} ${users === 1 ? "user" : "users"}, ${admins} ${admins === 1 ? "administrator" : "administrators"}`,
  adminOnly: "Only administrators see and manage users.",
  loading: "Loading users",
  failed: "Couldn't load the users.",
  retry: "Try again",
  add: "Add user",
  columns: {
    username: "Username",
    role: "Role",
    lastActive: "Last active",
    added: "Added",
    actions: "Actions",
  },
  you: "You",
  activeNow: "Now",
  ago: (duration: string) => `${duration} ago`,
  notSignedIn: "Not signed in",
  edit: (name: string) => `Edit ${name}`,
  remove: (name: string) => `Delete ${name}`,
  cantRemoveSelf: "You can't delete your own account. Another administrator can.",
  roles: {
    admin: "Manages everything: devices, settings and users.",
    viewer: "Sees every page but changes nothing, and can't open what reveals secrets.",
  },
  dialog: {
    addTitle: "Add a user",
    addDescription: "Give them the password yourself. They can change it from their account menu.",
    editTitle: (name: string) => `Edit ${name}`,
    editDescription: "Saving a new role or password signs them out everywhere.",
    username: "Username",
    usernameHint: "Letters, digits, dots, underscores or hyphens.",
    role: "Role",
    password: "Password",
    newPassword: "New password",
    keepPassword: "Leave empty to keep it",
    ownPassword: "Change your own password from the account menu.",
    lastAdmin: "The only administrator stays one. Make another user an administrator first.",
    cancel: "Cancel",
    discard: "Discard this user's changes?",
    add: "Add user",
    save: "Save",
    pending: "Saving…",
  },
  added: (name: string) => `Added ${name}`,
  saved: (name: string) => `Saved ${name}`,
  savedHint: "They were signed out everywhere.",
  removeTitle: (name: string) => `Delete ${name}?`,
  removeDetail:
    "They're signed out everywhere and can't sign in again. The audit log keeps their name.",
  removeConfirm: "Delete",
  removed: (name: string) => `Deleted ${name}`,
  changeFailed: "Couldn't change the user",
} as const;

export const support = {
  title: "Support bundle",
  description:
    "One file to attach to a bug report: the controller's data and a fresh snapshot of every online device.",
  contents: [
    "Versions, the site's latest revision (secrets stay in the vault) and the devices with their status",
    "The last 24 hours of events and logs, the WAN monitor and the controller's own log",
    "Each device's facts and, for those online, its UCI configuration and a snapshot: status, addresses, routes, neighbors, dmesg and logread",
  ],
  masked:
    "Passwords and keys are masked, but logs and configurations still name your devices, networks and clients: look it over before sharing it.",
  download: "Download the bundle",
  collecting: "Collecting… reading every online device can take a minute.",
  done: (name: string) => `Saved ${name}`,
  adminOnly: "Only admins can download the support bundle.",
} as const;

export const backups = {
  title: "Controller backups",
  hint: (at: string) =>
    `Every night at ${at} (site time), an encrypted file of the whole controller: devices, settings, users, all history, the vault and its key. The newest 7 are kept.`,
  loading: "Loading the backups",
  backUp: "Back up now",
  backingUp: "Backing up…",
  backedUp: "Controller backed up",
  backUpFailed: "Couldn't back up the controller",
  noPassphrase: "No backups are taken until a passphrase is set.",
  noPassphraseViewer: "No backups are taken until an admin sets a passphrase.",
  lastOk: (when: string) => `Last backup ${when}.`,
  lastFailed: (when: string) => `The backup at ${when} failed`,
  dir: (dir: string) => `Kept in ${dir}`,
  extraDir: (dir: string) => `and copied to ${dir}`,
  noExtraDir:
    "Start the controller with --backup-dir (UNIWRT_BACKUP_DIR) to copy each one off this host, to a NAS for example.",
  none: "No backups yet.",
  taken: (when: string) => `Taken ${when}`,
  copied: "Copied",
  notCopied: "Not copied",
  download: "Download",
  downloadLabel: (when: string) => `Download the backup taken ${when}`,
  adminOnly: "Only admins take, download and restore backups: a backup holds every secret.",
  passphrase: {
    title: "Passphrase",
    hintSet:
      "Set. Backups are encrypted with it, and nobody can open one without it: keep it in a password manager. A new one applies to the backups taken from then on.",
    hintUnset:
      "Backups are encrypted with it, and nobody can open one without it: keep it in a password manager.",
    label: "New passphrase",
    minChars: (count: number) => `At least ${count} characters.`,
    confirm: "Confirm passphrase",
    mismatch: "The passphrases don't match.",
    set: "Set passphrase",
    change: "Change passphrase",
    saved: "Passphrase saved",
  },
  restore: {
    title: "Restore",
    hint: "Replace this controller's whole state with a backup's, such as when moving it to a new host. It restarts to do so.",
    action: "Restore from a file…",
    staged: "A backup is waiting to be restored.",
    resume: "Continue",
    dialogTitle: "Restore a controller backup",
    firstRunTitle: "Restore a backup",
    firstRunLink: "Moving a controller? Restore a backup instead.",
    choose: "Choose a backup file (uniwrt-backup-….tar.gz.age).",
    file: "Backup file",
    upload: "Upload",
    uploading: (size: string) => `Uploading ${size}…`,
    uploaded: (size: string) =>
      `Uploaded (${size}). Open it with the passphrase it was taken with.`,
    passphrase: "Backup passphrase",
    unlock: "Open",
    unlocking: "Checking the whole file…",
    takenAt: "Taken",
    version: "By uniwrt",
    schema: "Database schema",
    replaces:
      "Everything on this controller is replaced by the backup: devices, settings, users, history and secrets. What it replaces is kept in the data directory's restore/previous.",
    firstRun:
      "This controller takes on the backup's network, users and history. Sign in with one of its accounts afterwards.",
    signInAfter: "Afterwards, sign in with an account of the backup.",
    apply: "Restore and restart",
    discard: "Discard",
    discarded: "Restore discarded",
    cancel: "Cancel",
    restarting: "Restarting with the backup…",
    restartingHint: "This page reloads once the controller is back.",
    lost: "The controller hasn't come back. Check its log; a container needs a restart policy (--restart unless-stopped) to start again by itself.",
    reload: "Reload",
  },
} as const;

export const site = {
  title: "Site",
  description: "What the whole site shares: its name, where it is and its clock.",
  loading: "Loading the site",
  adminOnly: "Only admins can change the site.",
  name: "Name",
  nameError: "A name is 1 to 64 characters.",
  country: "Country",
  countryHint:
    "Sets the radios' regulatory domain: the channels and power they may use. A wrong country is illegal on the air.",
  pickCountry: "Choose a country",
  timezone: "Time zone",
  timezoneHint: "The devices' clocks and logs, and the WLANs', restarts' and LEDs' schedules.",
  save: "Save",
  message: "Edit the site's settings",
} as const;

export const certificate = {
  title: "HTTPS certificate",
  description:
    "The controller signs its own certificate with a local CA. Trust the CA on each device you use, and the browser's warning is gone for good.",
  loading: "Reading the certificate",
  ca: "Local CA",
  fingerprint: "CA fingerprint (SHA-256)",
  fingerprintHint:
    "Compare it with the downloaded file's before you trust it: openssl x509 -in uniwrt-ca.crt -noout -fingerprint -sha256",
  caExpires: "CA expires",
  names: "Names covered",
  expires: "Certificate expires",
  renews: "Renewed 30 days before.",
  download: "Download the CA",
  copy: "Copy the fingerprint",
  copied: "Fingerprint copied",
  howTo: "How to trust it",
} as const;

export const schedules = {
  title: "Schedules",
  description: (zone: string) =>
    `Run by the controller on managed devices, in the site's time zone (${zone}). They change nothing in the devices' configuration, so they need no apply.`,
  saved:
    "The controller follows them from now on, without an apply: nothing changes in the devices' configuration.",
  adminOnly: "Only admins can change the schedules.",
  reboot: "Scheduled restarts",
  rebootOn: "Restart the devices on a schedule",
  rebootHint:
    "One at a time, the farthest first and the gateway last, as Restart does. A device offline or busy waits up to an hour, then the restart is missed (an event says why).",
  leds: "LEDs off",
  ledsOn: "Turn the LEDs off at certain times",
  ledsHint:
    "Every LED goes dark within these times and comes back as it was after them. A restart lights them until the controller turns them off again.",
  next: (when: string) => `Next restart: ${when}`,
  followers: (names: string) => `Followed by ${names}`,
  noFollowers: "No managed device follows it yet.",
  ownTime: (name: string, when: string) => `${name} (its own: ${when})`,
  save: "Save",
  cancel: "Cancel",
  message: "Edit the site's schedules",
} as const;

export const fileImport = {
  title: "Import a site file",
  crumb: "Import a file",
  description:
    "Reads a file exported from uniwrt, here or on another controller, into the site as its next revision. Devices are matched by MAC address.",
  adminOnly: {
    title: "Only admins import",
    description: "An admin imports a site file and saves it as a revision.",
  },
  file: "Site file",
  choose: "A .json file from Export on the Revisions tab.",
  notJson: "This file isn't JSON: choose a file exported from uniwrt.",
  notSite: "This JSON isn't a uniwrt site file.",
  read: (revision: number, version: string, at: string) =>
    `Revision ${revision} of uniwrt ${version}, exported ${at}`,
  holdsSecrets: "It holds secrets, sealed under a passphrase.",
  noSecrets: "It holds no secrets: the site keeps its own where the paths match.",
  passphrase: "Passphrase",
  passphraseHint:
    "The one chosen at export. Leave it empty to import without the file's secrets: the site keeps its own where the paths match.",
  preview: "Preview",
  previewing: "Reading the file…",
  failed: "The file could not be imported",
  into: (base: number) => `Into revision ${base}`,
  from: (revision: number, version: string, at: string) =>
    `From revision ${revision} of uniwrt ${version}, exported ${at}`,
  upgraded: (schema: number) => `Upgraded from schema ${schema}`,
  notOpened: "The file's secrets weren't opened: the site keeps its own where the paths match.",
  enterPassphrase: "Enter the passphrase",
  another: "Choose another file",
  again: "Preview again",
  count: {
    changes: (n: number) =>
      n === 0 ? "Nothing new" : `${n} ${n === 1 ? "change" : "changes"} to the site`,
    matched: (n: number, of: number) => `${n} of ${of} ${of === 1 ? "device" : "devices"} matched`,
    missing: (n: number) => `${n} ${n === 1 ? "secret" : "secrets"} missing`,
  },
  ready: (next: number) =>
    `Accepting saves this as revision ${next}. Nothing changes on the devices until you review and apply it.`,
  nothing: "The site holds everything the file holds already: there is nothing to import.",
  blocked:
    "The file's document has errors uniwrt can't fix here: correct the file, then import it again.",
  needsSecrets: "Give the missing secrets below to accept it.",
  stale: (head: number) =>
    `Revision ${head} was saved since this preview: preview the file again to import into it.`,
  errors: "Why it can't be accepted",
  warnings: "Warnings",
  message: "Revision message",
  messageHint: "Optional; it names the file's revision and uniwrt version when empty.",
  accept: (next: number) => `Accept as revision ${next}`,
  accepting: "Saving…",
  acceptFailed: "The import could not be saved",
  changesTitle: "Changes to the site",
  changesHint: "What the site's configuration becomes; secrets only as set or not.",
  noChanges: "None: the site already holds this.",
  devices: "Devices",
  devicesHint:
    "Each device of the file takes the adopted device with its MAC address; its settings move with it.",
  inFile: "In the file",
  here: "Here",
  unmatched: "Not adopted here: its settings are left out",
  keeps: "Not in the file: keeps its settings",
  noDevices: "The file names no device settings.",
  secrets: "Secrets",
  secretsHint: "Where each secret's value comes from. Values are sealed in the vault on accept.",
  source: {
    file: "From the file",
    kept: "Kept from the site",
    missing: "Missing",
    generated: "Made anew on accept",
  },
  missingHint: "Give it a value, or leave it empty to save without it.",
  value: (path: string) => `Value of ${path}`,
  noSecretsIn: "The imported document sets no secrets.",
} as const;
