// The collect sets: each gathers the raw sources of one part of the node's facts, which
// crates/node/src/facts parses. A new set is a file in collect/, a line here and a variant of
// `proto::ops::Set`. `collect` answers and ticks carry what `run` returns.

import * as batman from "./collect/batman.uc";
import * as board from "./collect/board.uc";
import * as capabilities from "./collect/capabilities.uc";
import * as config from "./collect/config.uc";
import * as devices from "./collect/devices.uc";
import * as interfaces from "./collect/interfaces.uc";
import * as leases from "./collect/leases.uc";
import * as neighbors from "./collect/neighbors.uc";
import * as phys from "./collect/phys.uc";
import * as radios from "./collect/radios.uc";
import * as services from "./collect/services.uc";
import * as stations from "./collect/stations.uc";
import * as system from "./collect/system.uc";
import { BAD_REQUEST, FAILED } from "./proto.uc";
import { budget_start, budget_stop, budget_left, mono_ms } from "./util.uc";

const SETS = {
	batman: batman.collect,
	board: board.collect,
	capabilities: capabilities.collect,
	config: config.collect,
	devices: devices.collect,
	interfaces: interfaces.collect,
	leases: leases.collect,
	neighbors: neighbors.collect,
	phys: phys.collect,
	radios: radios.collect,
	services: services.collect,
	stations: stations.collect,
	system: system.collect,
};

// Cheap and static sets come first, and expensive ones (batman's batctl queries, radios'
// nl80211 dumps, services' daemon pipes) last: a slow set must not starve the facts the
// controller needs to know what the node is or why something else failed.
const ORDER = [
	"board", "capabilities", "phys", "config", "system", "interfaces", "devices",
	"leases", "neighbors", "radios", "stations", "services", "batman",
];

// Each set has a budget of its own (D-036): a batman query that runs out fails batman alone,
// rather than leaving every later set with an empty or partial result. A whole request or
// tick is capped separately, below the controller's 30 s request timeout, so many slow sets
// cannot hold the event loop up indefinitely. Sets that run out of budget report an error and
// are collected again on their next tick; cheap sets run first with their full budget.
const BUDGETS = {
	batman: 5000,
	board: 5000,
	capabilities: 5000,
	config: 5000,
	devices: 5000,
	interfaces: 5000,
	leases: 5000,
	neighbors: 5000,
	phys: 5000,
	radios: 5000,
	services: 5000,
	stations: 5000,
	system: 5000,
};
const REQUEST_BUDGET_MS = 15000;

// The requested sets, known ones in priority order and unknown ones after (so they still get
// their bad_request error), each once.
function ordered(names) {
	let seen = {}, out = [];
	for (let name in ORDER)
		if (index(names, name) >= 0) {
			push(out, name);
			seen[name] = true;
		}
	for (let name in names)
		if (!seen[name]) {
			push(out, name);
			seen[name] = true;
		}
	return out;
}

// Collects the named sets: { sets: { name: data }, errors: { name: { code, msg } } }. Sets that
// fail report an error each; the others are still collected. A set that cannot finish within
// its budget (or the request's overall cap) reports an error instead of returning partial or
// empty data (D-036).
function run(names) {
	let result = { sets: {}, errors: {} };
	let deadline = mono_ms() + REQUEST_BUDGET_MS;
	for (let name in ordered(names)) {
		let set = SETS[name];
		if (type(set) != "function") {
			result.errors[name] = { code: BAD_REQUEST, msg: `unknown set ${name}` };
			continue;
		}
		let left = deadline - mono_ms();
		if (left <= 0) {
			result.errors[name] = { code: FAILED, msg: "the collect budget ran out" };
			continue;
		}
		let budget = BUDGETS[name] ?? 5000;
		budget_start(min(budget, left));
		try {
			let value = set();
			// A set that crossed the deadline may have skipped work: report it rather than
			// replacing facts with a partial or empty result.
			if (!budget_left())
				die("the collect budget ran out");
			result.sets[name] = value;
		}
		catch (e) {
			result.errors[name] = { code: FAILED, msg: e.message };
		}
		budget_stop();
	}
	return result;
}

export { SETS, BUDGETS, REQUEST_BUDGET_MS, run };
