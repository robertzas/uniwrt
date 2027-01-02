//! The commands the jobs run on a node, answered as OpenWrt would: adoption's
//! (features/adoption.md, Path A: `/etc/openwrt_release`, the script that appends the
//! controller's key to dropbear's `authorized_keys`, the package manager's database (opkg's
//! status file, or apk's installed database and world file) and `sysupgrade -b -`), the
//! transaction tool's and the reads of the current configuration ([`crate::txn`], D-069), and
//! the gateway's DNS check (`nslookup`), and the DNS blocklist's push ([`super::tmp`]). Anything else exits 127, as `sh` does for a command it
//! cannot find.

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write as _,
};

use uniwrt_model::site::blocking::{CONF_DIR_OPTION, LEGACY_CONF_DIRS};
use uniwrt_node::{ExecOutput, ExecRequest, ExitStatus, proto::ops::NeighborReport};

use crate::{
    hand_edit::HandEdit,
    txn::{Now, Tool},
    world::{Node, World, cables::Wiring},
};

/// Root's password on a node that was set up by hand: the demo's, so not secret.
pub const ROOT_PASSWORD: &str = "demo";

/// What survives a node's reboots.
#[derive(Debug)]
pub(crate) struct Disk {
    /// The lines of dropbear's `authorized_keys`.
    pub(crate) authorized_keys: Vec<String>,
    /// Root's password; empty on a factory-default node, where dropbear lets root in without
    /// one.
    pub(crate) root_password: String,
    /// How many of the tool's bounces the LAN has followed ([`crate::link`]).
    pub(crate) bounces_followed: usize,
    /// The transaction tool, `/etc/config` and the init scripts.
    pub(crate) tool: Tool,
    /// Demo mode's drift, still to come or done.
    pub(crate) hand_edit: HandEdit,
    /// The packages installed from the feeds since the image ([`super::feeds`]).
    pub(crate) installed: BTreeSet<String>,
    /// The image's packages removed since ([`super::packages`], D-139).
    pub(crate) removed: BTreeSet<String>,
    /// The image's packages upgraded since, with their version ([`super::packages`]).
    pub(crate) upgraded: BTreeMap<&'static str, &'static str>,
    /// The wpad installed ([`super::wpad`]): the mesh one, with 802.11v, on a node set up by
    /// hand; the image's basic one on a factory gateway, until the wpad swap.
    pub(crate) wpad: &'static str,
    /// Whether the image brought batman-adv and batctl: not a factory image's (the bench
    /// device's), which gets them from the feeds ([`Disk::mesh_software`], D-108).
    pub(crate) batman_in_image: bool,
    /// The BSSes the `bss` op turned off, and `/etc/config/wireless` as it was then: a
    /// `wifi reload` (an apply that changes it) brings them back ([`Disk::bss_off`]).
    pub(crate) bss_off: Option<(String, BTreeSet<String>)>,
    /// The neighbor lists the `rrm` op set, by interface, with the `wireless` they were set
    /// under: hostapd forgets them when a reload restarts the BSSes ([`Disk::rrm`]).
    pub(crate) rrm: Option<(String, BTreeMap<String, Vec<NeighborReport>>)>,
    /// `/etc/config/network` as [`Disk::rewired`] last read it.
    pub(crate) wired_from: Option<String>,
    /// `/etc/config/wireless` and `/etc/config/network` as [`Disk::configured`] last read
    /// them, and whether they were read once.
    pub(crate) wireless_from: Option<String>,
    pub(crate) network_from: Option<String>,
    pub(crate) configs_read: bool,
    /// The channels netifd still holds for the radios `switch_chan` moved, by band index,
    /// with `wireless` as it was then: until a reload restarts them (D-113,
    /// [`Disk::netifd_channels`]).
    pub(crate) switched: Option<(Option<String>, BTreeMap<usize, u8>)>,
    /// `/tmp`, emptied by a boot ([`super::tmp`]).
    pub(crate) tmp: super::tmp::Tmp,
    /// What [`Disk::query_log`] last read ([`super::queries`]).
    pub(crate) queries_from: Option<super::queries::QueriesFrom>,
}

impl Default for Disk {
    /// A node with stock services and no `/etc/config`.
    fn default() -> Self {
        Self {
            authorized_keys: Vec::new(),
            root_password: ROOT_PASSWORD.to_owned(),
            bounces_followed: 0,
            tool: Tool::stock(),
            hand_edit: HandEdit::default(),
            installed: BTreeSet::new(),
            removed: BTreeSet::new(),
            upgraded: BTreeMap::new(),
            wpad: super::wpad::MESH,
            batman_in_image: true,
            bss_off: None,
            rrm: None,
            wired_from: None,
            wireless_from: None,
            network_from: None,
            configs_read: false,
            switched: None,
            tmp: super::tmp::Tmp::default(),
            queries_from: None,
        }
    }
}

impl Disk {
    /// A node's with `files` as its `/etc/config`, and stock otherwise.
    #[cfg(test)]
    pub(crate) fn holding(files: BTreeMap<String, String>) -> Self {
        let mut disk = Self::default();
        disk.tool.files = files;
        disk
    }

    /// The channels netifd holds for radios moved by `switch_chan`, by band index: none once a
    /// reload restarted them (`wifi reload`, or an apply that changes `wireless`).
    pub(crate) fn netifd_channels(&self) -> BTreeMap<usize, u8> {
        match &self.switched {
            Some((wireless, channels)) if self.tool.files.get("wireless") == wireless.as_ref() => {
                channels.clone()
            }
            _ => BTreeMap::new(),
        }
    }

    /// Notes that `switch_chan` moved the radio of band `index` off `channel`, which netifd
    /// holds until the radio restarts.
    pub(crate) fn switched(&mut self, index: usize, channel: u8) {
        let mut channels = self.netifd_channels();
        channels.entry(index).or_insert(channel);
        self.switched = Some((self.tool.files.get("wireless").cloned(), channels));
    }

    /// The BSSes that are off: those the `bss` op turned off, unless `wireless` changed since.
    pub(crate) fn bss_off(&self) -> BTreeSet<String> {
        match &self.bss_off {
            Some((wireless, off)) if self.tool.files.get("wireless") == Some(wireless) => {
                off.clone()
            }
            _ => BTreeSet::new(),
        }
    }

    /// Whether usteer steers clients here: it is installed with its config and enabled, and
    /// the wpad has 802.11v (not the basic one), so hostapd can send its requests.
    pub(crate) fn steers(&self) -> bool {
        self.installed.contains("usteer")
            && self.tool.files.contains_key("usteer")
            && self.tool.services.get("usteer") == Some(&true)
            && self.wpad != super::wpad::BASIC
    }

    /// The neighbor lists hostapd holds: those set since `wireless` last changed.
    pub(crate) fn rrm(&self) -> BTreeMap<String, Vec<NeighborReport>> {
        match &self.rrm {
            Some((wireless, lists)) if self.tool.files.get("wireless") == Some(wireless) => {
                lists.clone()
            }
            _ => BTreeMap::new(),
        }
    }

    /// The mesh's software the node has, as the agent names it: from the image, or installed
    /// from the feeds since.
    pub(crate) fn mesh_software(&self) -> Vec<&'static str> {
        [
            ("batman-adv", MESH_PACKAGES[0]),
            ("batctl", MESH_PACKAGES[1]),
        ]
        .into_iter()
        .filter(|(_, package)| self.batman_in_image || self.installed.contains(*package))
        .map(|(software, _)| software)
        .collect()
    }

    /// What `network` does with the ports, once it changed since the last call.
    pub(crate) fn rewired(&mut self) -> Option<Wiring> {
        let network = self.tool.files.get("network");
        if self.wired_from.as_ref() == network && self.wired_from.is_some() {
            return None;
        }
        self.wired_from = Some(network.cloned().unwrap_or_default());
        Some(Wiring::of(network.map(String::as_str)))
    }

    /// The node's `wireless` and `network` files, once either changed since the last call
    /// (always the first time): what its radios, mesh and batman-adv settings follow.
    pub(crate) fn configured(&mut self) -> Option<(Option<String>, Option<String>)> {
        let wireless = self.tool.files.get("wireless");
        let network = self.tool.files.get("network");
        if self.configs_read
            && self.wireless_from.as_ref() == wireless
            && self.network_from.as_ref() == network
        {
            return None;
        }
        self.configs_read = true;
        self.wireless_from = wireless.cloned();
        self.network_from = network.cloned();
        Some((self.wireless_from.clone(), self.network_from.clone()))
    }

    /// Node `n`'s, configured by hand to run the simulated network ([`super::config`]); a
    /// `factory` gateway's and the bench device's are OpenWrt's own, and root has no password.
    pub(crate) fn of(world: &World, n: usize, factory: bool) -> Self {
        let node = &world.nodes[n];
        let factory = (factory && node.gateway) || node.bench;
        let mut tool = Tool::stock();
        tool.files = if factory {
            super::config::factory_files(node)
        } else {
            super::config::files(world, n)
        };
        if !node.gateway && !factory {
            for service in super::config::AP_OFF {
                tool.services.insert(service.to_owned(), false);
            }
        }
        Self {
            root_password: if factory {
                String::new()
            } else {
                ROOT_PASSWORD.to_owned()
            },
            tool,
            wpad: if factory {
                super::wpad::BASIC
            } else {
                super::wpad::MESH
            },
            batman_in_image: !node.bench,
            ..Self::default()
        }
    }
}

/// The feed packages that bring the mesh's software to a factory image (the firmware's mesh
/// essentials).
const MESH_PACKAGES: [&str; 2] = ["kmod-batman-adv", "batctl-default"];

/// The installed packages, `(name, version, installed on purpose)`, the same on every node
/// (batman-adv's only where the image has it, [`Disk::batman_in_image`]).
const PACKAGES: [(&str, &str, bool); 22] = [
    ("base-files", "1647-r1", false),
    ("batctl-full", "2025.4-r1", true),
    ("busybox", "1.37.0-r5", false),
    ("ca-bundle", "20250419-r1", false),
    ("dnsmasq", "2.91-r1", false),
    ("dropbear", "2025.88-r1", false),
    ("firewall4", "2025.07.17~0d9b5dd8-r1", false),
    ("fstools", "2025.06.26~1d7f3cd4-r1", false),
    ("hostapd-common", "2025.08.26~ced4f2b0-r1", false),
    ("iw", "6.9-r2", false),
    ("kmod-batman-adv", "6.12.58.2025.4-r1", true),
    ("libc", "1.2.5-r5", false),
    ("logd", "2025.07.12~c5c3ba7e-r1", false),
    ("netifd", "2025.10.12~1ac2d73a-r1", false),
    ("odhcpd-ipv6only", "2025.10.02~b0e6e1ac-r1", false),
    ("procd", "2025.07.29~6b3b2c4f-r1", false),
    ("rpcd", "2025.08.04~71a0a556-r1", false),
    ("ubus", "2025.07.02~b20eb9e0-r1", false),
    ("ucode", "2025.10.06~a1e9c0d8-r1", false),
    ("ucode-mod-nl80211", "2025.10.06~a1e9c0d8-r1", false),
    ("uci", "2025.07.18~e4bd97b7-r1", false),
    ("wpad-mesh-mbedtls", "2025.08.26~ced4f2b0-r1", true),
];

/// `node`'s clock at `now_ms` (the world's).
pub(crate) fn now(node: &Node, now_ms: i64) -> Now {
    Now {
        uptime_s: u64::try_from((now_ms - node.booted_ms) / 1000).unwrap_or(0),
        unix_s: now_ms / 1000,
        booted_ms: node.booted_ms,
    }
}

/// Runs `request` on `node`, whose files are on `disk`, at `now_ms` (the world's clock).
pub(crate) fn exec(node: &Node, request: &ExecRequest, disk: &mut Disk, now_ms: i64) -> ExecOutput {
    // A package command through the controller's feed mirror (D-147): the simulated feeds
    // answer it as they would the node's own.
    if let Some((_, _, command)) = uniwrt_node::pkg::via::unwrap(&request.argv) {
        let mut inner = request.clone();
        inner.argv = command.to_vec();
        return exec(node, &inner, disk, now_ms);
    }
    // A command tried until it succeeds (the wpad swap's index update): it does at once here.
    if let Some(command) = uniwrt_node::pkg::unretried(&request.argv) {
        let mut inner = request.clone();
        inner.argv = command.to_vec();
        return answer(node, &inner, disk, now_ms);
    }
    answer(node, request, disk, now_ms)
}

fn answer(node: &Node, request: &ExecRequest, disk: &mut Disk, now_ms: i64) -> ExecOutput {
    let now = now(node, now_ms);
    if let Some(output) = disk.tool.exec(&request.argv, request.stdin.as_deref(), now) {
        return output;
    }
    let argv: Vec<&str> = request.argv.iter().map(String::as_str).collect();
    if let Some(output) = software(node, &argv, disk) {
        return output;
    }
    // A decommission's wipe (D-131): it starts and nothing reports back; the simulated node
    // stays on the air, as a device the adopted ones see.
    if argv.get(5) == Some(&uniwrt_node::decommission::LOG) {
        return ExecOutput {
            status: ExitStatus::Code(0),
            stdout: b"started\n".to_vec(),
            stderr: Vec::new(),
        };
    }
    if let ["sh", "-c", script] = argv.as_slice()
        && *script == uniwrt_node::support::SCRIPT
    {
        return super::snapshot::snapshot(node);
    }
    if node.gateway
        && let Some(output) = wan_probe(node, &argv, &disk.tool.files, now_ms)
    {
        return output;
    }
    if node.gateway
        && let Some(output) = wan_check(node, &argv, &disk.tool.files)
    {
        return output;
    }
    if node.gateway
        && let ["sh", "-s", "--", phase @ ..] = argv.as_slice()
    {
        let files = &disk.tool.files;
        let up = crate::isp::uplink(
            files.get("network").map(String::as_str),
            node.model.wan_port,
        )
        .ipv4();
        let running = disk.tool.services.get("sqm") == Some(&true);
        let shaped = crate::line::shaped(files.get("sqm").map(String::as_str), running);
        return ok(crate::line::speed_test(phase, up, shaped, now.uptime_s * 100).into_bytes());
    }
    if let ["passwd", "root"] = argv.as_slice() {
        return passwd(request.stdin.as_deref(), &mut disk.root_password);
    }
    let keys = &mut disk.authorized_keys;
    match argv.as_slice() {
        ["cat", "/etc/openwrt_release"] => ok(release(node).into_bytes()),
        // A reload restarts the radios a channel switch moved on the channel they run (D-113);
        // after a switch that didn't take, the sim's radios run what it announced already.
        ["wifi", "reload"] => {
            disk.switched = None;
            disk.bss_off = None;
            disk.rrm = None;
            ok(Vec::new())
        }
        ["ubus", "call", "system", "board"] => {
            ok(super::system::board(node)["board"].to_string().into_bytes())
        }
        // The identity MAC's candidates (`uniwrt_node::adoption_port::identity`): board.json's
        // label MAC comes first.
        ["sh", "-c", script] if script.contains("label_macaddr") => {
            ok(format!("{}\n", node.mac).into_bytes())
        }
        // The controller logs in from host .50 of the LAN.
        ["env"] => {
            let [a, b, c, _] = node.ip.octets();
            ok(format!(
                "USER=root\nSSH_CONNECTION={a}.{b}.{c}.50 50022 {} 22\nHOME=/root\n",
                node.ip
            )
            .into_bytes())
        }
        ["sh", "-c", script, "sh", key] if script.contains("/etc/dropbear/authorized_keys") => {
            let answer = if keys.iter().any(|line| line == key) {
                "present"
            } else {
                keys.push((*key).to_owned());
                "added"
            };
            ok(format!("{answer}\n").into_bytes())
        }
        [
            "grep",
            "-E",
            "^(Package|Version|Status):",
            "/usr/lib/opkg/status",
        ] if node.release.package_manager == "opkg" => ok(opkg_status(disk).into_bytes()),
        ["grep", "-E", "^[PV]:", "/lib/apk/db/installed"]
            if node.release.package_manager == "apk" =>
        {
            ok(apk_installed(disk).into_bytes())
        }
        ["cat", "/etc/apk/world"] if node.release.package_manager == "apk" => {
            ok(apk_world(disk).into_bytes())
        }
        ["sysupgrade", "-b", "-"] => ok(backup(&disk.tool.files, keys, now_ms)),
        ["nslookup", name, "127.0.0.1"] if node.gateway => ok(format!(
            "Server:\t\t127.0.0.1\nAddress:\t127.0.0.1:53\n\nName:\t{name}\nAddress: 192.0.2.53\n"
        )
        .into_bytes()),
        [command, ..] => failed(127, format!("sh: {command}: not found\n")),
        [] => failed(127, "sh: : not found\n".to_owned()),
    }
}

/// The commands that change the node's software and `/tmp`: the wpad swap's, the feeds' and the
/// DNS blocklist push's.
fn software(node: &Node, argv: &[&str], disk: &mut Disk) -> Option<ExecOutput> {
    let manager = node.release.package_manager;
    super::wpad::exec(argv, manager, &mut disk.wpad)
        .or_else(|| super::packages::exec(argv, manager, disk))
        .or_else(|| super::feeds::exec(argv, manager, &mut disk.installed, &mut disk.tool))
        .or_else(|| distfeeds(node, argv))
        .or_else(|| {
            let services = &mut disk.tool.services;
            super::tmp::exec(argv, &mut disk.tmp, node.booted_ms, services)
        })
        .or_else(|| blocklist_script(argv, node.booted_ms, &mut disk.tmp, &mut disk.tool))
}

/// The DNS blocklist push's shell scripts: the migration that points dnsmasq at the new
/// confdir and the safe cleanup of the legacy directories' controller files.
fn blocklist_script(
    argv: &[&str],
    booted_ms: i64,
    tmp: &mut super::tmp::Tmp,
    tool: &mut Tool,
) -> Option<ExecOutput> {
    let ["sh", "-c", script] = argv else {
        return None;
    };
    if script.contains("uci -q get dhcp.@dnsmasq[0].confdir") {
        return Some(migrate_blocklist(tmp, tool, booted_ms));
    }
    if script.contains("cleanup_legacy") {
        for dir in LEGACY_CONF_DIRS {
            for name in ["blocklist.conf", "blocklist.servers"] {
                tmp.remove(booted_ms, &format!("{dir}/{name}"));
            }
        }
        return Some(ok(Vec::new()));
    }
    None
}

/// Answers the engine's migration script against the node's `dhcp` package: a legacy confdir is
/// committed to [`CONF_DIR_OPTION`] with the pending-restart marker; anything else is refused
/// as the script does.
fn migrate_blocklist(tmp: &mut super::tmp::Tmp, tool: &mut Tool, booted_ms: i64) -> ExecOutput {
    let mut package = tool
        .files
        .get("dhcp")
        .and_then(|text| uniwrt_uci::parse("dhcp", text).ok());
    let conf = package
        .as_ref()
        .and_then(|package| package.sections_of("dnsmasq").next())
        .and_then(|section| section.option("confdir"))
        .unwrap_or_default()
        .to_owned();
    if conf == CONF_DIR_OPTION {
        return ok(b"current\n".to_vec());
    }
    let legacy = LEGACY_CONF_DIRS
        .iter()
        .any(|dir| format!("{dir},*.conf") == conf || conf == *dir);
    if !legacy {
        let conf = if conf.is_empty() { "none" } else { &conf };
        return failed(
            1,
            format!(
                "the gateway uses dnsmasq confdir {conf}; apply the configuration to migrate it\n"
            ),
        );
    }
    if tool.open().is_some() || tool.has_staged("dhcp") {
        return failed(
            1,
            "a node transaction is open; the blocklist directory will be migrated after it ends\n"
                .to_owned(),
        );
    }
    let Some(section) = package
        .as_mut()
        .and_then(|package| package.sections.iter_mut().find(|s| s.kind == "dnsmasq"))
    else {
        return failed(1, "cannot migrate the blocklist directory\n".to_owned());
    };
    section.set("confdir", CONF_DIR_OPTION);
    // The real script creates the root-owned directory and writes the pending marker inside
    // it before committing the option.
    tmp.mkdir_p(booted_ms, uniwrt_model::site::blocking::CONF_DIR);
    if let Err(err) = tmp.write(booted_ms, super::tmp::RESTART_MARKER, Vec::new()) {
        return failed(
            1,
            format!("cannot migrate the blocklist directory: {err}\n"),
        );
    }
    let text = package.expect("a parsed package").to_file();
    tool.files.insert("dhcp".to_owned(), text);
    ok(b"migrated\n".to_vec())
}

/// The feed configuration's read (D-147): the release's official feeds.
fn distfeeds(node: &Node, argv: &[&str]) -> Option<ExecOutput> {
    let ["sh", "-c", script] = argv else {
        return None;
    };
    let (release, model) = (node.release, node.model);
    [uniwrt_node::pkg::feeds::OPKG, uniwrt_node::pkg::feeds::APK]
        .contains(script)
        .then(|| {
            let text = super::feeds::distfeeds(
                release.version,
                model.target,
                model.arch,
                release.package_manager,
            );
            ok(text.into_bytes())
        })
}

/// The WAN test's commands on the gateway (`ping`, `nslookup` through a resolver, `wget`): they
/// answer once the ISP gave the WAN what they need.
/// The WAN quality monitor's round and traceroute (D-144).
fn wan_probe(
    node: &Node,
    argv: &[&str],
    files: &std::collections::BTreeMap<String, String>,
    now_ms: i64,
) -> Option<ExecOutput> {
    let up = || {
        crate::isp::uplink(
            files.get("network").map(String::as_str),
            node.model.wan_port,
        )
        .ipv4()
    };
    match argv {
        ["ucode", "/var/run/uniwrt/agent/probe.uc", spec] => {
            Some(super::probe::round(spec, up(), now_ms))
        }
        ["traceroute", .., "--", host] => Some(super::probe::traceroute(host, up())),
        _ => None,
    }
}

fn wan_check(
    node: &Node,
    argv: &[&str],
    files: &std::collections::BTreeMap<String, String>,
) -> Option<ExecOutput> {
    let uplink = crate::isp::uplink(
        files.get("network").map(String::as_str),
        node.model.wan_port,
    );
    let ipv6 = uplink.wan6.as_ref().is_some_and(|(_, up)| *up);
    let reached = match argv {
        ["ping", "-6", ..] => ipv6,
        ["ping" | "wget", ..] => uplink.ipv4(),
        ["nslookup", _, server] if *server != "127.0.0.1" => uplink.ipv4(),
        _ => return None,
    };
    Some(match (argv[0], reached) {
        ("ping", true) => ok(
            b"3 packets transmitted, 3 packets received, 0% packet loss\n\
                              round-trip min/avg/max = 3.912/4.410/5.208 ms\n"
                .to_vec(),
        ),
        ("ping", false) => failed(1, "ping: sendto: Network unreachable\n".to_owned()),
        ("nslookup", true) => ok(format!(
            "Server:\t\t{server}\nAddress:\t{server}:53\n\nName:\t{name}\nAddress: 192.0.2.53\n",
            server = argv[2],
            name = argv[1],
        )
        .into_bytes()),
        ("nslookup", false) => failed(
            1,
            ";; connection timed out; no servers could be reached\n".to_owned(),
        ),
        (_, true) => ok(Vec::new()),
        (_, false) => failed(4, "wget: download timed out\n".to_owned()),
    })
}

/// BusyBox's `passwd`: the new password twice on stdin.
/// What `sysupgrade -b -` writes (D-126): the node's `/etc/config` and dropbear's
/// `authorized_keys`, as files written at `now_ms` (so two backups of the same files differ in
/// their bytes only, as on OpenWrt when a file is touched).
fn backup(files: &BTreeMap<String, String>, keys: &[String], now_ms: i64) -> Vec<u8> {
    let config: Vec<(String, &[u8])> = files
        .iter()
        .map(|(name, text)| (format!("etc/config/{name}"), text.as_bytes()))
        .collect();
    let mut authorized = keys.join("\n");
    if !authorized.is_empty() {
        authorized.push('\n');
    }
    let mut all: Vec<(&str, &[u8])> = config.iter().map(|(p, t)| (p.as_str(), *t)).collect();
    all.push(("etc/dropbear/authorized_keys", authorized.as_bytes()));
    uniwrt_node::archive::pack(&all, u64::try_from(now_ms / 1000).unwrap_or(0))
}

fn passwd(stdin: Option<&[u8]>, password: &mut String) -> ExecOutput {
    let typed = String::from_utf8_lossy(stdin.unwrap_or_default());
    let mut lines = typed.lines();
    match (lines.next(), lines.next()) {
        (Some(new), Some(again)) if new == again && !new.is_empty() => {
            new.clone_into(password);
            ok(b"Changing password for root
New password: 
Retype password: 
                 passwd: password for root changed by root
"
            .to_vec())
        }
        _ => failed(
            1,
            "passwd: passwords don't match
"
            .to_owned(),
        ),
    }
}

fn release(node: &Node) -> String {
    let (model, release) = (node.model, node.release);
    format!(
        "DISTRIB_ID='OpenWrt'\nDISTRIB_RELEASE='{version}'\nDISTRIB_REVISION='{revision}'\n\
         DISTRIB_TARGET='{target}'\nDISTRIB_ARCH='{arch}'\n\
         DISTRIB_DESCRIPTION='OpenWrt {version} {revision}'\nDISTRIB_TAINTS=''\n",
        version = release.version,
        revision = release.revision,
        target = model.target,
        arch = model.arch,
    )
}

fn opkg_status(disk: &Disk) -> String {
    let mut out = String::new();
    for (name, version, wanted) in all(disk) {
        let flag = if wanted { "user" } else { "ok" };
        let _ = writeln!(
            out,
            "Package: {name}\nVersion: {version}\nStatus: install {flag} installed"
        );
    }
    out
}

/// The image's packages as built, `(name, version, installed on purpose)`; what `/rom` holds.
pub(crate) fn image_packages() -> impl Iterator<Item = (&'static str, &'static str, bool)> {
    PACKAGES.into_iter()
}

/// The image's packages (with the node's wpad, less those removed, at their upgraded version)
/// and those installed since, `(name, version, installed on purpose)`.
pub(crate) fn all(disk: &Disk) -> impl Iterator<Item = (&str, &str, bool)> {
    let wpad = disk.wpad;
    PACKAGES
        .into_iter()
        .filter(|(name, ..)| {
            disk.batman_in_image || !matches!(*name, "kmod-batman-adv" | "batctl-full")
        })
        .filter(|(name, ..)| !disk.removed.contains(*name))
        .map(move |(name, version, wanted)| {
            let version = disk.upgraded.get(name).copied().unwrap_or(version);
            if name == super::wpad::MESH {
                (wpad, version, wanted)
            } else {
                (name, version, wanted)
            }
        })
        .chain(disk.installed.iter().filter_map(|name| {
            super::feeds::version(name)
                .or_else(|| super::packages::version(name))
                .map(|version| (name.as_str(), version, !super::packages::dependency(name)))
        }))
}

fn apk_installed(disk: &Disk) -> String {
    let mut out = String::new();
    for (name, version, _) in all(disk) {
        let _ = writeln!(out, "P:{name}\nV:{version}");
    }
    out
}

fn apk_world(disk: &Disk) -> String {
    let mut out = String::new();
    for (name, _, wanted) in all(disk) {
        if wanted {
            let _ = writeln!(out, "{name}");
        }
    }
    out
}

pub(crate) fn ok(stdout: Vec<u8>) -> ExecOutput {
    ExecOutput {
        status: ExitStatus::Code(0),
        stdout,
        stderr: Vec::new(),
    }
}

pub(crate) fn failed(code: u32, stderr: String) -> ExecOutput {
    ExecOutput {
        status: ExitStatus::Code(code),
        stdout: Vec::new(),
        stderr: stderr.into_bytes(),
    }
}
