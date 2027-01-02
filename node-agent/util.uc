// Small helpers shared by the agent's modules: readers of files, sysfs attributes and
// shell-variable files, `pick`, and clocks.

import * as fs from "fs";

// A file's contents without surrounding whitespace, or null when it cannot be read.
function read(path) {
	let data = fs.readfile(path, 65536);
	return data == null ? null : trim(data);
}

// A JSON file, or null when it is missing or malformed.
function readjson(path) {
	let data = fs.readfile(path, 1048576);
	if (data == null)
		return null;
	try {
		return json(data);
	}
	catch (e) {
		return null;
	}
}

// `KEY='value'` lines, as in /etc/openwrt_release, as an object.
function shvars(path) {
	let vars = {};
	for (let line in split(fs.readfile(path, 65536) ?? "", "\n")) {
		let m = match(line, /^([A-Za-z_][A-Za-z0-9_]*)=(.*)$/);
		if (!m)
			continue;
		let value = trim(m[2]);
		let quote = substr(value, 0, 1);
		if ((quote == "'" || quote == '"') && length(value) >= 2 && substr(value, length(value) - 1) == quote)
			value = substr(value, 1, length(value) - 2);
		vars[m[1]] = value;
	}
	return vars;
}

// A copy of `obj` with only the `names` it has, or null when it is not an object.
function pick(obj, names) {
	if (type(obj) != "object")
		return null;
	let out = {};
	for (let name in names)
		if (obj[name] != null)
			out[name] = obj[name];
	return out;
}

// The wall clock in Unix milliseconds.
function now_ms() {
	let t = clock();
	return t[0] * 1000 + int(t[1] / 1000000);
}

// A monotonic clock in milliseconds, for measuring durations.
function mono_ms() {
	let t = clock(true);
	return t[0] * 1000 + int(t[1] / 1000000);
}

// The time budget of one collect round. It is cooperative: the sets that run commands or wait
// on daemons cap their timeouts to what is left and skip optional work once it is gone (D-036:
// sets run in the event loop, so a budget bounds how long one tick can hold it up). A set that
// runs out of budget must fail rather than return partial data: `collect.uc` also rejects any
// result that finishes after the deadline.
let budget_end = 0;
let budget_on = false;

function budget_start(ms) {
	budget_end = mono_ms() + ms;
	budget_on = true;
}

function budget_stop() {
	budget_end = 0;
	budget_on = false;
}

function budget_active() {
	return budget_on;
}

function budget_left() {
	if (!budget_on)
		return 1 << 30;
	let left = budget_end - mono_ms();
	return left > 0 ? left : 0;
}

// At most `ms` milliseconds, or 0 when the budget is spent.
function budget_timeout(ms) {
	let left = budget_left();
	return left > 0 ? min(ms, left) : 0;
}

// Whole seconds for a shell watchdog, at most `seconds`, or 0 when less than a full second (or
// nothing) is left: rounding a sub-second remainder up would overrun the budget. Whole seconds
// are all BusyBox's sleep takes, and the shell watchdogs count in whole seconds.
function budget_seconds(seconds) {
	let ms = budget_timeout(seconds * 1000);
	return ms >= 1000 ? int(ms / 1000) : 0;
}

function budget_check() {
	if (!budget_left())
		die("the collect budget ran out");
}

export { read, readjson, shvars, pick, now_ms, mono_ms, budget_start, budget_stop, budget_active, budget_left, budget_timeout, budget_seconds, budget_check };
