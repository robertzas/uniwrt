import { describe, expect, it } from "vitest";
import { summary } from "../test/fixtures";
import { gatewaySetupPending } from "./gatewaySetup";

const held = { 1: { node: 1, revision: 4 } } as never;

describe("the gateway's pending setup", () => {
  it("waits while no gateway is adopted, or none of its applies has run", () => {
    const ap = summary(2, "attic", { role: "ap" });
    const gw = summary(1, "gw", { role: "gateway" });
    expect(gatewaySetupPending([ap], { applied: {}, ready: false })).toBe(true);
    expect(gatewaySetupPending([gw, ap], { applied: {}, ready: true })).toBe(true);
    expect(gatewaySetupPending([gw, ap], { applied: held, ready: true })).toBe(false);
  });

  it("doesn't take a gateway for a new one before the config is read", () => {
    const gw = summary(1, "gw", { role: "gateway" });
    expect(gatewaySetupPending([gw], { applied: {}, ready: false })).toBe(false);
  });
});
