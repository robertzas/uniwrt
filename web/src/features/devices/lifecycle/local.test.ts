import { describe, expect, it } from "vitest";
import { runsHere } from "./local";

describe("runsHere", () => {
  it("is the router reached over loopback on a port below 1024", () => {
    expect(runsHere({ host: "127.0.0.1", port: 22 })).toBe(true);
    expect(runsHere({ host: "::1", port: 222 })).toBe(true);
    expect(runsHere({ host: "LocalHost", port: 22 })).toBe(true);
    expect(runsHere({ host: "127.0.0.1", port: 32768 })).toBe(false);
    expect(runsHere({ host: "192.168.1.1", port: 22 })).toBe(false);
    expect(runsHere({ host: "127.example", port: 22 })).toBe(false);
  });
});
