// The `services` set: the gateway's network services as they run (D-132): each DDNS name's
// registered address and last update from ddns-scripts' run directory (`<section>.ip`, and
// `.update` in seconds of uptime), whether its updater runs (`.pid`), and how many
// https-dns-proxy and stubby instances procd runs (D-146), with the clock and uptime that
// convert `.update`; and
// the DNS blocklist the controller pushed (D-133): the header line of its servers-file (only the
// first bytes are read: the list may hold a million lines) and whether its conf file is there;
// and the WireGuard tunnel `vpn` (D-140) as `wg show vpn dump` reports it, without its keys;
// and Tailscale (D-140) as `tailscale status --json` reports it, without its login URL; and
// dropbear's instances (D-150), each whether it runs and its command line, whose flags say how
// its `dropbear` section hardened it (no passwords, the device it is bound to).

import * as fs from "fs";
import * as uci from "uci";
import * as bus from "../bus.uc";
import * as exec from "../exec.uc";
import { read, budget_check, budget_left, budget_seconds } from "../util.uc";

const RUNDIR = "/var/run/ddns";
// The controller's blocklist directory beside the private /var/run/uniwrt, root-owned and
// traversable by dnsmasq (uniwrt_model::site::blocking::CONF_DIR, mode 0755, files 0644).
const BLOCKLIST = "/var/run/uniwrt-dnsmasq.d/blocklist.servers";
const BLOCKLIST_CONF = "/var/run/uniwrt-dnsmasq.d/blocklist.conf";
// The main dnsmasq must be configured with this confdir for the files in BLOCKLIST to be what
// dnsmasq actually reads. Older controllers rendered `/tmp/dnsmasq.uniwrt.d,*.conf` (and one
// intermediate revision `/var/run/uniwrt/dnsmasq.d,*.conf`); an upgraded gateway can still
// have one of those until the controller migrates its UCI or the next apply renders the new
// option. Never report the new path as loaded while dnsmasq points elsewhere.
const CONF_DIR_OPTION = "/var/run/uniwrt-dnsmasq.d,*.conf";
const LEGACY_DIRS = ["/tmp/dnsmasq.uniwrt.d", "/var/run/uniwrt/dnsmasq.d"];
// The migration commit leaves this marker inside the root-owned blocklist directory (engine
// blocklist push) until dnsmasq has been restarted with the new confdir. While it exists the
// files at BLOCKLIST are not loaded yet: report no active list so the controller retries the
// restart instead of calling it synced.
const RESTART_MARKER = "/var/run/uniwrt-dnsmasq.d/.restarting";
const WG = "/usr/bin/wg";
// netifd names the tunnel's device after its interface (render's `interface vpn`). The command is
// a constant and is read through a pipe rather than `exec`, whose output files would hold the
// private and preshared keys the dump starts each line with; `wg` reads the kernel over netlink,
// so it doesn't wait on the network. `exec.read_pipe` adds a hard timeout (it kills the command).
const TAILSCALE = "/usr/sbin/tailscale";
// tailscaled's default socket: the package's init script names none.
const TS_SOCKET = "/var/run/tailscale/tailscaled.sock";
// The most peers sent (model's TAILSCALE_MAX_PEERS), online ones first.
const TS_PEERS = 200;
// The most each piped command's output may hold.
const WG_MAX = 1048576;
const TS_MAX = 4194304;

// The running instances of an init script's service, or null where procd has none.
function instances(name) {
	budget_check();
	let r = bus.call("service", "list", { name: name });
	if (r.code) {
		if (!budget_left())
			die("the collect budget ran out");
		return null;
	}
	let service = r.ok?.[name];
	if (service == null)
		return null;
	let n = 0;
	for (let id, instance in service.instances ?? {})
		if (instance.running)
			n++;
	return n;
}

// The tunnel: the interface's line (private key, public key, port, fwmark) gives its public key
// and port; each peer's line (public key, preshared key, endpoint, allowed IPs, latest handshake
// in seconds since 1970 or 0, rx and tx bytes, keepalive) its public key, endpoint, handshake and
// traffic. The keys are dropped as the lines are read. Null without the device or `wg`.
function wireguard() {
	if (!fs.access("/sys/class/net/vpn") || !fs.access(WG, "x"))
		return null;
	let seconds = budget_seconds(2);
	if (!seconds)
		die("the collect budget ran out");
	let text = exec.read_pipe([WG, "show", "vpn", "dump"], seconds, WG_MAX, true);
	if (!budget_left())
		die("the collect budget ran out");
	if (text == null)
		return null;
	let tunnel = null;
	for (let line in split(text, "\n")) {
		if (!length(line))
			continue;
		let f = split(line, "\t");
		if (tunnel == null) {
			if (length(f) < 4)
				break;
			tunnel = { public_key: f[1], port: f[2], peers: [] };
		}
		else if (length(f) >= 8)
			push(tunnel.peers, { public_key: f[0], endpoint: f[2], handshake: f[4], rx: f[5], tx: f[6] });
	}
	return tunnel;
}

// The prefs the controller sets, and whether the daemon should run and is logged out; null where
// it doesn't answer. Only these fields leave the agent.
function tailscale_prefs() {
	let seconds = budget_seconds(1);
	if (!seconds)
		die("the collect budget ran out");
	let text = exec.read_pipe([TAILSCALE, "debug", "prefs"], seconds, TS_MAX, true);
	if (!budget_left())
		die("the collect budget ran out");
	if (text == null)
		return null;
	let s = null;
	try {
		s = json(text);
	}
	catch (e) {
		return null;
	}
	if (type(s) != "object")
		return null;
	return {
		want_running: s.WantRunning, logged_out: s.LoggedOut, routes: s.AdvertiseRoutes,
		hostname: s.Hostname, accept_dns: s.CorpDNS, accept_routes: s.RouteAll,
		netfilter: s.NetfilterMode,
	};
}

// Tailscale: the daemon's state, the gateway's names, addresses and routes, its warnings, its
// peers and its prefs, with only the fields the controller reads; never the login URL (`AuthURL`), which the
// facts would show to every user. Null without the package; `state` null where the daemon
// doesn't answer.
function tailscale() {
	if (!fs.access(TAILSCALE, "x"))
		return null;
	if (!fs.access(TS_SOCKET))
		return { state: null };
	let seconds = budget_seconds(2);
	if (!seconds)
		die("the collect budget ran out");
	let text = exec.read_pipe([TAILSCALE, "status", "--json"], seconds, TS_MAX, true);
	if (!budget_left())
		die("the collect budget ran out");
	if (text == null)
		return { state: null };
	let s = null;
	try {
		s = json(text);
	}
	catch (e) {
		return { state: null };
	}
	if (type(s) != "object")
		return { state: null };
	let me = s.Self ?? {};
	let peers = [];
	let count = 0;
	for (let online in [true, false])
		for (let key, peer in s.Peer ?? {}) {
			if ((peer.Online == true) != online)
				continue;
			count++;
			if (length(peers) < TS_PEERS)
				push(peers, {
					name: peer.HostName, dns_name: peer.DNSName, os: peer.OS, ips: peer.TailscaleIPs,
					online: peer.Online, active: peer.Active, exit_node_option: peer.ExitNodeOption,
					cur_addr: peer.CurAddr, relay: peer.Relay, last_seen: peer.LastSeen,
					rx: peer.RxBytes, tx: peer.TxBytes,
				});
		}
	return {
		state: s.BackendState,
		version: s.Version,
		tailnet: s.CurrentTailnet?.Name,
		dns_suffix: s.CurrentTailnet?.MagicDNSSuffix ?? s.MagicDNSSuffix,
		self: {
			dns_name: me.DNSName, ips: me.TailscaleIPs, online: me.Online,
			allowed_ips: me.AllowedIPs, primary_routes: me.PrimaryRoutes,
		},
		health: s.Health,
		peer_count: count,
		peers: peers,
		prefs: tailscale_prefs(),
	};
}

// dropbear's instances as procd runs them: whether each runs and its command line (no secrets:
// options and file paths). Null where procd has no dropbear service.
function ssh() {
	budget_check();
	let r = bus.call("service", "list", { name: "dropbear" });
	if (r.code) {
		if (!budget_left())
			die("the collect budget ran out");
		return null;
	}
	let service = r.ok?.dropbear;
	if (service == null)
		return null;
	let list = [];
	for (let id, instance in service.instances ?? {})
		push(list, { running: instance.running == true, command: instance.command ?? [] });
	return list;
}

function collect() {
	budget_check();
	let cursor = uci.cursor();
	let rundir = cursor.get("ddns", "global", "ddns_rundir") ?? RUNDIR;
	let ddns = [];
	cursor.foreach("ddns", "service", (s) => {
		budget_check();
		let base = `${rundir}/${s[".name"]}`;
		let pid = int(read(`${base}.pid`) ?? "0");
		push(ddns, {
			id: s[".name"],
			ip: read(`${base}.ip`),
			update: read(`${base}.update`),
			running: pid > 0 && fs.access(`/proc/${pid}`) == true,
		});
	});
	let uptime = split(read("/proc/uptime") ?? "", " ")[0];
	// The blocklist facts say what dnsmasq actually reads: when its main section points at a
	// legacy confdir (or a migration's restart marker is still pending), the files at the new
	// path are not loaded, so report no list (the controller migrates/pushes) and
	// `blocklist_conf` only says stale controlled files exist so turning filtering off still
	// removes them. This keeps an upgraded gateway from looking synced while dnsmasq reads
	// another directory.
	let active = cursor.get("dhcp", "@dnsmasq[0]", "confdir") == CONF_DIR_OPTION &&
		fs.access(RESTART_MARKER) != true;
	let head = active ? fs.readfile(BLOCKLIST, 128) : null;
	let blocklist_conf = fs.access(BLOCKLIST_CONF) == true;
	if (!active) {
		let stale = fs.access(BLOCKLIST) == true || blocklist_conf;
		for (let dir in LEGACY_DIRS)
			stale = stale || fs.access(`${dir}/blocklist.servers`) == true ||
				fs.access(`${dir}/blocklist.conf`) == true;
		blocklist_conf = stale;
	}
	budget_check();
	let doh = instances("https-dns-proxy");
	let dot = instances("stubby");
	let wireguard_facts = wireguard();
	budget_check();
	let tailscale_facts = tailscale();
	budget_check();
	let ssh_facts = ssh();
	budget_check();
	return {
		now: time(),
		uptime: uptime ? int(uptime) : null,
		ddns: ddns,
		doh: doh,
		dot: dot,
		blocklist: head == null ? null : split(head, "\n")[0],
		blocklist_conf: blocklist_conf,
		wireguard: wireguard_facts,
		tailscale: tailscale_facts,
		ssh: ssh_facts,
	};
}

export { collect };
