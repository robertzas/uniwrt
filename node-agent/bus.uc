// ubus calls on one shared connection, with errors mapped to the protocol's codes. Subscriptions
// (streams.uc) use the same connection, which the event loop then serves.

import * as ubus from "ubus";
import { BAD_REQUEST, NOT_FOUND, TIMEOUT, DENIED, UNSUPPORTED, FAILED } from "./proto.uc";
import { budget_active, budget_left } from "./util.uc";

// How long a call may take; ubus applies it per connection, so one wedged daemon cannot hold the
// event loop for longer than this (the collect sets get a second connection whose timeout is
// capped to the collect round's remaining whole seconds).
const TIMEOUT_S = 5;

// The texts of ubus_strerror(), which prefix the module's error messages.
const CODES = {
	"Not found": NOT_FOUND,
	"Method not found": NOT_FOUND,
	"Request timed out": TIMEOUT,
	"No response": TIMEOUT,
	"Permission denied": DENIED,
	"Invalid argument": BAD_REQUEST,
	"Invalid command": BAD_REQUEST,
	"Operation not supported": UNSUPPORTED,
};

let conn = null;
// The collect round's own connection, with a timeout no longer than its remaining budget.
let timed = null;

// The shared connection, made on first use: returns { ok: connection } or { code, msg }.
function connection() {
	if (!conn) {
		conn = ubus.connect(null, TIMEOUT_S);
		if (!conn)
			return { code: FAILED, msg: `cannot connect to ubus: ${ubus.error()}` };
	}
	return { ok: conn };
}

// During a collect round, a connection whose per-request timeout is the budget's remaining
// whole seconds (capped at TIMEOUT_S). With less than a second left there is no budget for a
// call, so it fails as a timeout instead of overrunning the round.
function budget_connection() {
	let seconds = int(budget_left() / 1000);
	if (seconds < 1)
		die("the collect budget ran out");
	if (seconds > TIMEOUT_S)
		seconds = TIMEOUT_S;
	if (timed && timed.seconds == seconds)
		return { ok: timed.conn };
	if (timed) {
		// ucode-mod-ubus before 25.12 has no disconnect(); dropping the reference lets its GC
		// close the socket.
		if (type(ubus.disconnect) == "function")
			ubus.disconnect(timed.conn);
		timed = null;
	}
	let c = ubus.connect(null, seconds);
	if (!c)
		return { code: FAILED, msg: `cannot connect to ubus: ${ubus.error()}` };
	timed = { seconds: seconds, conn: c };
	return { ok: c };
}

// Calls `method` on the object `path`: returns { ok: result } or { code, msg }.
function call(path, method, data) {
	let c = budget_active() ? budget_connection() : connection();
	if (c.code)
		return c;
	let channel = c.ok;
	// Reading the last error clears it, so a call that returns nothing is told from a failure.
	channel.error();
	let result = channel.call(path, method, data ?? {});
	if (result != null)
		return { ok: result };
	let err = channel.error();
	if (err == null)
		return { ok: null };
	let prefix = split(err, ":")[0];
	if (prefix == "Connection failed") {
		if (budget_active())
			timed = null;
		else
			conn = null;
	}
	return { code: CODES[prefix] ?? FAILED, msg: err };
}

// Like `call`, but a failure raises, failing the collect set that made the call.
function get(path, method, data) {
	let r = call(path, method, data);
	if (r.code)
		die(`ubus ${path} ${method}: ${r.msg}`);
	return r.ok;
}

export { connection, call, get };
