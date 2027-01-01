/** Zero-touch provisioning: the inbox, pre-approvals, and setting up new devices (adoption.md, Paths B and D). */
export const ztp = {
  title: "Waiting for adoption",
  description:
    "New devices set up for uniwrt call home here, and factory-default ones plugged into the adoption port show up. Check each one's host key, then adopt it.",
  add: "Set up a device",
  empty:
    "No device is waiting. Set one up with a one-liner or a first-boot script, and it calls home here.",
  loadFailed: "The devices waiting for adoption could not be loaded.",
  seen: (when: string) => `Last called ${when}`,
  builtFor: (role: string) => `Built as ${role.toLowerCase()}`,
  unnamed: "Unnamed device",
  /** A device found on the gateway's adoption port (Path C). */
  port: {
    seen: (when: string) => `Last seen ${when}`,
    on: (port: string) => `On the adoption port (${port})`,
    locked: "Root password set",
    lockedHint:
      "Its root password is set, so nothing more could be read. Adopting it needs that password.",
    dismissHint: "It shows up again when it's plugged in again.",
    adoptHint:
      "uniwrt sets it up through the gateway, then lends it the adoption port on the LAN to install its packages and apply its configuration. Keep it plugged in until it says to unplug it.",
    roleHint: "A device on the adoption port becomes an access point or a bridge.",
    password: "Root password",
    passwordHint: "Its root password is set. The vault keeps it.",
  },
  /** Adoptions from the adoption port, followed after the inbox drops the device (D-107). */
  bench: {
    title: "On the adoption port",
    adopting: (name: string) => `Adopting ${name}`,
    placeIt: (name: string) =>
      `${name} is adopted and set up. Unplug it and place it: it joins through the mesh or any Ethernet port and keeps its address.`,
    unconfigured: (name: string) =>
      `${name} is adopted, but its configuration wasn't applied. Keep it plugged in and apply the site from Review.`,
    close: "Close",
  },
  adopt: "Adopt",
  dismiss: "Dismiss",
  dismissHint: "It shows up again when it next calls home.",
  adopting: "Adopting",
  retry: "Try again",
  approvals: {
    title: "Pre-approved",
    description: "Devices adopted as soon as they call home. Each approval is used once.",
    add: "Pre-approve a device",
    expires: (when: string) => `Expires ${when}`,
    awaiting: "Reset; its device is adopted back into its record (never expires)",
    withdraw: "Withdraw",
    by: (user: string) => `by ${user}`,
  },
  form: {
    mac: "MAC address",
    macHint: "The address on the device's label, such as 94:83:c4:12:34:56.",
    macInvalid: "Enter a MAC address, such as 94:83:c4:12:34:56.",
    name: "Name",
    nameHint: "Optional: the device's hostname is used otherwise.",
    role: "Role",
    roleImage: "As built",
    roleImageHint: "The role its image or command was made for; else detected.",
    cancel: "Cancel",
    approve: "Pre-approve for 7 days",
    approving: "Saving…",
  },
  confirm: {
    title: (name: string) => `Adopt ${name}`,
    description:
      "uniwrt logs in with its own key, which the device trusts, pins this host key and replaces the root password with one the vault keeps.",
    fingerprint: "Host key fingerprint",
    details: (model: string, release: string) => `${model} · OpenWrt ${release}`,
    submit: "It matches, adopt",
    starting: "Starting…",
  },
  setup: {
    title: "Set up a new device",
    description:
      "The device gets uniwrt's key, a random root password, a DHCP client on all its ports, no DHCP server and no Wi-Fi, then calls home.",
    role: "Role",
    tabs: { image: "Build an image", oneLiner: "One-liner", script: "First-boot script" },
    image: {
      intro:
        "For a new device: uniwrt asks OpenWrt's build service (ASU) for an image of its model with the mesh packages and the first-boot script. Flash it, plug any of its ports into your network, and it appears under Waiting for adoption.",
      release: "OpenWrt release",
      latest: "latest",
      model: "Model",
      search: "Search by vendor or model",
      searchHint: (count: number) => `${count.toLocaleString()} models in this release.`,
      loadingModels: "Loading the models…",
      noMatch: "No model matches. Try the vendor's name or part of the model number.",
      more: (count: number) => `${count.toLocaleString()} more: keep typing to narrow down.`,
      change: "Change",
      build: "Build the image",
      starting: "Asking ASU…",
      another: "Build another",
      tryAgain: "Try again",
      state: {
        queued: (position: number | null) =>
          position ? `Queued at ASU: ${position} ahead.` : "Queued at ASU.",
        building: (step: string) => `ASU is building the image: ${step}.`,
        done: "The image is ready.",
        failed: "ASU couldn't build the image.",
      },
      step: {
        init: "starting",
        container_setup: "preparing the image builder",
        validate_revision: "checking the release",
        validate_manifest: "checking the packages",
        building_image: "building",
        signing_images: "signing",
      } as Record<string, string>,
      wait: "This takes a minute or a few, more when ASU is busy. You can close this dialog and build again later: ASU keeps the image.",
      kind: {
        factory: "Factory image",
        sysupgrade: "Sysupgrade image",
      } as Record<string, string>,
      kindHint: {
        factory: "For the first flash, from the vendor's firmware.",
        sysupgrade: "For a device already running OpenWrt.",
      } as Record<string, string>,
      download: "Download",
      downloadUnavailable: "Download unavailable",
      sha256: "SHA-256",
      github: (repo: string, name: string) => `${repo} · ${name}`,
      githubHint: (published: string | null, prerelease: boolean) =>
        [prerelease ? "Prerelease" : "Release", published && `published ${published}`]
          .filter(Boolean)
          .join(", "),
      githubFiles: (repo: string) => `The release's images on ${repo}`,
      githubNote:
        "Flashed as it is: your build, with the packages you built it with. The device keeps its settings.",
      packages: (added: string[], removed: string[]) =>
        `Adds ${added.join(", ")}${removed.length ? `, replacing ${removed.join(", ")}` : ""}.`,
      flashing: "How to flash this model",
      noSecrets:
        "ASU is a public service: the image holds no secrets, only uniwrt's public key and where to find it.",
    },
    oneLiner: {
      intro:
        "For a device already running OpenWrt: plug its WAN port into your network, open a shell on it (SSH or the console), and paste this command.",
      make: "Make a command",
      making: "Making…",
      copy: "Copy",
      copied: "Copied",
      another: "Make another",
      withdraw: "Withdraw",
      withdrawFailed: "The command could not be withdrawn",
      expires: (when: string) => `Single-use; expires ${when}.`,
      state: {
        waiting: "Waiting for the device to fetch the script.",
        fetched: (from: string) => `Fetched from ${from}. Waiting for the device to call home.`,
        used: (mac: string) => `${mac} called home and is being adopted below.`,
        expired: "This command expired or was withdrawn: make another.",
      },
      safety:
        "The command runs the script only if its SHA-256 matches, so nobody on the network can swap it. Its token is only good once, for 15 minutes.",
      after:
        "The device prints its host key, then reloads its network, which ends your session. Compare the key with the one shown here before adopting.",
      noGateway: "The one-liner sets up access points and bridges.",
    },
    script: {
      intro:
        'For a new image: add the script as "Script to run on first boot (uci-defaults)" in the OpenWrt Firmware Selector, or as files/etc/uci-defaults/99-uniwrt in the Image Builder. Flash the image, plug the device in, and it calls home.',
      download: "Download the script",
      noSecrets: "The script holds no secrets: uniwrt's public key and where to find it.",
    },
    close: "Close",
  },
} as const;
