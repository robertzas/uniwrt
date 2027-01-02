/**
 * The user-facing strings every part of the UI shares, one module per section (CONVENTIONS.md, Web).
 * A section only one feature uses lives in that feature's `strings.ts`, which re-exports these, so
 * each section loads with the chunks that use it. Import the table as a namespace
 * (`import * as strings from "…/lib/strings"`) and read `strings.<section>.<key>`: the bundler
 * resolves each read to its module.
 */

export { account } from "./account";
export { alerts } from "./alerts";
export { appearance } from "./appearance";
export { appName } from "./appName";
export { auth } from "./auth";
export { bands } from "./bands";
export { changes } from "./changes";
export { chart } from "./chart";
export { clients } from "./clients";
export { common } from "./common";
export { dashboard } from "./dashboard";
export { device } from "./device";
export { devices } from "./devices";
export { discovered } from "./discovered";
export { events } from "./events";
export { firmware } from "./firmware";
export { floors } from "./floors";
export { health } from "./health";
export { help } from "./help";
export { internet } from "./internet";
export { job } from "./job";
export { live } from "./live";
export { metrics } from "./metrics";
export { nav } from "./nav";
export { networks } from "./networks";
export { page } from "./page";
export { palette } from "./palette";
export { revision } from "./revision";
export { rf } from "./rf";
export { schedule } from "./schedule";
export { settings } from "./settings";
export { setup } from "./setup";
export { skin } from "./skin";
export { table } from "./table";
export { theme } from "./theme";
export { topology } from "./topology";
export { ztp } from "./ztp";
