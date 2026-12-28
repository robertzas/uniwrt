export const firmware = {
  title: "Firmware",
  description:
    "The OpenWrt release on each device and the upgrades on offer: from OpenWrt's build service (ASU), its official images, a GitHub release or an uploaded image.",
  loading: "Reading the firmware catalog…",
  refresh: "Check again",
  columns: {
    device: "Device",
    running: "Running",
    upgrade: "Upgrade",
    source: "Source",
    state: "State",
  },
  /** The catalog's summary: `total` devices, of which `upgradable`, `listed` and `unknown`. */
  summary: (total: number, upgradable: number, listed = 0, unknown = 0) => {
    const devices = (n: number) => `${n} ${n === 1 ? "device" : "devices"}`;
    const parts = [
      upgradable > 0 && `${upgradable} of ${devices(total)} can upgrade`,
      listed > 0 && `${devices(listed)} with GitHub releases to choose from`,
    ].filter(Boolean);
    if (parts.length > 0) return parts.join(" · ");
    if (unknown > 0) return `No upgrade known for ${devices(unknown)}: see why below`;
    return `All ${total === 1 ? "device is" : `${total} devices are`} up to date`;
  },
  upToDate: "Up to date",
  available: "Upgrade available",
  listed: "Builds available",
  older: (n: number) => `and ${n} older`,
  unknown: "Unknown",
  prerelease: "Prerelease",
  source: {
    site: (repo: string | null) =>
      repo === null ? "Site default · OpenWrt" : `Site default · ${repo}`,
    asu: "OpenWrt · built by ASU",
    official: "OpenWrt · official image",
    github: (repo: string) => `GitHub · ${repo}`,
    change: "Change",
    title: (name: string) => `Image source of ${name}`,
    description:
      "Where this device's upgrades come from. A GitHub repo is offered the newest five releases with an image named for its board.",
    options: {
      site: "Site default",
      asu: "OpenWrt, built by ASU",
      official: "OpenWrt, official image",
      github: "Another GitHub repo",
    } as Record<string, string>,
    hints: {
      site: (repo: string | null) =>
        repo === null
          ? "OpenWrt's releases, as the site sets no GitHub repo."
          : `The releases of ${repo}, the site's repo.`,
      asu: "OpenWrt's releases, built with the device's packages.",
      official: "OpenWrt's releases as published; its packages are installed after the upgrade.",
      github: "The releases of a repo with builds for this device.",
    },
    repo: "GitHub repo",
    repoHint: "owner/name, or the repo's link.",
    save: "Save",
    saving: "Saving…",
    cancel: "Cancel",
  },
  mirror: {
    title: "Offline packages",
    description:
      "The controller keeps the packages your devices use, for each release and architecture they run or are offered, refreshes them while it is online and serves them, so adoption, changes and upgrades work without internet. Devices fall back to their own feeds when the controller can't be reached.",
    loading: "Reading the mirror…",
    refresh: "Refresh now",
    refreshing: "Refreshing the mirror…",
    refreshStarted: "Refresh started",
    refreshFailed: "Couldn't start the refresh",
    enabled: "Serve packages to devices",
    enabledHint:
      "Each install uniwrt runs fetches through the controller. Off: devices use their own feeds, and the copies kept stay on disk.",
    whole: "Keep whole feeds",
    wholeHint: "Every package of every feed, not only what the fleet uses: about 3 GB a release.",
    saved: "Mirror settings saved",
    saveFailed: "Couldn't save the mirror settings",
    off: "Off: devices fetch packages from their own feeds.",
    viewerOn: (whole: boolean) =>
      whole ? "On, keeping whole feeds" : "On, keeping what the fleet uses",
    kept: (bytes: string) => `${bytes} kept`,
    synced: (at: string) => `Refreshed ${at}`,
    neverSynced: "Not refreshed yet",
    noSets: "No release to keep yet: the mirror plans its feeds from the adopted devices.",
    set: {
      offered: "Upgrade on offer",
      running: "In use",
      healthy: "Up to date",
      failing: (n: number) => (n === 1 ? "1 feed failing" : `${n} feeds failing`),
      packages: (kept: number, bytes: string) =>
        `${kept} ${kept === 1 ? "package" : "packages"} · ${bytes}`,
      missing: (names: string) => `Not in any feed: ${names}`,
      failed: "Packages that couldn't be kept",
    },
    columns: {
      feed: "Feed",
      index: "Index",
      packages: "Kept / listed",
      size: "Size",
      state: "State",
    },
    noIndex: "None yet",
    ok: "OK",
    error: "Failing",
    images: {
      title: "Official images kept",
      name: "Image",
      size: "Size",
      state: "State",
      kept: "Kept",
      pending: "Not yet",
    },
    confirm: {
      title: "Keep whole feeds?",
      body: (sets: number) =>
        `The controller downloads every package of every feed: about 3 GB for each of the ${sets} ${sets === 1 ? "release and architecture" : "releases and architectures"} it keeps, so make sure its disk has room. All kept packages, whole feeds included, share one default 3 GiB budget (feeds_budget_bytes or UNIWRT_FEEDS_BUDGET_BYTES): a set over 3 GiB, or several sets, evicts the least recently used packages. Turning it off again deletes what no device uses.`,
      keep: "Keep whole feeds",
      cancel: "Cancel",
    },
  },
  controller: {
    title: "Controller",
    description:
      "uniwrt itself. New releases come from GitHub and are verified against their build's signed attestation before they run; a release that fails its health check is rolled back with the data it had.",
    running: (version: string) => `Running uniwrt ${version}`,
    offer: (version: string) => `uniwrt ${version} is available`,
    published: (when: string) => `Published ${when}`,
    upToDate: "This controller runs the newest release.",
    install: "Install",
    installing: "Starting…",
    progress: {
      downloading: (v: string) => `Downloading and verifying ${v}…`,
      checking: (v: string) => `Checking ${v}…`,
      restarting: (v: string) => `Restarting into ${v}: the page reconnects by itself.`,
    },
    failed: (v: string, reason: string) => `${v} wasn't installed: ${reason}`,
    rolledBack: (v: string, when: string, reason: string) =>
      `${v} failed its health check (${when}) and was rolled back: ${reason}. It won't be offered again.`,
    nowRunning: (v: string) => `uniwrt ${v} is running. Reload the page for its interface.`,
    reload: "Reload",
    lost: (v: string) =>
      `The controller hasn't come back after installing ${v}. Check its container and logs.`,
    auto: "Install new releases automatically",
    autoHint:
      "Nightly at the site's time, when no job runs: the newest release that has been out for at least a day.",
    autoAt: (time: string) => `Automatic install nightly at ${time}`,
    autoOff: "Automatic install off",
    time: "Window opens at",
    saved: "Automatic install saved",
    saveFailed: "Couldn't save the automatic install",
  },
  sources: {
    title: "Image sources",
    description:
      "Upgrades come from OpenWrt's releases or from a GitHub repo with your own builds: each device is offered its newest five releases with a sysupgrade image named for its board, checked against the SHA-256 GitHub records.",
    repo: "GitHub repo",
    repoHint: "owner/name, or its link. Leave empty for OpenWrt's releases.",
    openwrt: "OpenWrt's releases",
    prereleases: "Offer prereleases",
    prereleasesHint: "Releases marked as prereleases on GitHub, for testing builds.",
    token: "Access token",
    tokenHint:
      "Optional: a fine-grained token with read access to the repo's contents. A private repo needs one, and it lifts GitHub's limit of 60 requests an hour.",
    tokenKept: "A token is kept in the vault.",
    noToken: "No token: public repos only.",
    replace: "Replace token",
    remove: "Remove token",
    keep: "Keep token",
    removing: "The token will be removed when you save.",
    save: "Save",
    saving: "Saving…",
    saved: "Saved",
  },
  kind: { update: "Update", branch: "New release" } as Record<string, string>,
  kindHint: {
    update: "A newer release of the same branch: fixes only.",
    branch: "The next branch: new features. Read its release notes first.",
  } as Record<string, string>,
  notes: "Release notes",
  noImage: "No image for this device",
  prepare: "Prepare upgrade",
  card: {
    title: "Firmware",
    running: (version: string) => `Running OpenWrt ${version}`,
    none: "This device runs the latest release.",
  },
  dialog: {
    title: (name: string) => `Upgrade ${name}`,
    description:
      "uniwrt works out what the upgrade holds: your packages carried over (renamed where OpenWrt renamed them) with the mesh essentials, or an image of yours (uploaded, or from GitHub) as it is. Nothing changes on the device until you install it.",
    release: "Release",
    reading: "Reading the device's packages…",
    read: (when: string) => `Packages read at ${when}.`,
    kept: (n: number) => `${n} of your ${n === 1 ? "package" : "packages"} carried over`,
    renamed: "Renamed by OpenWrt",
    added: "Added by uniwrt (mesh essentials)",
    removed: "Replaced by the full wpad",
    dropped: (release: string) => `Not in OpenWrt ${release}: left out of the image`,
    droppedHint:
      "These packages come from another feed or were retired. Install them again after the upgrade if you still need them.",
    size: (image: string, free: string | null) =>
      free === null
        ? `The official image is ${image}; this one is a little larger.`
        : `The official image is ${image}; this one is a little larger. ${free} free in /tmp, where it is staged.`,
    tight: "Little room in /tmp for the image: the upgrade may fail. Free some memory first.",
    local: (name: string) =>
      `This controller runs on ${name}, so it stops for the flash and this page loses its connection for several minutes. When ${name} is back on its new firmware, the controller starts again, puts its own package back if the image lacks it, and finishes the upgrade.`,
    build: "Build the image",
    building: "Asking ASU…",
    ready: "The image is ready to install.",
    again: "Try again",
    close: "Close",
    image: "Image",
    source: "Image source",
    sources: { asu: "Built by ASU", official: "Official image" } as Record<string, string>,
    sourceHint: {
      asu: "Your packages baked into the image: nothing to install afterwards.",
      official:
        "OpenWrt's image as published, when ASU is busy or down. uniwrt installs your packages after the upgrade, so the device needs internet access then.",
    } as Record<string, string>,
    uploaded: (name: string) => `Uploaded · ${name}`,
    uploadedHint: (version: string | null, size: string) =>
      version === null ? `x86 image · ${size}` : `OpenWrt ${version} · ${size}`,
    installed: (n: number) =>
      `${n} of your ${n === 1 ? "package" : "packages"} installed after the upgrade`,
    notInstalled: (release: string) => `Not in OpenWrt ${release}: not installed again`,
    exactSize: (image: string, free: string | null) =>
      free === null
        ? `The image is ${image}.`
        : `The image is ${image}. ${free} free in /tmp, where it is staged.`,
    files: "The official image",
    uploadNote:
      "Flashed as it is: its packages are the ones it was built with, and the device keeps its settings.",
    sha256: "SHA-256",
    githubHint: (repo: string, published: string | null, prerelease: boolean) =>
      [repo, prerelease && "Prerelease", published && `published ${published}`]
        .filter(Boolean)
        .join(" · "),
    githubFiles: (repo: string) => `The release's images on ${repo}`,
    githubNote:
      "Flashed as it is: your build, with the packages you built it with. The device keeps its settings.",
    install: "Install",
    installNow: "Install now",
    installing: "Starting…",
    cancel: "Cancel",
    confirm: (name: string) =>
      `${name} restarts with the new firmware and is offline for a few minutes: its clients reconnect to the other devices, or wait. Its settings are kept, and backed up on the controller first.`,
    confirmPackages:
      "Its packages are installed once it is back, from OpenWrt's feeds: it needs internet access then.",
    confirmSoak:
      "uniwrt checks the image on the device before writing it, then checks the device against how it was before and watches it for 3 minutes.",
    observe:
      "The device is in observe mode, so uniwrt doesn't change it. Turn its management on to install upgrades from here.",
    running: "Upgrading: you can close this window, the upgrade goes on.",
    done: (name: string) => `${name} is upgraded`,
    failed: (name: string) => `${name}'s upgrade failed`,
  },
  rollouts: {
    title: "Rolling upgrades",
    description:
      "Upgrade several devices one at a time: an optional canary first, then the devices farthest from the gateway, the gateway last. A failure stops the rollout on that device.",
    start: "Roll out upgrades",
    oneAtATime: "One rollout at a time: finish or cancel the current one first.",
    empty: "No rollouts yet.",
    history: "History",
    loading: "Reading the rollouts…",
    state: {
      running: "Running",
      paused: "Paused",
      halted: "Halted",
      done: "Done",
      cancelled: "Cancelled",
    } as Record<string, string>,
    nodeState: {
      pending: "Waiting",
      preparing: "Preparing the image",
      upgrading: "Upgrading",
      upgraded: "Upgraded",
      failed: "Failed",
      skipped: "Skipped",
    } as Record<string, string>,
    label: (id: number) => `Rollout #${id}`,
    devices: (n: number) => `${n} ${n === 1 ? "device" : "devices"}`,
    started: (when: string) => `Started ${when}`,
    finished: (when: string) => `ended ${when}`,
    canaryTag: "Canary",
    canarySoak: (duration: string) => `The first device soaks ${duration} before the rest.`,
    windowSpan: (from: string, to: string) => `Devices start only between ${from} and ${to}.`,
    wait: {
      canary: (name: string, until: string) =>
        `Watching ${name} until ${until}: the rest go on if it stays healthy.`,
      window: (opens: string) => `Waiting for the maintenance window: it opens ${opens}.`,
      busy: (why: string) => `Waiting: ${why}. Trying again every 30 seconds.`,
    },
    halted: "The rollout stopped",
    haltedHint: (name: string) =>
      `Resume tries ${name} again, Skip leaves it out and goes on with the rest. The devices already upgraded keep their new firmware.`,
    haltedCanary:
      "Resume goes on with the rest; the canary keeps its new firmware. Check it first.",
    pause: "Pause",
    resume: "Resume",
    skip: (name: string) => `Skip ${name}`,
    cancel: "Cancel rollout",
    keep: "Keep it",
    confirm: {
      resume: (name: string | null) =>
        name === null
          ? "Go on with the next device?"
          : `Try ${name} again? Its upgrade starts over from its checks.`,
      skip: (name: string) =>
        `Leave ${name} out of the rollout? It keeps its firmware; the rollout goes on with the next device.`,
      cancel:
        "Cancel the rollout? The devices not upgraded yet keep their firmware; the upgraded ones keep the new one.",
    },
    cancelBusy: "A device is upgrading: pause, and cancel once it is done.",
    done: (id: number) => `Rollout #${id} is done`,
    stopped: (id: number) => `Rollout #${id} stopped`,
    dialog: {
      title: "Roll out upgrades",
      description:
        "Choose the devices and the image each gets. uniwrt shows each upgrade's plan before anything starts, then upgrades the devices one at a time.",
      devices: "Devices",
      none: "No device has an upgrade on offer.",
      observe: "In observe mode: turn its management on to upgrade it.",
      image: (name: string) => `Image for ${name}`,
      asu: (release: string, kind: string) => `OpenWrt ${release}${kind} · built by ASU`,
      official: (release: string, kind: string) => `OpenWrt ${release}${kind} · official image`,
      kind: (kind: string) => (kind === "branch" ? " (new release)" : ""),
      github: (tag: string, repo: string) => `${tag} · ${repo}`,
      upload: (name: string) => `Uploaded · ${name}`,
      planning: "Reading the device's packages…",
      flashed: "Flashed as it is",
      dropped: (n: number) => `${n} left out`,
      showPlan: "Plan",
      order: "Order",
      orderHint:
        "Expected: the controller orders the devices between the canary and the gateway by their distance from it, farthest first.",
      local: (name: string) =>
        `This controller runs on ${name}: it stops for that flash, and finishes the rollout when ${name} is back.`,
      canary: "Canary",
      canaryHint:
        "Upgrade one device first and watch it: it must stay online, accept a login and run its new release before the rest go on.",
      canaryNode: "Canary device",
      canaryAuto: "The farthest device",
      soak: "Watch it for",
      window: "Maintenance window",
      windowHint:
        "Devices start only inside it, daily in the site's time; outside it the rollout waits for the next opening.",
      from: "From",
      to: "To",
      windowSame: "The window must open and close at different times.",
      hours: (n: number) => (n === 1 ? "1 hour" : `${n} hours`),
      minutes: (n: number) => `${n} minutes`,
      startButton: (n: number) => `Upgrade ${n} ${n === 1 ? "device" : "devices"}`,
      confirm: (n: number) =>
        `Each of the ${n} ${n === 1 ? "device restarts" : "devices restarts in turn"} with its new firmware and is offline for a few minutes; settings are kept and backed up first.`,
      startNow: "Start now",
      starting: "Starting…",
      cancel: "Cancel",
    },
  },
  uploads: {
    title: "Uploaded images",
    description:
      "Sysupgrade images you built yourself. uniwrt reads the boards each one fits from its metadata (an x86 image's target from its file name) and offers it to those devices.",
    upload: "Upload image",
    uploading: "Uploading…",
    empty: "No images uploaded.",
    anyBoard: (target: string) => `Any ${target} device`,
    fits: (n: number) =>
      n === 0 ? "No device fits it" : `Fits ${n} ${n === 1 ? "device" : "devices"}`,
    uploadedAt: (when: string) => `Uploaded ${when}`,
    delete: "Delete",
    confirm: (name: string) => `Delete ${name}?`,
    cancel: "Cancel",
  },
} as const;
