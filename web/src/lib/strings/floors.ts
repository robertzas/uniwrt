export const floors = {
  title: "Floor plans",
  loading: "Loading floor plans",
  failed: "The floor plans couldn't be loaded.",
  floor: "Floor",
  empty: {
    title: "No floor plans yet",
    admin: "Add a floor, upload its plan, set its scale and place your devices where they hang.",
    viewer: "An admin adds floors, uploads their plans and places the devices on them.",
  },
  add: "Add floor",
  edit: "Edit floor",
  level: (level: number) =>
    level === 0 ? "Ground floor" : level > 0 ? `Level ${level}` : `Basement ${-level}`,
  noPlan: {
    title: "No plan for this floor yet",
    admin: "Upload the floor's plan (a drawing, a scan or a photo) to place devices on it.",
    viewer: "An admin uploads this floor's plan.",
    upload: "Upload plan",
  },
  canvas: {
    zoomIn: "Zoom in",
    zoomOut: "Zoom out",
    fit: "Fit the plan",
    plan: (name: string) => `Plan of ${name}`,
    group: (plan: string) => `${plan} controls`,
    keyboard: {
      pick: "Use the arrow keys to move the point and Enter to pick it. Hold Shift to move faster.",
      at: (x: number, y: number) => `Point at ${x}% across and ${y}% down.`,
    },
  },
  scale: {
    set: "Set scale",
    change: "Change scale",
    none: "No scale yet: set one so the plan knows its distances.",
    pickFrom:
      "Click one end of something whose length you know (a wall, a door), or use the arrow keys and Enter.",
    pickTo: "Now click its other end, or use the arrow keys and Enter.",
    length: "Its real length",
    unit: "Unit",
    save: "Save scale",
    cancel: "Cancel",
    saved: "Scale saved",
    invalid: "Enter a length from 0.1 to 1000 m (about 3280 ft).",
    tooShort: "Those points are too close: pick two at least 10 px apart.",
    bar: "Scale",
  },
  devices: {
    title: "Devices",
    description:
      "Place each device where it hangs. Drag one to move it, or focus it and use the arrow keys.",
    here: "On this floor",
    elsewhere: "On other floors",
    unplaced: "Not placed",
    none: "No devices adopted yet.",
    place: "Place",
    takeOff: "Take off",
    placeHint: (name: string) =>
      `Click the plan where ${name} is, or use the arrow keys and Enter. Esc cancels.`,
    cancel: "Cancel",
    onFloor: (floor: string) => `On ${floor}`,
    position: (x: number, y: number) => `at ${x}% across and ${y}% down`,
    marker: (name: string, detail?: string) =>
      detail
        ? `${name}, ${detail}: press Enter or Space to move it with the arrow keys, or drag it`
        : `${name}: press Enter or Space to move it with the arrow keys, or drag it`,
    markerMoving: (name: string, detail?: string) =>
      detail
        ? `${name}, ${detail}: moving; use the arrow keys, then Enter or Escape to finish`
        : `${name}: moving; use the arrow keys, then Enter or Escape to finish`,
    list: "Devices on this plan",
    state: {
      online: "Online",
      degraded: "Degraded",
      offline: "Offline",
    },
    needsPlan: "Upload a plan to place devices on this floor.",
  },
  walls: {
    button: "Walls",
    toolbar: "Walls",
    material: "Material",
    materials: {
      glass: "Glass",
      drywall: "Drywall",
      wood: "Wood",
      brick: "Brick",
      concrete: "Concrete",
      metal: "Metal",
    },
    undo: "Undo",
    delete: "Delete wall",
    done: "Done",
    start:
      "Click to start a wall, then click each corner. Double-click or Enter ends it; Alt draws without snapping.",
    drawing: "Click the next corner. Double-click, Enter or Esc ends the wall.",
    selected: (material: string, length: string | undefined) =>
      `${material} wall${length ? `, ${length}` : ""}. Drag its ends, pick another material, or press Delete. Click it again to start a wall from it.`,
    failed: "The walls couldn't be saved",
    count: (count: number) => `${count} ${count === 1 ? "wall" : "walls"}`,
    suggest: "Suggest walls",
    tracing: "Tracing the plan's walls…",
    unreadable: "The plan couldn't be read",
    noneFound: "No walls found in the plan's drawing. Click to start a wall.",
    suggested: (count: number) =>
      `${count} ${count === 1 ? "wall" : "walls"} suggested from the plan`,
    review:
      "Dashed walls are suggested from the plan: click one to accept or delete it, or accept them all. Nothing is saved until accepted.",
    suggestion: (material: string, length: string | undefined) =>
      `Suggested ${material.toLowerCase()} wall${length ? `, ${length}` : ""}. Accept it (Enter), pick another material, or delete it (Delete).`,
    accept: "Accept",
    acceptAll: "Accept all",
    dismiss: "Delete suggestion",
    dismissAll: "Delete all",
  },
  coverage: {
    title: "Coverage",
    description:
      "The signal the devices reach across the plan, from a path-loss model fitted to how they hear each other.",
    show: "Coverage",
    off: "Off",
    band: { "2g": "2.4 GHz", "5g": "5 GHz", "6g": "6 GHz", "60g": "60 GHz" },
    loading: "Loading the coverage model",
    failed: "The coverage model couldn't be loaded.",
    noBands: "No radio has reported yet.",
    needsScale: "Set this floor's scale to see its coverage.",
    noDevices: "Place devices that use this band to see their coverage.",
    legend: "Signal",
    strong: "Strong",
    good: "Good, −67 dBm",
    dead: "Dead, below −75 dBm",
    fitted: (samples: number, error: number) =>
      `Fitted to ${samples} ${samples === 1 ? "measurement" : "measurements"} between placed devices, within ±${error} dB on average.`,
    defaults: "Not calibrated yet: typical indoor values until two placed devices hear each other.",
    parameters: (exponent: number, floorLoss: number, fitted: boolean) =>
      `Path-loss exponent ${exponent}; ${floorLoss} dB per floor${fitted ? "" : " (typical)"}.`,
    walls: (count: number) =>
      `${count} ${count === 1 ? "wall" : "walls"} drawn on the plans ${count === 1 ? "counts" : "count"} by material, in the fit and in the heatmap.`,
    noWalls: "No walls drawn: draw them with Walls for a sharper heatmap.",
    deadZones: (area: string, share: number) => `Dead zones: ${area}, ${share} % of the floor.`,
    noDead: "No dead zones on this floor.",
    outline: "The floor's outline comes from the plan's drawing.",
    wholePlan: "No outline found in the plan's drawing: the whole plan counts.",
    suggestion: (area: string) =>
      `Another node at the marked spot would cover about ${area} of the dead zones.`,
    noSuggestion:
      "No spot that hears the mesh at −70 dBm on 5 GHz covers the dead zones: a cabled node would.",
    suggested: "Suggested spot for another node",
    unplaced: (count: number) =>
      `${count} ${count === 1 ? "device" : "devices"} on this band ${count === 1 ? "isn't" : "aren't"} placed, so ${count === 1 ? "it doesn't" : "they don't"} count.`,
  },
  dialog: {
    addTitle: "Add floor",
    addDescription:
      "A floor of the site, with its plan. You can set the scale and place devices once it's added.",
    editTitle: "Edit floor",
    editDescription:
      "Uploading another plan keeps the scale and devices where they are on it, stretched to its size: set the scale again if it's a different drawing.",
    name: "Name",
    namePlaceholder: "Ground floor",
    level: "Level",
    levelHint: "0 is the ground floor; basements are negative. Each floor has its own level.",
    height: "Floor-to-floor height",
    heightHint: "From this floor to the next one up: used to weigh signals between floors.",
    plan: "Plan",
    planHint:
      "PNG, JPEG, WebP, GIF or SVG. It's redrawn at up to 4096 px and stored as WebP, without its metadata.",
    replacePlan: "Replace plan",
    add: "Add floor",
    save: "Save",
    cancel: "Cancel",
    delete: "Delete floor",
    confirmDelete: "Delete this floor, its plan and its devices' places? This can't be undone.",
    confirm: "Delete",
    added: "Floor added",
    saved: "Floor saved",
    deleted: "Floor deleted",
    uploaded: "Plan uploaded",
    invalidName: "Enter a name of up to 64 characters.",
    invalidLevel: "Enter a whole number from -9 to 99.",
    invalidHeight: "Enter a height from 2 to 10 m (about 6.6 to 32.8 ft).",
    planErrors: {
      unreadable: "That file isn't an image this browser can open.",
      too_large: "That file is over 64 MB.",
      no_size: "That SVG has no size: export it with a width and height, or as a PNG.",
      too_small: "That image is too small to be a plan (under 16 px).",
    },
    failed: "That didn't work.",
  },
} as const;
