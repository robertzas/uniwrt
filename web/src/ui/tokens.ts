/**
 * Token class pairs shared by controls and badges. tokens.test.ts checks the actual pairs the
 * components use: control boundaries at 3:1, and filled status badges' text at 4.5:1.
 */

/** The boundary of an interactive control: buttons, inputs, selects and grouped toggles. */
export const CONTROL_BORDER = "border-edge-strong";

/** Status count badges: a status fill with the matching on-fill text tokens. */
export const STATUS_BADGE = {
  crit: "bg-crit text-on-crit",
  warn: "bg-warn text-on-warn",
  info: "bg-info text-on-info",
  neutral: "bg-fg-subtle text-canvas",
} as const;

export type StatusBadgeTone = keyof typeof STATUS_BADGE;
