import { memoryHistory } from "@solidjs/router";
import { fireEvent, render, screen, waitFor, within } from "@solidjs/testing-library";
import { QueryClient, QueryClientProvider } from "@tanstack/solid-query";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { Coverage } from "../../api/gen/Coverage";
import type { Floor } from "../../api/gen/Floor";
import { createAppRouter } from "../../app/routes";
import { summary } from "../../test/fixtures";
import { openTestSocket, SignedInProviders, sendFleet } from "../../test/providers";

vi.mock("./upload", async (original) => ({
  ...(await original<typeof import("./upload")>()),
  normalizePlan: vi.fn(async () => new Blob(["plan"], { type: "image/webp" })),
}));
/** Reading plans needs a canvas jsdom lacks: tests say what tracing finds (nothing by default). */
const traced = vi.hoisted(() => ({ walls: undefined as unknown, calls: [] as unknown[][] }));
vi.mock("./walls/trace/read", () => ({
  tracePlan: vi.fn(async (...args: unknown[]) => {
    traced.calls.push(args);
    return traced.walls;
  }),
}));

let calls: { method: string; url: string; body: unknown }[] = [];
let floors: Floor[] = [];
/** One 5 GHz model, not calibrated: a device alone on the floor. */
const coverage: Coverage = {
  bands: [
    {
      band: "5g",
      loss_at_1m_db: 47.3,
      exponent: 3.3,
      exponent_fitted: false,
      floor_loss_db: 16,
      floor_loss_fitted: false,
      samples: 0,
      error_db: null,
      transmitters: [
        { node: 1, tx_power_dbm: 20 },
        { node: 2, tx_power_dbm: 20 },
      ],
      wall_losses: [{ material: "concrete", loss_db: 18 }],
    },
  ],
};

function floor(extra: Partial<Floor> = {}): Floor {
  return {
    id: 1,
    name: "Ground",
    level: 0,
    height_m: 3,
    image: { kind: "webp", width_px: 800, height_px: 600, bytes: 4, version: 1 },
    scale: null,
    nodes: [],
    walls: [],
    updated_at: 0,
    ...extra,
  };
}

/** A fake of the floors API: it keeps `floors` and answers as the controller does. */
beforeEach(() => {
  calls = [];
  floors = [];
  traced.walls = undefined;
  traced.calls = [];
  vi.stubGlobal(
    "fetch",
    vi.fn(async (url: string, init?: RequestInit) => {
      const method = init?.method ?? "GET";
      const body = typeof init?.body === "string" ? JSON.parse(init.body) : init?.body;
      calls.push({ method, url, body });
      const path = url.replace("/api/v1", "");
      const one = path.match(/^\/floors\/(\d+)/);
      const found = one ? floors.find((f) => f.id === Number(one[1])) : undefined;
      if (path === "/floors" && method === "GET") return Response.json(floors);
      if (path === "/floors/coverage") return Response.json(coverage);
      if (path === "/floors" && method === "POST") {
        const created = floor({ ...(body as Partial<Floor>), id: 7, image: null });
        floors.push(created);
        return Response.json(created, { status: 201 });
      }
      if (found && /\/image$/.test(path) && method === "PUT") {
        found.image = { kind: "webp", width_px: 800, height_px: 600, bytes: 4, version: 1 };
        return Response.json(found);
      }
      const place = path.match(/\/nodes\/(\d+)$/);
      if (found && place && method === "PUT") {
        const at = body as { x: number; y: number };
        found.nodes = [
          ...found.nodes.filter((p) => p.node !== Number(place[1])),
          { node: Number(place[1]), at },
        ];
        return Response.json(found);
      }
      if (found && /\/walls$/.test(path) && method === "PUT") {
        found.walls = body as Floor["walls"];
        return Response.json(found);
      }
      if (found && method === "PUT") {
        Object.assign(found, body);
        return Response.json(found);
      }
      return Response.json({ status: "ok", version: "1", commit: "x", built_at: "y" });
    }),
  );
});

async function renderPage(
  role?: "viewer",
  nodes = [summary(1, "Gateway", { role: "gateway" }), summary(2, "Attic AP")],
) {
  const { socket, ws } = openTestSocket();
  const history = memoryHistory("/insights/floor-plans");
  const Router = createAppRouter(history);
  render(() => (
    <QueryClientProvider client={new QueryClient()}>
      <SignedInProviders socket={socket} role={role}>
        <Router />
      </SignedInProviders>
    </QueryClientProvider>
  ));
  sendFleet(ws, nodes);
  return { ws, history };
}

/** A click on the plan at a point of the canvas (jsdom lays nothing out: the plan sits at 0.95×). */
function clickPlan(x: number, y: number) {
  const plan = screen.getByRole("img", { name: /^Plan of/ });
  const at = { clientX: x, clientY: y, button: 0, pointerId: 1 };
  fireEvent.pointerDown(plan, at);
  fireEvent.pointerUp(plan, at);
}

const sent = (method: string, pattern: RegExp) =>
  calls.filter((c) => c.method === method && pattern.test(c.url));
/** The wall lists saved, in order. */
const walled = () => sent("PUT", /\/walls$/).map((c) => c.body as Floor["walls"]);

describe("the floor plans page", () => {
  it("adds the first floor with its plan", async () => {
    await renderPage();
    const user = userEvent.setup();
    await user.click(await screen.findByRole("button", { name: "Add floor" }));
    const dialog = await screen.findByRole("dialog");
    await user.type(within(dialog).getByLabelText("Name"), "Ground");
    const file = new File(["png"], "ground.png", { type: "image/png" });
    await user.upload(within(dialog).getByLabelText("Plan"), file);
    await user.click(within(dialog).getByRole("button", { name: "Add floor" }));

    await waitFor(() => expect(sent("PUT", /\/floors\/7\/image$/)).toHaveLength(1));
    expect(sent("POST", /\/floors$/)[0]?.body).toEqual({
      name: "Ground",
      level: 0,
      height_m: 3,
      scale: null,
    });
    expect(await screen.findByRole("img", { name: "Plan of Ground" })).toBeInTheDocument();
    const devices = screen.getByRole("region", { name: "Devices" });
    expect(within(devices).getByRole("button", { name: "Place Attic AP" })).toBeEnabled();
  });

  it("retries a failed plan upload against the floor it created, not a second floor", async () => {
    let uploads = 0;
    const base = globalThis.fetch;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: string, init?: RequestInit) => {
        if (init?.method === "PUT" && /\/floors\/7\/image$/.test(url)) {
          uploads += 1;
          if (uploads === 1) {
            return Response.json(
              { title: "Error", detail: "upload failed" },
              { status: 500, headers: { "content-type": "application/problem+json" } },
            );
          }
        }
        return base(url, init);
      }),
    );
    await renderPage();
    const user = userEvent.setup();
    await user.click(await screen.findByRole("button", { name: "Add floor" }));
    const dialog = await screen.findByRole("dialog");
    await user.type(within(dialog).getByLabelText("Name"), "Ground");
    const file = new File(["png"], "ground.png", { type: "image/png" });
    await user.upload(within(dialog).getByLabelText("Plan"), file);
    await user.click(within(dialog).getByRole("button", { name: "Add floor" }));

    expect(await within(dialog).findByText("upload failed")).toBeInTheDocument();
    expect(sent("POST", /\/floors$/)).toHaveLength(1);
    expect(screen.getByRole("dialog")).toHaveAccessibleName("Edit floor");

    await user.click(within(dialog).getByRole("button", { name: "Save" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(uploads).toBe(2);
    expect(sent("PUT", /\/floors\/7\/image$/)).toHaveLength(1);
    expect(sent("POST", /\/floors$/)).toHaveLength(1);
    expect(sent("PUT", /\/floors\/7$/)).toHaveLength(1);
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(floors).toHaveLength(1);
    expect(await screen.findByRole("img", { name: "Plan of Ground" })).toBeInTheDocument();
  });

  it("guards Cancel, Escape and a click outside on a dirty floor draft", async () => {
    await renderPage();
    const user = userEvent.setup();
    await user.click(await screen.findByRole("button", { name: "Add floor" }));
    const dialog = await screen.findByRole("dialog");
    await waitFor(() => expect(dialog).toContainElement(document.activeElement as HTMLElement));
    await user.type(within(dialog).getByLabelText("Name"), "Ground");
    const confirm = vi.spyOn(window, "confirm").mockReturnValue(false);
    await user.click(within(dialog).getByRole("button", { name: "Cancel" }));
    expect(confirm).toHaveBeenCalledWith("Discard your unsaved changes?");
    expect(screen.getByRole("dialog")).toBeInTheDocument();
    await user.keyboard("{Escape}");
    expect(confirm).toHaveBeenCalledTimes(2);
    fireEvent.pointerDown(document.body, { button: 0, pointerType: "mouse" });
    expect(confirm).toHaveBeenCalledTimes(3);
    expect(screen.getByRole("dialog")).toBeInTheDocument();
    confirm.mockReturnValue(true);
    await user.click(within(dialog).getByRole("button", { name: "Cancel" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    confirm.mockRestore();
  });

  it("places a device where the plan is clicked, and nudges it with the keys", async () => {
    floors = [floor()];
    await renderPage();
    const user = userEvent.setup();
    await user.click(await screen.findByRole("button", { name: "Place Attic AP" }));
    await waitFor(() =>
      expect(screen.getByRole("status")).toHaveTextContent("Click the plan where Attic AP is"),
    );
    // The plan is fitted at 0.95× and centered in its own size: (20, 15) is its corner.
    clickPlan(20 + 95, 15 + 190);
    await waitFor(() => expect(sent("PUT", /\/floors\/1\/nodes\/2$/)).toHaveLength(1));
    const at = sent("PUT", /\/nodes\/2$/)[0]?.body as { x: number; y: number };
    expect(at.x).toBeCloseTo(100);
    expect(at.y).toBeCloseTo(200);

    const marker = await screen.findByRole("button", { name: /^Attic AP,/ });
    marker.focus();
    await user.keyboard("{Enter}{ArrowRight}");
    await waitFor(() => expect(sent("PUT", /\/nodes\/2$/)).toHaveLength(2), { timeout: 10_000 });
    const nudged = sent("PUT", /\/nodes\/2$/)[1]?.body as { x: number };
    expect(nudged.x).toBeGreaterThan(105);
    // The plan drawing is only the background image; the marker button stays exposed outside it.
    const planImage = screen.getByRole("img", { name: "Plan of Ground" });
    expect(within(planImage).queryByRole("button")).toBeNull();
    const list = screen.getByRole("list", { name: "Devices on this plan" });
    expect(within(list).getByRole("listitem")).toHaveTextContent("Attic AP, Online");
  });

  it("moves a marker only in move mode, announced with state and position", async () => {
    floors = [floor({ nodes: [{ node: 2, at: { x: 100, y: 200 } }] })];
    await renderPage();
    const user = userEvent.setup();
    const marker = await screen.findByRole("button", {
      name: /^Attic AP, Online, at 13% across and 33% down/,
    });
    expect(marker).toHaveAttribute("aria-keyshortcuts", expect.stringContaining("ArrowLeft"));
    expect(marker).toHaveAttribute("aria-pressed", "false");
    marker.focus();
    const before = marker.getAttribute("transform");
    await user.keyboard("{ArrowRight}");
    await new Promise((resolve) => setTimeout(resolve, 50));
    expect(marker.getAttribute("transform")).toBe(before);
    expect(sent("PUT", /\/floors\/1\/nodes\/2$/)).toHaveLength(0);

    await user.keyboard("{Enter}");
    expect(marker).toHaveAttribute("aria-pressed", "true");
    expect(marker).toHaveAccessibleName(/moving; use the arrow keys/);
    await user.keyboard("{ArrowRight}");
    await waitFor(() => expect(sent("PUT", /\/floors\/1\/nodes\/2$/)).toHaveLength(1), {
      timeout: 10_000,
    });
    await user.keyboard("{Escape}");
    expect(marker).toHaveAttribute("aria-pressed", "false");
    expect(marker).toHaveAccessibleName(/press Enter or Space/);
  });

  it("places a device when the click lands on an existing marker", async () => {
    floors = [floor({ nodes: [{ node: 1, at: { x: 100, y: 200 } }] })];
    await renderPage();
    const user = userEvent.setup();
    await user.click(await screen.findByRole("button", { name: "Place Attic AP" }));
    const marker = await screen.findByRole("img", { name: "Gateway" });
    const at = { clientX: 20 + 95, clientY: 15 + 190, button: 0, pointerId: 1 };
    fireEvent.pointerDown(marker, at);
    fireEvent.pointerUp(marker, at);
    await waitFor(() => expect(sent("PUT", /\/floors\/1\/nodes\/2$/)).toHaveLength(1));
  });

  it("pans the plan when a viewer drags starting on a marker", async () => {
    floors = [floor({ nodes: [{ node: 2, at: { x: 100, y: 200 } }] })];
    await renderPage("viewer");
    const marker = await screen.findByRole("img", { name: "Attic AP" });
    const plan = screen.getByRole("img", { name: "Plan of Ground" });
    const canvas = screen.getByRole("group", { name: "Plan of Ground controls" });
    const before = plan.getAttribute("transform");
    // A pointerdown on the SVG captures the drag, so later moves target the canvas.
    fireEvent.pointerDown(marker, { clientX: 100, clientY: 200, button: 0, pointerId: 1 });
    fireEvent.pointerMove(canvas, { clientX: 130, clientY: 215, button: 0, pointerId: 1 });
    fireEvent.pointerUp(canvas, { clientX: 130, clientY: 215, button: 0, pointerId: 1 });
    await waitFor(() => expect(plan.getAttribute("transform")).not.toBe(before));
  });

  it("returns a marker to the server's floor when placement fails", async () => {
    floors = [floor({ nodes: [{ node: 2, at: { x: 100, y: 200 } }] })];
    let fail = true;
    const base = globalThis.fetch;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: string, init?: RequestInit) => {
        if (fail && init?.method === "PUT" && /\/floors\/1\/nodes\/2$/.test(url)) {
          return Response.json(
            { title: "Error", detail: "placement refused" },
            { status: 500, headers: { "content-type": "application/problem+json" } },
          );
        }
        return base(url, init);
      }),
    );
    await renderPage();
    const user = userEvent.setup();
    const marker = await screen.findByRole("button", { name: /^Attic AP,/ });
    const before = marker.getAttribute("transform");
    marker.focus();
    await user.keyboard("{Enter}{ArrowRight}");
    await waitFor(() => expect(marker.getAttribute("transform")).not.toBe(before));
    await waitFor(() => expect(screen.getByText("placement refused")).toBeVisible(), {
      timeout: 10_000,
    });
    await waitFor(() => expect(marker.getAttribute("transform")).toBe(before));
    // The next nudge starts from the server's position, not the refused one.
    fail = false;
    marker.focus();
    await user.keyboard("{ArrowRight}");
    await waitFor(() => expect(sent("PUT", /\/nodes\/2$/)).toHaveLength(1), { timeout: 10_000 });
    const nudged = sent("PUT", /\/floors\/1\/nodes\/2$/)[0]?.body as { x: number };
    expect(nudged.x).toBeLessThan(115);
  });

  it("keeps an earlier queued placement when the latest one fails", async () => {
    let puts = 0;
    let releaseFirst: (() => void) | undefined;
    const base = globalThis.fetch;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: string, init?: RequestInit) => {
        if (init?.method === "PUT" && /\/floors\/1\/nodes\/2$/.test(url)) {
          puts += 1;
          if (puts === 1) {
            await new Promise<void>((resolve) => {
              releaseFirst = resolve;
            });
            const at = JSON.parse(String(init?.body)) as { x: number; y: number };
            floors = floors.map((f) => ({ ...f, nodes: [{ node: 2, at }] }));
            return Response.json(floors[0]);
          }
          return Response.json(
            { title: "Error", detail: "placement refused" },
            { status: 500, headers: { "content-type": "application/problem+json" } },
          );
        }
        return base(url, init);
      }),
    );
    floors = [floor({ nodes: [{ node: 2, at: { x: 100, y: 200 } }] })];
    await renderPage();
    const user = userEvent.setup();
    const marker = await screen.findByRole("button", { name: /^Attic AP,/ });
    marker.focus();
    await user.keyboard("{Enter}{ArrowRight}");
    const first = marker.getAttribute("transform");
    await waitFor(() => expect(releaseFirst).toBeDefined(), { timeout: 10_000 });
    await user.keyboard("{ArrowRight}");
    expect(marker.getAttribute("transform")).not.toBe(first);
    // Let the second nudge's debounce queue its save behind the first.
    await new Promise((resolve) => setTimeout(resolve, 450));
    releaseFirst?.();
    await waitFor(() => expect(screen.getByText("placement refused")).toBeVisible(), {
      timeout: 10_000,
    });
    await waitFor(() => expect(marker.getAttribute("transform")).toBe(first));
  });

  it("saves a pending debounced nudge when the editor goes away", async () => {
    floors = [floor({ nodes: [{ node: 2, at: { x: 100, y: 200 } }] })];
    const { history } = await renderPage();
    const user = userEvent.setup();
    const marker = await screen.findByRole("button", { name: /^Attic AP,/ });
    marker.focus();
    await user.keyboard("{Enter}{ArrowRight}");
    history.set({ value: "/devices" });
    await waitFor(() => expect(sent("PUT", /\/floors\/1\/nodes\/2$/)).toHaveLength(1));
  });

  it("keeps a pending nudge on the floor it started on when another floor is selected", async () => {
    floors = [
      floor({ nodes: [{ node: 2, at: { x: 100, y: 200 } }] }),
      floor({ id: 2, name: "Attic", level: 1 }),
    ];
    await renderPage(undefined, [summary(1, "Gateway", { role: "gateway" })]);
    const user = userEvent.setup();
    const marker = await screen.findByRole("button", { name: /^Node 2/ });
    marker.focus();
    await user.keyboard("{Enter}{ArrowRight}");
    await user.click(screen.getByRole("button", { name: "Attic" }));
    await waitFor(() => expect(sent("PUT", /\/floors\/1\/nodes\/2$/)).toHaveLength(1));
    await new Promise((resolve) => setTimeout(resolve, 500));
    expect(sent("PUT", /\/floors\/1\/nodes\/2$/)).toHaveLength(1);
    expect(sent("PUT", /\/floors\/2\/nodes\/2$/)).toHaveLength(0);
    expect(screen.getByRole("img", { name: "Plan of Attic" })).toBeInTheDocument();
  });

  it("places a device and sets the scale with the keyboard", async () => {
    floors = [floor()];
    await renderPage();
    const user = userEvent.setup();
    await user.click(await screen.findByRole("button", { name: "Place Attic AP" }));
    const controls = screen.getByRole("group", { name: "Plan of Ground controls" });
    expect(controls).toHaveAttribute("tabindex", "0");
    expect(controls).toHaveAttribute("aria-describedby");
    await waitFor(() => expect(controls).toHaveFocus());
    expect(screen.getByRole("status")).toHaveTextContent(/arrow keys and Enter/);
    await user.keyboard("{ArrowRight}{ArrowDown}{Enter}");
    await waitFor(() => expect(sent("PUT", /\/floors\/1\/nodes\/2$/)).toHaveLength(1));
    const placed = sent("PUT", /\/floors\/1\/nodes\/2$/)[0]?.body as { x: number; y: number };
    expect(placed.x).toBeGreaterThan(400);
    expect(placed.y).toBeGreaterThan(300);

    await user.click(await screen.findByRole("button", { name: "Set scale" }));
    await waitFor(() => expect(screen.getByRole("status")).toHaveTextContent("Click one end"));
    await user.keyboard("{Enter}");
    await waitFor(() =>
      expect(screen.getByRole("status")).toHaveTextContent("Now click its other end"),
    );
    await user.keyboard("{Shift>}{ArrowRight}{/Shift}{Enter}");
    const form = await screen.findByRole("form", { name: "Set scale" });
    await user.type(within(form).getByLabelText("Its real length"), "10");
    await user.click(within(form).getByRole("button", { name: "Save scale" }));
    await waitFor(() => expect(sent("PUT", /\/floors\/1$/)).toHaveLength(1));
    const saved = sent("PUT", /\/floors\/1$/)[0]?.body as Floor | undefined;
    expect(saved?.scale?.length_m).toBeCloseTo(10);
  });

  it("sets the scale from two clicks and a length in feet", async () => {
    floors = [floor()];
    await renderPage();
    const user = userEvent.setup();
    await user.click(await screen.findByRole("button", { name: "Set scale" }));
    clickPlan(20, 15);
    await waitFor(() =>
      expect(screen.getByRole("status")).toHaveTextContent("Now click its other end"),
    );
    clickPlan(20 + 380, 15);
    const form = await screen.findByRole("form", { name: "Set scale" });
    await user.click(within(form).getByRole("button", { name: "Save scale" }));
    expect(await within(form).findByRole("alert")).toBeInTheDocument();
    expect(within(form).getByLabelText("Its real length")).toHaveAttribute("aria-invalid", "true");
    await waitFor(() => expect(within(form).getByLabelText("Its real length")).toHaveFocus());
    await user.type(within(form).getByLabelText("Its real length"), "10");
    await user.selectOptions(within(form).getByLabelText("Unit"), "ft");
    await user.click(within(form).getByRole("button", { name: "Save scale" }));

    await waitFor(() => expect(sent("PUT", /\/floors\/1$/)).toHaveLength(1));
    const body = sent("PUT", /\/floors\/1$/)[0]?.body as Floor;
    expect(body.scale?.unit).toBe("ft");
    expect(body.scale?.length_m).toBeCloseTo(3.048);
    expect(body.scale?.to.x).toBeCloseTo(400);
    expect(await screen.findByRole("img", { name: /^Scale: / })).toBeInTheDocument();
  });

  it("shows viewers the plans without anything to edit", async () => {
    floors = [floor({ nodes: [{ node: 2, at: { x: 10, y: 10 } }] })];
    await renderPage("viewer");
    expect(await screen.findByRole("img", { name: "Plan of Ground" })).toBeInTheDocument();
    expect(screen.getByRole("img", { name: "Attic AP" })).toBeInTheDocument();
    for (const name of ["Add floor", "Edit floor", "Set scale", "Place Gateway", "Take off"]) {
      expect(screen.queryByRole("button", { name })).toBeNull();
    }
  });

  it("labels each device's status for screen readers", async () => {
    floors = [
      floor({
        nodes: [
          { node: 2, at: { x: 10, y: 10 } },
          { node: 3, at: { x: 20, y: 20 } },
        ],
      }),
    ];
    await renderPage(undefined, [
      summary(1, "Gateway", { role: "gateway" }),
      summary(2, "Attic AP", { status: { state: "degraded", since: 0, reasons: [] } }),
      summary(3, "Offline AP", { status: { state: "offline", since: 0, reasons: [] } }),
    ]);
    const devices = await screen.findByRole("region", { name: "Devices" });
    expect(within(devices).getByText("Degraded")).toHaveClass("sr-only");
    expect(within(devices).getByText("Offline")).toHaveClass("sr-only");
  });

  it("shows the coverage on a band: dead zones and where another node would help", async () => {
    // 80 × 60 m with one device near a corner: most of the floor is out of its reach.
    floors = [
      floor({
        scale: { from: { x: 0, y: 0 }, to: { x: 100, y: 0 }, length_m: 10, unit: "m" },
        nodes: [{ node: 2, at: { x: 100, y: 100 } }],
      }),
    ];
    await renderPage();
    const user = userEvent.setup();
    const card = await screen.findByRole("region", { name: "Coverage" });
    expect(sent("GET", /\/floors\/coverage$/)).toHaveLength(0);
    await user.click(within(card).getByRole("button", { name: "5 GHz" }));

    await waitFor(() => expect(card).toHaveTextContent(/Dead zones: \d+ m², \d+ % of the floor/));
    expect(card).toHaveTextContent("Another node at the marked spot would cover about");
    expect(card).toHaveTextContent("Not calibrated yet");
    expect(card).toHaveTextContent("1 device on this band isn't placed");
    expect(card).toHaveTextContent("the whole plan counts");
    expect(card).toHaveTextContent("No walls drawn");
    expect(document.querySelector("[data-suggested]")).not.toBeNull();
    expect(within(card).getByRole("button", { name: "5 GHz" })).toHaveAttribute(
      "aria-pressed",
      "true",
    );
  });

  it("draws walls with snapping, changes their material, deletes and undoes", async () => {
    floors = [
      floor({ scale: { from: { x: 0, y: 0 }, to: { x: 100, y: 0 }, length_m: 10, unit: "m" } }),
    ];
    await renderPage();
    const user = userEvent.setup();
    await user.click(await screen.findByRole("button", { name: "Walls" }));
    const toolbar = await screen.findByRole("toolbar", { name: "Walls" });
    await user.click(within(toolbar).getByRole("button", { name: "Brick" }));
    expect(within(toolbar).getByRole("status")).toHaveTextContent("Click to start a wall");

    // The plan's corner is at (20, 15) at 0.95×: plan (100, 100), then (400, 104) ruled level,
    // then a second click on the same corner ends the wall.
    clickPlan(20 + 95, 15 + 95);
    await waitFor(() =>
      expect(within(toolbar).getByRole("status")).toHaveTextContent("Click the next corner"),
    );
    clickPlan(20 + 380, 15 + 98.8);
    await waitFor(() => expect(sent("PUT", /\/floors\/1\/walls$/)).toHaveLength(1));
    clickPlan(20 + 380, 15 + 98.8);
    await waitFor(() =>
      expect(within(toolbar).getByRole("status")).toHaveTextContent("Click to start a wall"),
    );
    // A double-click's second half doesn't start another wall at the corner.
    clickPlan(20 + 380, 15 + 98.8);
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(within(toolbar).getByRole("status")).toHaveTextContent("Click to start a wall");
    const wall = walled()[0]?.[0];
    expect(wall?.material).toBe("brick");
    expect(wall?.from.x).toBeCloseTo(100);
    expect(wall?.to.x).toBeCloseTo(400);
    expect(wall?.to.y).toBeCloseTo(100);
    expect(document.querySelector('[data-material="brick"]')).not.toBeNull();

    // Select it, make it concrete, delete it, undo the delete.
    clickPlan(20 + 237.5, 15 + 95);
    await waitFor(() =>
      expect(within(toolbar).getByRole("status")).toHaveTextContent("Brick wall, 30 m"),
    );
    await user.click(within(toolbar).getByRole("button", { name: "Concrete" }));
    await waitFor(() => expect(sent("PUT", /\/walls$/)).toHaveLength(2));
    expect(walled()[1]?.[0]?.material).toBe("concrete");
    await user.click(within(toolbar).getByRole("button", { name: "Delete wall" }));
    await waitFor(() => expect(sent("PUT", /\/walls$/)).toHaveLength(3));
    expect(sent("PUT", /\/walls$/)[2]?.body).toEqual([]);
    await user.click(within(toolbar).getByRole("button", { name: "Undo" }));
    await waitFor(() => expect(sent("PUT", /\/walls$/)).toHaveLength(4));
    expect(walled()[3]?.[0]?.material).toBe("concrete");

    await user.click(within(toolbar).getByRole("button", { name: "Done" }));
    expect(screen.queryByRole("toolbar", { name: "Walls" })).toBeNull();
    expect(document.querySelector('[data-material="concrete"]')).not.toBeNull();
  });

  it("suggests walls traced from the plan to accept, retype or delete, with undo", async () => {
    floors = [
      floor({ scale: { from: { x: 0, y: 0 }, to: { x: 100, y: 0 }, length_m: 10, unit: "m" } }),
    ];
    traced.walls = [
      { from: { x: 100, y: 100 }, to: { x: 400, y: 100 }, material: "brick", thickness: 4 },
      { from: { x: 100, y: 300 }, to: { x: 400, y: 300 }, material: "drywall", thickness: 2 },
    ];
    await renderPage();
    const user = userEvent.setup();
    // Opening Walls on a floor without walls traces its plan.
    await user.click(await screen.findByRole("button", { name: "Walls" }));
    const toolbar = await screen.findByRole("toolbar", { name: "Walls" });
    await waitFor(() => expect(toolbar).toHaveTextContent("2 walls suggested from the plan"));
    expect(traced.calls).toHaveLength(1);
    expect(traced.calls[0]?.[0]).toMatch(/\/floors\/1\/image\?v=1$/);
    expect(traced.calls[0]?.[1]).toMatchObject({ width: 800, height: 600, metersPerPx: 0.1 });
    expect(within(toolbar).getByRole("status")).toHaveTextContent("Dashed walls are suggested");
    expect(document.querySelector('[data-traced="brick"]')).not.toBeNull();

    // Select the brick one, make it concrete, accept it: only then is it saved.
    clickPlan(20 + 237.5, 15 + 95);
    await waitFor(() =>
      expect(within(toolbar).getByRole("status")).toHaveTextContent("Suggested brick wall, 30 m"),
    );
    await user.click(within(toolbar).getByRole("button", { name: "Concrete" }));
    expect(document.querySelector('[data-traced="concrete"]')).not.toBeNull();
    expect(sent("PUT", /\/walls$/)).toHaveLength(0);
    await user.click(within(toolbar).getByRole("button", { name: "Accept" }));
    await waitFor(() => expect(sent("PUT", /\/walls$/)).toHaveLength(1));
    expect(walled()[0]).toEqual([
      { from: { x: 100, y: 100 }, to: { x: 400, y: 100 }, material: "concrete" },
    ]);
    expect(toolbar).toHaveTextContent("1 wall suggested from the plan");

    // Delete the other; undo brings it back without a save, then undoes the accept.
    clickPlan(20 + 237.5, 15 + 285);
    await user.click(await within(toolbar).findByRole("button", { name: "Delete suggestion" }));
    await waitFor(() => expect(within(toolbar).queryByText(/suggested from the plan/)).toBeNull());
    await user.click(within(toolbar).getByRole("button", { name: "Undo" }));
    await waitFor(() => expect(toolbar).toHaveTextContent("1 wall suggested from the plan"));
    expect(sent("PUT", /\/walls$/)).toHaveLength(1);
    await user.click(within(toolbar).getByRole("button", { name: "Undo" }));
    await waitFor(() => expect(sent("PUT", /\/walls$/)).toHaveLength(2));
    expect(walled()[1]).toEqual([]);
    expect(toolbar).toHaveTextContent("2 walls suggested from the plan");

    await user.click(within(toolbar).getByRole("button", { name: "Accept all" }));
    await waitFor(() => expect(sent("PUT", /\/walls$/)).toHaveLength(3));
    expect(walled()[2]?.map((w) => w.material)).toEqual(["concrete", "drywall"]);
    expect(within(toolbar).queryByText(/suggested from the plan/)).toBeNull();

    // With walls drawn, opening Walls again doesn't trace; asking does, past the drawn walls.
    await user.click(within(toolbar).getByRole("button", { name: "Done" }));
    await user.click(screen.getByRole("button", { name: "Walls" }));
    const again = await screen.findByRole("toolbar", { name: "Walls" });
    expect(traced.calls).toHaveLength(1);
    traced.walls = [];
    await user.click(within(again).getByRole("button", { name: "Suggest walls" }));
    await waitFor(() => expect(traced.calls).toHaveLength(2));
    expect(traced.calls[1]?.[1]).toMatchObject({ existing: [{}, {}] });
    await waitFor(() =>
      expect(within(again).getByRole("status")).toHaveTextContent(
        "No walls found in the plan's drawing",
      ),
    );
  });
});
