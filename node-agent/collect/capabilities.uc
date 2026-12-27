// The `capabilities` set: features detected on the node, never inferred from its version: the
// package manager, optional software, what hostapd and wpa_supplicant were built with, and
// how the switch is driven.

import * as fs from "fs";
import { status } from "../exec.uc";
import { read, readjson, budget_check, budget_timeout } from "../util.uc";

// Package managers, by the path of their binary.
const PACKAGE_MANAGERS = { apk: "/usr/bin/apk", opkg: "/bin/opkg" };

// Optional software, by package name (`facts::Software`), and the paths that reveal it.
const SOFTWARE = {
	"batman-adv": ["/sys/module/batman_adv", "/lib/modules/*/batman-adv.ko"],
	"batctl": ["/usr/sbin/batctl"],
	"iw": ["/usr/sbin/iw"],
	"rpcd-mod-iwinfo": ["/usr/lib/rpcd/iwinfo.so"],
	"usteer": ["/usr/sbin/usteer"],
	"nlbwmon": ["/usr/sbin/nlbwmon"],
	"lldpd": ["/usr/sbin/lldpd"],
	"iperf3": ["/usr/bin/iperf3"],
	"luci": ["/www/luci-static"],
};

// Build features that OpenWrt's hostapd and wpa_supplicant report through `-v<feature>`: exit
// status 0 means built in.
const HOSTAPD = ["eap", "11r", "acs", "sae", "owe", "wps"];
const SUPPLICANT = ["eap", "sae", "owe", "mesh"];

function features(binary, names) {
	if (!fs.access(binary, "x"))
		return null;
	let found = [];
	for (let name in names) {
		let timeout_ms = budget_timeout(2000);
		if (!timeout_ms)
			die("the collect budget ran out");
		if (status([binary, `-v${name}`], timeout_ms) == 0)
			push(found, name);
		budget_check();
	}
	return found;
}

// 802.11v has no `-v` switch: only a hostapd built with WNM (the full and mesh wpad, not the
// basic one) knows the `wnm_sleep_mode` option, and netifd writes it as asked, so a hostapd
// without it would refuse the whole BSS. The binary names its options (D-085).
function wnm(binary) {
	let timeout_ms = budget_timeout(5000);
	if (!timeout_ms)
		die("the collect budget ran out");
	let ok = status(["grep", "-qF", "wnm_sleep_mode", binary], timeout_ms) == 0;
	budget_check();
	return ok;
}

// DSA user ports have DEVTYPE=dsa in their uevent; the old globbed `dsa` attribute never existed.
function dsa(root) {
	root ??= "/sys/class/net";
	for (let path in fs.glob(`${root}/*/uevent`) ?? [])
		for (let line in split(read(path) ?? "", "\n"))
			if (line == "DEVTYPE=dsa")
				return true;
	return false;
}

function hostapd() {
	let found = features("/usr/sbin/hostapd", HOSTAPD);
	if (found != null && wnm("/usr/sbin/hostapd"))
		push(found, "11v");
	return found;
}

function collect() {
	let package_managers = [];
	// A set started right at the end of the budget does no work rather than overrunning it.
	budget_check();
	for (let name, path in PACKAGE_MANAGERS)
		if (fs.access(path, "x"))
			push(package_managers, name);
	let software = [];
	for (let name, paths in SOFTWARE)
		for (let pattern in paths)
			if (length(fs.glob(pattern) ?? [])) {
				push(software, name);
				break;
			}
	let hostapd_build = hostapd();
	let wpa_supplicant = features("/usr/sbin/wpa_supplicant", SUPPLICANT);
	budget_check();
	return {
		package_managers: package_managers,
		software: software,
		hostapd: hostapd_build,
		wpa_supplicant: wpa_supplicant,
		swconfig: readjson("/etc/board.json")?.switch != null,
		dsa: dsa(),
	};
}

export { collect, dsa };
