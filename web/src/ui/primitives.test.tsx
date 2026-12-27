import { render, screen, waitFor } from "@solidjs/testing-library";
import userEvent from "@testing-library/user-event";
import { Plus } from "lucide";
import { createSignal } from "solid-js";
import { describe, expect, it, vi } from "vitest";
import { Badge } from "./Badge";
import { Button } from "./Button";
import { Dialog, DialogFooter } from "./Dialog";
import { Segmented } from "./Segmented";
import { Sparkline } from "./Sparkline";
import { Stat } from "./Stat";
import { Tab, TabList, TabPanel, Tabs } from "./Tabs";
import { showToast, Toaster } from "./Toast";

describe("Button", () => {
  it("never submits by accident, and is square without a label", () => {
    render(() => (
      <>
        <Button icon={Plus}>Adopt</Button>
        <Button icon={Plus} aria-label="Add" variant="ghost" size="sm" />
      </>
    ));
    const adopt = screen.getByRole("button", { name: "Adopt" });
    expect(adopt).toHaveAttribute("type", "button");
    expect(adopt).toHaveClass("px-3");
    expect(screen.getByRole("button", { name: "Add" })).toHaveClass("size-7");
  });

  it("shows an icon-only button's label as its tooltip, unless it has a title", () => {
    render(() => (
      <>
        <Button icon={Plus}>Adopt</Button>
        <Button icon={Plus} aria-label="Add" />
        <Button icon={Plus} aria-label="Remove" title="Remove the notifier" />
      </>
    ));
    expect(screen.getByRole("button", { name: "Adopt" })).not.toHaveAttribute("title");
    expect(screen.getByRole("button", { name: "Add" })).toHaveAttribute("title", "Add");
    expect(screen.getByRole("button", { name: "Remove" })).toHaveAttribute(
      "title",
      "Remove the notifier",
    );
  });
});

describe("Badge", () => {
  it("colors the dot and keeps the label readable", () => {
    const { container } = render(() => <Badge tone="ok">Online</Badge>);
    expect(screen.getByText("Online")).toHaveClass("text-fg");
    expect(container.querySelector(".bg-ok")).toHaveAttribute("aria-hidden", "true");
  });
});

describe("Stat and Sparkline", () => {
  it("shows the value with its unit and a labelled trend", () => {
    render(() => (
      <Stat label="Throughput" value={78} unit="Mb/s">
        <Sparkline values={[10, 30, 20]} label="Throughput, last 30 minutes" />
      </Stat>
    ));
    expect(screen.getByText("Throughput")).toBeInTheDocument();
    expect(screen.getByText("Mb/s")).toBeInTheDocument();
    const spark = screen.getByRole("img", { name: "Throughput, last 30 minutes" });
    const [area, line] = spark.querySelectorAll("path");
    expect(line?.getAttribute("d")).toMatch(/^M0\.00 [\d.]+L50\.00 [\d.]+L100\.00 [\d.]+$/);
    expect(area?.getAttribute("d")).toMatch(/Z$/);
  });

  it("draws nothing for fewer than two values", () => {
    render(() => <Sparkline values={[5]} label="Load" />);
    expect(screen.getByRole("img", { name: "Load" }).querySelector("path")).toBeNull();
  });
});

describe("Dialog", () => {
  // Relies on the Kobalte patch (D-045).
  it("closes with Escape and returns focus to the trigger", async () => {
    const user = userEvent.setup();
    const [open, setOpen] = createSignal(false);
    render(() => (
      <>
        <Button onClick={() => setOpen(true)}>Open</Button>
        <Dialog open={open()} onOpenChange={setOpen} title="Reboot ap-upstairs?">
          <p>Clients roam to other access points.</p>
        </Dialog>
      </>
    ));
    const trigger = screen.getByRole("button", { name: "Open" });
    await user.click(trigger);
    const dialog = await screen.findByRole("dialog", { name: "Reboot ap-upstairs?" });
    // Under load, Kobalte moves focus into the dialog a tick after it appears; Escape before that
    // would leave no focus to restore.
    await waitFor(() => expect(dialog).toContainElement(document.activeElement as HTMLElement));
    await user.keyboard("{Escape}");
    await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
    // Kobalte restores focus after the dialog unmounts, a tick later under load.
    await waitFor(() => expect(trigger).toHaveFocus());
  });

  it("keeps focus where it moved when returnFocus is false", async () => {
    const user = userEvent.setup();
    const [open, setOpen] = createSignal(false);
    let target: HTMLButtonElement | undefined;
    render(() => (
      <>
        <Button onClick={() => setOpen(true)}>Open</Button>
        <button
          type="button"
          ref={(el) => {
            target = el;
          }}
        >
          Target
        </button>
        <Dialog
          open={open()}
          onOpenChange={(next) => {
            setOpen(next);
            if (!next) target?.focus();
          }}
          title="Rename"
          returnFocus={false}
        >
          <p>Draft</p>
        </Dialog>
      </>
    ));
    await user.click(screen.getByRole("button", { name: "Open" }));
    const dialog = await screen.findByRole("dialog", { name: "Rename" });
    await waitFor(() => expect(dialog).toContainElement(document.activeElement as HTMLElement));
    // Hold the focus trap's after-paint restoration so it can be flushed deterministically.
    const frames: FrameRequestCallback[] = [];
    vi.stubGlobal("requestAnimationFrame", (callback: FrameRequestCallback) => {
      frames.push(callback);
      return frames.length;
    });
    await user.keyboard("{Escape}");
    await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
    while (frames.length > 0) frames.shift()?.(performance.now());
    expect(target).toHaveFocus();
  });

  it("is a sheet below md, with its description and a footer that stays in reach", async () => {
    render(() => (
      <Dialog open onOpenChange={() => {}} title="Rename" description="Shown on every page.">
        <form class="px-5 pb-5">
          <DialogFooter class="mt-2 gap-3">
            <Button>Save</Button>
          </DialogFooter>
        </form>
      </Dialog>
    ));
    const dialog = await screen.findByRole("dialog", { name: "Rename" });
    expect(dialog).toHaveAccessibleDescription("Shown on every page.");
    // The dialog itself scrolls: the scroll lock lets the wheel scroll only inside it (D-157).
    expect(dialog.className.split(" ")).toContain("overflow-y-auto");
    const footer = screen.getByRole("button", { name: "Save" }).parentElement as HTMLElement;
    expect(footer.className.split(" ")).toContain("sticky");
    expect(footer.className).toContain("gap-3");
    expect(footer.className.split(" ")).not.toContain("gap-2");
  });

  it("keeps a dirty form open when its confirmClose guard refuses", async () => {
    const user = userEvent.setup();
    const dirty = true;
    const onOpenChange = vi.fn();
    render(() => (
      <Dialog
        open
        onOpenChange={onOpenChange}
        title="Edit WLAN"
        confirmClose={() => !dirty || window.confirm("Discard?")}
      >
        <p>Draft</p>
      </Dialog>
    ));
    const spy = vi.spyOn(window, "confirm").mockReturnValue(false);
    const dialog = await screen.findByRole("dialog", { name: "Edit WLAN" });
    await waitFor(() => expect(dialog).toContainElement(document.activeElement as HTMLElement));
    await user.keyboard("{Escape}");
    expect(spy).toHaveBeenCalledWith("Discard?");
    expect(onOpenChange).not.toHaveBeenCalled();
    expect(screen.getByRole("dialog")).toBeInTheDocument();

    spy.mockReturnValue(true);
    await user.keyboard("{Escape}");
    await waitFor(() => expect(onOpenChange).toHaveBeenCalledWith(false));
    spy.mockRestore();
  });
});

describe("Segmented", () => {
  it("names each option by its visible label and describes it separately", async () => {
    const user = userEvent.setup();
    const [value, setValue] = createSignal<"24h" | "7d">("24h");
    const onChange = vi.fn((next: "24h" | "7d") => setValue(next));
    render(() => (
      <Segmented
        label="Range"
        value={value()}
        onChange={onChange}
        options={[
          { value: "24h", label: "24h", description: "Last 24 hours" },
          { value: "7d", label: "7d", description: "Last 7 days" },
        ]}
      />
    ));
    const day = screen.getByRole("button", { name: "24h" });
    expect(day).toHaveAccessibleDescription("Last 24 hours");
    expect(day).toHaveAttribute("aria-pressed", "true");
    await user.click(screen.getByRole("button", { name: "7d" }));
    expect(onChange).toHaveBeenCalledWith("7d");
    expect(screen.getByRole("button", { name: "7d" })).toHaveAttribute("aria-pressed", "true");
    expect(screen.getByRole("group", { name: "Range" })).toBeInTheDocument();
  });
});

describe("Tabs", () => {
  it("switches panels with the arrow keys", async () => {
    const user = userEvent.setup();
    render(() => (
      <Tabs defaultValue="overview" aria-label="Device">
        <TabList>
          <Tab value="overview">Overview</Tab>
          <Tab value="radios">Radios</Tab>
        </TabList>
        <TabPanel value="overview">Overview panel</TabPanel>
        <TabPanel value="radios">Radios panel</TabPanel>
      </Tabs>
    ));
    await user.click(screen.getByRole("tab", { name: "Overview" }));
    await user.keyboard("{ArrowRight}");
    expect(screen.getByRole("tab", { name: "Radios" })).toHaveAttribute("aria-selected", "true");
    expect(screen.getByRole("tabpanel")).toHaveTextContent("Radios panel");
  });
});

describe("Toast", () => {
  it("announces a toast in the notifications region", async () => {
    render(() => <Toaster />);
    showToast({ title: "Adopted ap-upstairs", description: "Watching it live.", tone: "ok" });
    expect(await screen.findByText("Adopted ap-upstairs")).toBeInTheDocument();
    expect(screen.getByText("Watching it live.")).toBeInTheDocument();
    expect(screen.getByRole("region", { name: /Notifications/ })).toBeInTheDocument();
  });
});
