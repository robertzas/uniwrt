import { expect, test } from "@playwright/test";
import { expectSaved, region, saveDialog, signIn, watchErrors } from "./support";

/*
 * The Wi-Fi page on the demo (features/wifi.md): a WLAN made from the guest template, the demo's
 * WLAN edited (fast roaming off), its join code, the site's steering profile and the mesh card.
 * Saves become revisions; the demo's nodes are observed, so nothing is applied.
 */
test("adds a guest WLAN, edits roaming, shows the join code and saves steering", async ({
  page,
}, info) => {
  const errors = watchErrors(page);
  await signIn(page);
  await page.goto("/wifi");
  const wlans = region(page, "Wi-Fi");
  await expect(wlans.getByRole("listitem", { name: "uniwrt-demo" })).toBeVisible();

  // A guest WLAN: the template picks open, encrypted where possible, with isolated clients.
  const guestSsid = `e2e-guests-${info.retry}`;
  await wlans.getByRole("button", { name: "New WLAN" }).click();
  const dialog = page.getByRole("dialog", { name: "New WLAN" });
  await dialog.getByRole("button", { name: "Guest" }).click();
  await expect(dialog.getByLabel("Security mode")).toHaveValue(/.+/);
  // Taller than the window, the editor scrolls under the wheel: the dialog's scroll lock lets
  // only its own content scroll (D-157).
  const box = await dialog.boundingBox();
  if (!box) throw new Error("the editor has no box");
  await page.mouse.move(box.x + box.width / 2, box.y + Math.min(box.height, 300) / 2);
  await page.mouse.wheel(0, 600);
  await expect.poll(() => dialog.evaluate((element) => element.scrollTop)).toBeGreaterThan(0);
  await dialog.getByLabel("Name (SSID)").fill(guestSsid);
  await saveDialog(page);
  const guests = wlans.getByRole("listitem", { name: guestSsid });
  await expect(guests).toContainText("Open, encrypted where possible");
  await expect(guests).toContainText("Clients isolated");

  // Fast roaming off on the WPA2/WPA3 WLAN takes its warning away; a retry finds it already off.
  const demo = wlans.getByRole("listitem", { name: "uniwrt-demo" });
  if (info.retry === 0) await expect(demo).toContainText("fast roaming (802.11r)");
  if (info.retry === 0 || (await demo.getByText("fast roaming (802.11r)").isVisible())) {
    await demo.getByRole("button", { name: "Edit uniwrt-demo" }).click();
    const roaming = page.getByRole("dialog").getByRole("region", { name: "Roaming" });
    await roaming.getByRole("button", { name: "Off", exact: true }).click();
    await saveDialog(page);
  }
  await expect(demo).not.toContainText("fast roaming (802.11r)");

  // The join code, with the passphrase beside it.
  await demo.getByRole("button", { name: "QR code uniwrt-demo" }).click();
  const join = page.getByRole("dialog", { name: "Join uniwrt-demo" });
  await expect(join.getByRole("img", { name: "Join uniwrt-demo" })).toBeVisible();
  await expect(join).toContainText("uniwrt-demo-wifi");
  await join.getByRole("button", { name: "Close" }).last().click();
  await expect(join).toBeHidden();

  // The site's steering profile: a retry picks the other profile so it has a change to save.
  const steering = region(page, "Steering");
  if (info.retry === 0) {
    await expect(steering.getByRole("radio", { name: "Off" })).toBeChecked();
  }
  const balanced = await steering.getByRole("radio", { name: "Balanced" }).isChecked();
  const profile = balanced ? "Conservative" : "Balanced";
  await steering.getByRole("radio", { name: profile }).check();
  await steering.getByRole("button", { name: "Save" }).click();
  await expectSaved(steering);
  await page.reload();
  await expect(region(page, "Steering").getByRole("radio", { name: profile })).toBeChecked();
  expect(errors).toEqual([]);
});

test("moves the mesh to another band", async ({ page }, info) => {
  const errors = watchErrors(page);
  await signIn(page);
  await page.goto("/wifi");
  const mesh = region(page, "Mesh backhaul");
  await expect(mesh.getByLabel("Mesh ID")).toHaveValue("uniwrt-demo-mesh");
  // A retry meets its first attempt's save: pick the band that isn't selected now.
  const auto = mesh.getByRole("button", { name: "Auto", exact: true });
  if (info.retry === 0) {
    await expect(mesh.getByRole("button", { name: "5 GHz", exact: true })).toHaveAttribute(
      "aria-pressed",
      "true",
    );
  }
  const band = (await auto.getAttribute("aria-pressed")) === "true" ? "5 GHz" : "Auto";
  await mesh.getByRole("button", { name: band, exact: true }).click();
  await mesh.getByRole("button", { name: "Save" }).click();
  await expectSaved(mesh);
  await page.reload();
  await expect(
    region(page, "Mesh backhaul").getByRole("button", { name: band, exact: true }),
  ).toHaveAttribute("aria-pressed", "true");
  expect(errors).toEqual([]);
});

test("fixes a band's transmit power, which shows after a reload", async ({ page }, info) => {
  const errors = watchErrors(page);
  await signIn(page);
  await page.goto("/wifi");
  const radios = region(page, "Radios");
  // A retry meets its first attempt's save: each attempt sets another power.
  const dbm = `${15 + info.retry} dBm`;
  await radios.getByRole("button", { name: "Edit" }).click();
  await radios.getByLabel("Transmit power, 5 GHz").selectOption({ label: dbm });
  await radios.getByRole("button", { name: "Save" }).click();
  await expectSaved(radios);
  await page.reload();
  await expect(region(page, "Radios").getByRole("row", { name: "5 GHz" })).toContainText(dbm);
  expect(errors).toEqual([]);
});
