import { afterEach, describe, expect, it, vi } from "vitest";

const captured = vi.hoisted(() => ({
  options: undefined as Record<string, unknown> | undefined,
  opened: false,
  disposed: false,
}));

vi.mock("@xterm/xterm", () => ({
  Terminal: class {
    cols = 80;
    rows = 24;
    constructor(options: unknown) {
      captured.options = options as Record<string, unknown>;
    }
    loadAddon() {}
    open(host: HTMLElement) {
      captured.opened = true;
      host.textContent = "terminal";
    }
    write() {}
    onData() {}
    onBinary() {}
    onResize() {}
    focus() {}
    dispose() {
      captured.disposed = true;
    }
  },
}));
vi.mock("@xterm/addon-fit", () => ({
  FitAddon: class {
    proposeDimensions() {
      return undefined;
    }
    fit() {}
  },
}));
vi.mock("@xterm/addon-webgl", () => ({
  WebglAddon: class {
    onContextLoss() {}
    dispose() {}
  },
}));
vi.mock("./styles", () => ({
  mirrorStyles: () => () => undefined,
  withInertStyles: (open: () => unknown) => open(),
}));
vi.mock("@xterm/xterm/css/xterm.css", () => ({}));

import { createXterm } from "./xterm";

afterEach(() => {
  captured.options = undefined;
  captured.opened = false;
  captured.disposed = false;
});

describe("createXterm", () => {
  it("enables xterm's screen reader mode", async () => {
    const host = document.createElement("div");
    document.body.append(host);
    const handle = await createXterm(host);
    expect(captured.options).toMatchObject({ screenReaderMode: true });
    expect(captured.opened).toBe(true);
    expect(handle.fit()).toEqual({ cols: 80, rows: 24 });
    handle.dispose();
    expect(captured.disposed).toBe(true);
    host.remove();
  });
});
