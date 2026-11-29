import { OBSERVE } from "solid-js";

/**
 * Solid's dev diagnostics that fail a test (D-158): a reactive read that will not update, and an
 * async read outside a Loading boundary. Kobalte's own reads are upstream's to fix, so a finding
 * raised from its code is let through.
 */
const GUARDED: ReadonlySet<string> = new Set([
  "STRICT_READ_UNTRACKED",
  "ASYNC_OUTSIDE_LOADING_BOUNDARY",
]);

const findings: string[] = [];

if (!OBSERVE) throw new Error("the tests run Solid's dev build, which reports diagnostics");
OBSERVE.diagnostics.subscribe((event) => {
  if (!GUARDED.has(event.code)) return;
  // The whole stack: Kobalte's frame can sit deeper than the default 10 on a slow runner.
  const limit = Error.stackTraceLimit;
  Error.stackTraceLimit = 200;
  const stack = (new Error().stack ?? "").split("\n");
  Error.stackTraceLimit = limit;
  if (stack.some((frame) => frame.includes("/node_modules/@kobalte/"))) return;
  const ours = stack.filter((frame) => frame.includes("/src/") && !frame.includes("/src/test/"));
  findings.push(
    [
      event.message,
      event.ownerPath && `in ${event.ownerPath.slice(-4).join(" › ")}`,
      event.loc && `at ${event.loc}`,
      ...ours.slice(0, 4).map((frame) => frame.trim().replace(/https?:\/\/[^/]+/, "")),
    ]
      .filter(Boolean)
      .join("\n    "),
  );
});

/** The findings since the last call, each with where it came from; the list starts empty again. */
export function takeDiagnostics(): string[] {
  return findings.splice(0);
}
