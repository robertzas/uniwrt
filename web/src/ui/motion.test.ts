/// <reference types="node" />
import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

const css = readFileSync(`${import.meta.dirname}/../index.css`, "utf8");

describe("reduced motion", () => {
  it("stops infinite animations instead of only shortening them", () => {
    const block = css.slice(css.indexOf("prefers-reduced-motion: reduce"));
    expect(block).toContain("animation-duration: 0.01ms !important");
    expect(block).toContain("animation-iteration-count: 1 !important");
    expect(block).toContain("transition-duration: 0.01ms !important");
  });
});
