// The `interfaces` set: netifd's logical interfaces (`network.interface dump`).

import * as bus from "../bus.uc";
import { budget_left } from "../util.uc";

function collect() {
	if (!budget_left())
		die("the collect budget ran out");
	return { dump: bus.get("network.interface", "dump") };
}

export { collect };
