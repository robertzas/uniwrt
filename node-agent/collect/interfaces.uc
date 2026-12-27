// The `interfaces` set: netifd's logical interfaces (`network.interface dump`).

import * as bus from "../bus.uc";
import { budget_check } from "../util.uc";

function collect() {
	budget_check();
	let dump = bus.get("network.interface", "dump");
	budget_check();
	return { dump: dump };
}

export { collect };
