import "@testing-library/jest-dom/vitest";

import { toaster } from "@kobalte/core/toast";
import { cleanup, configure } from "@solidjs/testing-library";
import { afterEach } from "vitest";
import { takeDiagnostics } from "./diagnostics";

// Kobalte keeps toasts in a global store and its region shows three at most: one test's
// toasts would hide the next one's.
afterEach(() => {
  cleanup();
  toaster.clear();
  // Solid's dev diagnostics fail the test that caused them (D-158).
  const found = takeDiagnostics();
  if (found.length > 0) throw new Error(`Solid's dev diagnostics (D-158):\n${found.join("\n")}`);
});

// On a busy CI runner a lazy route can take over a second to load: `find*` and `waitFor` wait up
// to 3 s (passing tests don't wait longer), and a test up to 15 s (vite.config.ts).
configure({ asyncUtilTimeout: 3_000 });

// jsdom has no layout, so it lacks ResizeObserver; Kobalte measures with it (indicators, popovers).
globalThis.ResizeObserver ??= class {
  observe() {}
  unobserve() {}
  disconnect() {}
};

// Nor does it scroll; Kobalte scrolls the focused option of lists and menus into view.
Element.prototype.scrollIntoView ??= () => {};

// Nor does it match media queries; the topology follows the theme and reduced motion with them.
window.matchMedia ??= (query: string) =>
  ({
    matches: false,
    media: query,
    onchange: null,
    addEventListener() {},
    removeEventListener() {},
    addListener() {},
    removeListener() {},
    dispatchEvent: () => false,
  }) as MediaQueryList;

// Nor does it paint: a canvas has no context (rather than jsdom's "not implemented" error).
HTMLCanvasElement.prototype.getContext = (() =>
  null) as typeof HTMLCanvasElement.prototype.getContext;
