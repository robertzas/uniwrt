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
import { budget_start, budget_stop, budget_left } from "./util.uc";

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

// Collects the named sets: { sets: { name: data }, errors: { name: { code, msg } } }. Sets that
// fail report an error each; the others are still collected. One request (or tick) gets a time
// budget: each set caps its commands to what is left, and a set that cannot finish within it
// reports an error instead of holding the event loop up further or returning partial data
// (D-036).
const BUDGET_MS = 5000;

function run(names) {
	budget_start(BUDGET_MS);
	let result = { sets: {}, errors: {} };
	for (let name in names) {
		let set = SETS[name];
		if (type(set) != "function") {
			result.errors[name] = { code: BAD_REQUEST, msg: `unknown set ${name}` };
			continue;
		}
		if (!budget_left()) {
			result.errors[name] = { code: FAILED, msg: "the collect budget ran out" };
			continue;
		}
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
	}
	budget_stop();
	return result;
}

export { SETS, run };
