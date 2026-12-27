// The `board` set: what the node is (`system board`, the release file and board.json).

import * as bus from "../bus.uc";
import { readjson, shvars, budget_check } from "../util.uc";

function collect() {
	budget_check();
	let board = bus.get("system", "board");
	budget_check();
	return {
		board: board,
		release: shvars("/etc/openwrt_release"),
		board_json: readjson("/etc/board.json"),
	};
}

export { collect };
