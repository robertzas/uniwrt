import { render, screen, waitFor, within } from "@solidjs/testing-library";
import userEvent from "@testing-library/user-event";
import { createStore } from "solid-js";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { Discovered } from "../../api/gen/Discovered";
import type { Job } from "../../api/gen/Job";
import type { NodeSummary } from "../../api/gen/NodeSummary";
import type { PendingDevice } from "../../api/gen/PendingDevice";
import { addJobs, applyJobs, type JobsState } from "../../lib/jobs";
import { adoptJob, summary } from "../../test/fixtures";
import { DevicesStep } from "./DevicesStep";

let calls: { method: string; url: string; body: unknown }[] = [];
let discovered: Discovered[] = [];
let pending: PendingDevice[] = [];
let refused: { host: string; port: number; reason: string }[] = [];

const FOUND: Discovered = {
  mac: "02:00:00:00:00:05",
  ip: "10.0.0.5",
  hostname: "hall",
  sources: ["lease"],
  seen_by: 1,
  probe: "done",
  ssh: "SSH-2.0-dropbear_2024.86",
  host_key: {
    host_key: "ssh-ed25519 AAAAhall",
    fingerprint: "SHA256:hallhallhallhallhall",
    algorithm: "ssh-ed25519",
  },
  probed_at: 1,
};
const MESH_ONLY: Discovered = {
  ...FOUND,
  mac: "02:00:00:00:00:07",
  ip: null,
  hostname: null,
  host_key: null,
  probe: "skipped",
};
const WAITING: PendingDevice = {
  mac: "02:00:00:00:00:06",
  board_name: "glinet,gl-mt3000",
  model: "GL.iNet GL-MT3000",
  hostname: "attic",
  release: "OpenWrt 25.12.6",
  role: "bridge",
  address: "10.0.0.6",
  source: { kind: "hello" },
  locked: false,
  host_key: "ssh-ed25519 AAAAattic",
  fingerprint: "SHA256:atticatticatticattic",
  first_seen: 1,
  last_seen: 2,
  job: null,
};

beforeEach(() => {
  calls = [];
  discovered = [FOUND, MESH_ONLY];
  pending = [WAITING];
  refused = [];
  vi.stubGlobal(
    "fetch",
    vi.fn(async (url: string, init?: RequestInit) => {
      const method = init?.method ?? "GET";
      const body = init?.body ? JSON.parse(String(init.body)) : undefined;
      calls.push({ method, url, body });
      if (url === "/api/v1/discovered")
        return Response.json({ nodes: discovered, scanning: false });
      if (url === "/api/v1/ztp/pending") return Response.json({ pending, approvals: [] });
      if (url === "/api/v1/adopt/batch") {
        const jobs = refused.length > 0 ? [] : [adoptJob(21, "10.0.0.5", 0)];
        return Response.json({ jobs, refused }, { status: 202 });
      }
      if (url === "/api/v1/ztp/pending/02%3A00%3A00%3A00%3A00%3A06/adopt") {
        return Response.json(adoptJob(22, "10.0.0.6", 0), { status: 202 });
      }
      const manage = url.match(/^\/api\/v1\/nodes\/(\d+)\/management$/);
      if (manage) {
        const node = Number(manage[1]);
        return Response.json({ ...adoptJob(30 + node, "x", 0), kind: "manage", node });
      }
      return new Response("not found", { status: 404 });
    }),
  );
});

const sent = (method: string, url: string) =>
  calls.filter((call) => call.method === method && call.url === url).map((call) => call.body);

function renderStep(nodes: NodeSummary[] = []) {
  const [jobs, setJobs] = createStore<JobsState>({ byId: {}, ready: true });
  const onNext = vi.fn();
  render(() => (
    <DevicesStep
      nodes={nodes}
      jobs={jobs}
      addJobs={(list) => setJobs((draft) => addJobs(draft, list))}
      onBack={() => {}}
      onNext={onNext}
    />
  ));
  const report = (job: Job) =>
    setJobs((draft) =>
      applyJobs(draft, { type: "jobs_delta", topic: "jobs", jobs: [job] } as never),
    );
  return { report, onNext };
}

describe("the wizard's Devices step", () => {
  it("adopts the devices chosen with their roles, then manages them", async () => {
    const user = userEvent.setup();
    const observed = summary(4, "Garage", { role: "ap", mode: "observe" });
    const { report, onNext } = renderStep([
      summary(1, "OpenWrt", { role: "gateway", mode: "managed" }),
      observed,
    ]);
    const found = within(await screen.findByRole("region", { name: "Found" }));
    expect(await found.findByRole("listitem", { name: "hall" })).toBeInTheDocument();
    // Waiting devices come with the role their image was built for; a mesh node without an
    // address can't be chosen.
    expect(found.getByLabelText("attic's role")).toHaveValue("bridge");
    expect(found.getByRole("checkbox", { name: "Choose 02:00:00:00:00:07" })).toBeDisabled();
    expect(found.getByText("No address known")).toBeInTheDocument();
    expect(found.getByRole("listitem", { name: "Garage" })).toBeInTheDocument();
    const adopt = found.getByRole("button", { name: /^Adopt and manage/ });
    expect(adopt).toBeDisabled();

    await user.click(found.getByRole("checkbox", { name: "Choose hall" }));
    await user.selectOptions(found.getByLabelText("hall's role"), "bridge");
    await user.click(found.getByRole("checkbox", { name: "Choose attic" }));
    await user.click(found.getByRole("checkbox", { name: "Choose Garage" }));
    await user.type(found.getByLabelText("Root password"), "hunter2!");
    await user.click(found.getByRole("button", { name: "Adopt and manage 3 devices" }));

    await waitFor(() =>
      expect(sent("POST", "/api/v1/adopt/batch")).toEqual([
        {
          nodes: [{ host: "10.0.0.5", host_key: "ssh-ed25519 AAAAhall", role: "bridge" }],
          password: "hunter2!",
        },
      ]),
    );
    // A waiting device trusts the controller already: no password unless it is locked.
    await waitFor(() =>
      expect(sent("POST", "/api/v1/ztp/pending/02%3A00%3A00%3A00%3A00%3A06/adopt")).toEqual([
        { role: "bridge" },
      ]),
    );
    // An adopted one only needs management.
    await waitFor(() =>
      expect(sent("PUT", "/api/v1/nodes/4/management")).toEqual([{ enabled: true }]),
    );
    expect(screen.getByRole("button", { name: "Continue" })).toBeDisabled();
    expect(screen.getByText(/Continue once the devices chosen/)).toBeInTheDocument();

    // Each adoption that succeeds is managed next, once.
    report(adoptJob(21, "10.0.0.5", 9, "done", { state: "succeeded", node: 5 }));
    report(adoptJob(22, "10.0.0.6", 9, "done", { state: "succeeded", node: 6 }));
    await waitFor(() =>
      expect(sent("PUT", "/api/v1/nodes/5/management")).toEqual([{ enabled: true }]),
    );
    await waitFor(() =>
      expect(sent("PUT", "/api/v1/nodes/6/management")).toEqual([{ enabled: true }]),
    );
    const progress = within(screen.getByRole("list", { name: "Adopting" }));
    expect(
      within(progress.getByRole("listitem", { name: "hall" })).getByText("Turning on management"),
    ).toBeInTheDocument();

    for (const node of [4, 5, 6]) {
      report({
        ...adoptJob(30 + node, "x", 9, "done", { state: "succeeded", node }),
        kind: "manage",
      });
    }
    await waitFor(() => expect(progress.getAllByText("Managed")).toHaveLength(3));
    expect(sent("PUT", "/api/v1/nodes/5/management")).toHaveLength(1);
    const next = screen.getByRole("button", { name: "Continue" });
    expect(next).toBeEnabled();
    await user.click(next);
    expect(onNext).toHaveBeenCalled();
  });

  it("shows why a device was refused, and offers it again", async () => {
    pending = [];
    refused = [{ host: "10.0.0.5", port: 22, reason: "already adopted as hall" }];
    const user = userEvent.setup();
    renderStep();
    const found = within(await screen.findByRole("region", { name: "Found" }));
    await user.click(await found.findByRole("checkbox", { name: "Choose hall" }));
    await user.click(found.getByRole("button", { name: "Adopt and manage 1 device" }));
    expect(await screen.findByText("already adopted as hall")).toBeInTheDocument();
    expect(screen.getByText("Failed")).toBeInTheDocument();
    expect(found.getByRole("checkbox", { name: "Choose hall" })).not.toBeChecked();
    expect(screen.getByRole("button", { name: "Continue" })).toBeEnabled();
  });

  it("says when there is nothing to adopt, and lets the wizard go on", async () => {
    discovered = [];
    // One on the adoption port waits for the first apply: its adoption needs the gateway's revision.
    pending = [{ ...WAITING, source: { kind: "port", gateway: 1, port: "lan4" } }];
    renderStep([summary(1, "OpenWrt", { role: "gateway", mode: "managed" })]);
    expect(await screen.findByText("No access points found yet")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Continue" })).toBeEnabled();
  });
});
