//! [`SimLink`]: one simulated node behind [`NodeLink`]. It answers the agent's ops as the
//! event-loop agent does (`collect`, `subscribe`/`unsubscribe`, `set_interval`, `log_follow`,
//! `ping`, `scan`), keeps what they asked for in the node's [`Session`], runs only the commands
//! the jobs and services run (`render::commands`), streams only the diagnostics toolkit's
//! (`diag`), opens terminals on a pretend shell (`terminal`), and takes uploads to `/tmp` only.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
    time::Duration,
};

use bytes::Bytes;
use serde::de::DeserializeOwned;
use serde_json::{Value, json, value::RawValue};
use tokio::sync::{broadcast, watch};
use uniwrt_node::{
    AgentEvent, AgentState, Error, ExecOutput, ExecRequest, ExecStream, ExitStatus, LinkState,
    NodeLink, PtySize, Result, Terminal,
    proto::ops::{LogFollow, LogMode, NeighborReport, Set, SetInterval, Topic},
};

use crate::{
    fleet::{Shared, lock},
    render,
};

mod backhaul;
mod diag;
mod faults;
mod port;
mod steering;
mod terminal;

pub use faults::LinkFaults;
pub(crate) use faults::collect_with_faults;

/// A simulated node's link. Clones share it.
#[derive(Clone)]
pub struct SimLink {
    pub(crate) shared: Arc<Shared>,
    pub(crate) node: usize,
}

/// What the running agent was asked for; an agent that starts again starts empty.
#[derive(Debug, Default)]
pub(crate) struct Session {
    pub(crate) topics: BTreeSet<Topic>,
    /// By interval in ms: the sets it carries and when it is next due (world ms).
    pub(crate) ticks: BTreeMap<u64, Tick>,
    pub(crate) log: Option<LogFollowing>,
}

#[derive(Debug)]
pub(crate) struct Tick {
    pub(crate) sets: BTreeSet<Set>,
    pub(crate) due_ms: i64,
}

#[derive(Debug)]
pub(crate) struct LogFollowing {
    pub(crate) mode: LogMode,
    pub(crate) interval_ms: u64,
    pub(crate) due_ms: i64,
    /// The last logd id pushed.
    pub(crate) after_id: u64,
}

impl SimLink {
    /// Whether the node's `authorized_keys` holds `line`, as adoption installs it.
    pub fn trusts(&self, line: &str) -> bool {
        lock(&self.shared.nodes[self.node].disk)
            .authorized_keys
            .iter()
            .any(|key| key == line)
    }

    /// Adds `line` to the node's `authorized_keys`, as adoption does: demo mode's nodes
    /// adopted at start trust the controller's key.
    pub fn authorize(&self, line: &str) {
        let keys = &mut lock(&self.shared.nodes[self.node].disk).authorized_keys;
        if !keys.iter().any(|key| key == line) {
            keys.push(line.to_owned());
        }
    }

    /// Whether `password` is root's: the empty one on a factory-default node, which dropbear
    /// lets in without one.
    pub fn root_password_is(&self, password: &str) -> bool {
        lock(&self.shared.nodes[self.node].disk).root_password == password
    }

    /// Whether its SSH servers let root in with a password (D-150): not where its `dropbear`
    /// file turned passwords off.
    pub fn takes_passwords(&self) -> bool {
        crate::render::ssh::passwords(&lock(&self.shared.nodes[self.node].disk).tool.files)
    }

    /// The addresses the node answers at: its own and, on the gateway, every address of its
    /// `lan` (two while a renumbering bridges the old subnet and the new, D-081).
    /// The bench device answers at its lease only, while it holds one; a node that is down
    /// (rebooting), at none.
    pub fn hosts(&self) -> Vec<String> {
        let world = self.shared.world();
        let node = &world.nodes[self.node];
        if !world.on_lan(self.node) || !node.up() {
            return Vec::new();
        }
        let mut hosts = vec![node.ip];
        if node.gateway {
            let disk = lock(&self.shared.nodes[self.node].disk);
            for address in render::config::lan_addresses(&disk.tool.files) {
                if !hosts.contains(&address) {
                    hosts.push(address);
                }
            }
        }
        hosts.iter().map(ToString::to_string).collect()
    }

    /// The addresses the node answers at on the gateway's adoption port, which only a login to
    /// the gateway reaches (`direct-tcpip`): the bench device's static LAN addresses while the
    /// port isn't lent; none for other nodes.
    pub fn segment_hosts(&self) -> Vec<String> {
        let world = self.shared.world();
        if !world.is_bench(self.node) {
            return Vec::new();
        }
        let gateway = lock(&self.shared.nodes[0].disk);
        let device = lock(&self.shared.nodes[self.node].disk);
        port::bench_hosts(&world, &gateway.tool.files, &device.tool.files)
            .iter()
            .map(ToString::to_string)
            .collect()
    }

    fn answer(&self, op: &str, args: &RawValue) -> Result<Value> {
        if !self.running() {
            return Err(Error::AgentUnavailable {
                reason: "the simulated node is down".to_owned(),
            });
        }
        let mut world = self.shared.world();
        let mut session = self.shared.session(self.node);
        let now_ms = world.now_ms();
        Ok(match op {
            "ping" => json!({"ts": now_ms}),
            "collect" => {
                let sets: Vec<Set> = field(op, args, "sets")?;
                let disk = lock(&self.shared.nodes[self.node].disk);
                let faults = lock(&self.shared.nodes[self.node].faults).clone();
                collect_with_faults(&world, self.node, &sets, &disk, &faults)
            }
            "read_file" => self.read_file(op, args)?,
            "subscribe" | "unsubscribe" => {
                let topics: Vec<Topic> = field(op, args, "topics")?;
                if op == "subscribe" {
                    session.topics.extend(topics);
                } else {
                    session.topics.retain(|topic| !topics.contains(topic));
                }
                json!({"topics": session.topics})
            }
            "set_interval" => {
                let interval_ms: u64 = field(op, args, "interval_ms")?;
                let sets: Vec<Set> = field(op, args, "sets")?;
                if interval_ms != 0
                    && !(SetInterval::MIN_MS..=SetInterval::MAX_MS).contains(&interval_ms)
                {
                    return Err(bad_request(op, "interval_ms is out of range"));
                }
                for tick in session.ticks.values_mut() {
                    tick.sets.retain(|set| !sets.contains(set));
                }
                session.ticks.retain(|_, tick| !tick.sets.is_empty());
                if interval_ms > 0 && !sets.is_empty() {
                    session
                        .ticks
                        .entry(interval_ms)
                        .or_insert_with(|| Tick {
                            sets: BTreeSet::new(),
                            due_ms: now_ms + interval_ms as i64,
                        })
                        .sets
                        .extend(sets);
                }
                let intervals: BTreeMap<_, _> = session
                    .ticks
                    .iter()
                    .flat_map(|(&ms, tick)| tick.sets.iter().map(move |set| (set.as_str(), ms)))
                    .collect();
                json!({"intervals": intervals})
            }
            "log_follow" => {
                let mode: LogMode = field(op, args, "mode")?;
                let backfill: u32 = field(op, args, "backfill")?;
                let interval_ms: u64 = field(op, args, "interval_ms")?;
                session.log = (mode != LogMode::Off).then(|| {
                    let records = &world.nodes[self.node].logd.records;
                    let backfill = backfill.min(LogFollow::MAX_BACKFILL) as usize;
                    let after_id = records
                        .len()
                        .checked_sub(backfill + 1)
                        .and_then(|first| records.get(first))
                        .map_or(0, |record| record.id);
                    LogFollowing {
                        mode,
                        interval_ms: interval_ms.max(100),
                        // The backfill goes out with the next second.
                        due_ms: now_ms,
                        after_id,
                    }
                });
                json!({"mode": mode})
            }
            "bss" => self.bss(&world, op, args)?,
            "leds" => {
                let off: bool = field(op, args, "off")?;
                let node = &mut world.nodes[self.node];
                node.leds_off_boot = off.then_some(node.booted_ms);
                render::system::leds(node)
            }
            "tailscale" => self.tailscale(&mut world, op, args, now_ms)?,
            "ban" => self.ban(&mut world, op, args)?,
            "rrm" => self.rrm(&world, op, args)?,
            "btm" => self.btm(&mut world, op, args)?,
            "ubus" => self.ubus(&mut world, op, args)?,
            "mtu" => self.mtu(&world, op, args)?,
            "exec" => {
                drop(session);
                self.exec_op(&mut world, op, args)?
            }
            "scan" => self.scan(&world, op, args)?,
            _ => return Err(bad_request(op, "unknown op")),
        })
    }

    /// `scan`: a radio's scan answer ([`render::scan::scan`]).
    fn scan(&self, world: &crate::world::World, op: &str, args: &RawValue) -> Result<Value> {
        let ifname: String = field(op, args, "ifname")?;
        render::scan::scan(world, self.node, &ifname).ok_or_else(|| Error::Remote {
            op: op.to_owned(),
            code: "not_found".to_owned(),
            msg: format!("the radio cannot scan: no such device {ifname}"),
        })
    }

    /// `tailscale`: the gateway's daemon ([`render::tailscale::op`]), installed once its
    /// `firewall` file has the zone.
    fn tailscale(
        &self,
        world: &mut crate::world::World,
        op: &str,
        args: &RawValue,
        now_ms: i64,
    ) -> Result<Value> {
        let request: Value = serde_json::from_str(args.get())
            .map_err(|err| bad_request(op, &format!("arguments: {err}")))?;
        let installed = {
            let disk = lock(&self.shared.nodes[self.node].disk);
            let firewall = disk.tool.files.get("firewall");
            let firewall = firewall.and_then(|text| uniwrt_uci::parse("firewall", text).ok());
            render::tailscale::installed(firewall.as_ref())
        };
        let daemon = &mut world.nodes[self.node].tailscale;
        render::tailscale::op(daemon, installed, now_ms, &request)
            .map_err(|(code, msg)| remote(op, code, &msg))
    }

    /// `bss`: the BSSes of a phy to keep off, until `wireless` changes (a reload brings them
    /// back), as `node-agent/bss.uc` has hostapd do.
    fn bss(&self, world: &crate::world::World, op: &str, args: &RawValue) -> Result<Value> {
        let phy: String = field(op, args, "phy")?;
        let off: Vec<String> = field(op, args, "off")?;
        let node = &world.nodes[self.node];
        let Some((index, band)) = node
            .radios
            .iter()
            .enumerate()
            .filter(|(_, radio)| !radio.disabled)
            .map(|(index, radio)| (index, radio.band))
            .find(|(index, _)| format!("phy{index}") == phy)
        else {
            return Err(Error::Remote {
                op: op.to_owned(),
                code: "not_found".to_owned(),
                msg: format!("netifd has no hostapd config of {phy}"),
            });
        };
        let mut disk = lock(&self.shared.nodes[self.node].disk);
        let aps = render::config::aps(&disk.tool.files);
        let mine = render::wifi::ap_ifaces(&aps, index, band);
        let mut now_off = disk.bss_off();
        now_off.retain(|ifname| !mine.iter().any(|(_, i, _)| i == ifname));
        let (dropped, kept): (Vec<_>, Vec<_>) = mine
            .into_iter()
            .map(|(_, ifname, _)| ifname)
            .partition(|ifname| off.contains(ifname));
        now_off.extend(dropped.iter().cloned());
        let wireless = disk.tool.files.get("wireless").cloned().unwrap_or_default();
        disk.bss_off = Some((wireless, now_off));
        Ok(json!({"radios": [{"radio": null, "on": kept, "off": dropped}]}))
    }

    /// `ban`: hostapd's bans on the node's access points (`node-agent/ban.uc`), which the world
    /// keeps its clients to.
    fn ban(&self, world: &mut crate::world::World, op: &str, args: &RawValue) -> Result<Value> {
        #[derive(serde::Deserialize)]
        struct Entry {
            addr: uniwrt_core::MacAddr,
            ms: u32,
            #[serde(default)]
            kick: bool,
        }
        let bans: Vec<Entry> = field(op, args, "bans")?;
        let (off, aps) = {
            let disk = lock(&self.shared.nodes[self.node].disk);
            (disk.bss_off(), render::config::aps(&disk.tool.files))
        };
        let bsses: Vec<String> = world.nodes[self.node]
            .radios
            .iter()
            .filter(|radio| !radio.disabled)
            .flat_map(|radio| render::wifi::ap_ifaces(&aps, radio.band.index(), radio.band))
            .map(|(_, ifname, _)| ifname)
            .filter(|ifname| !off.contains(ifname))
            .collect();
        let kicked: Vec<Value> = bans
            .iter()
            .filter_map(|b| {
                let kicked_from = world.ban(self.node, b.addr, b.ms, b.kick)?;
                Some(json!({"ifname": kicked_from.ap_iface(), "addr": b.addr.to_string()}))
            })
            .collect();
        Ok(json!({"bsses": bsses, "kicked": kicked, "failed": []}))
    }

    /// `rrm`: every access point's own neighbor report, and the lists set (`node-agent/rrm.uc`),
    /// which last until `wireless` changes.
    fn rrm(&self, world: &crate::world::World, op: &str, args: &RawValue) -> Result<Value> {
        let lists: BTreeMap<String, Vec<NeighborReport>> = field(op, args, "lists")?;
        let mut disk = lock(&self.shared.nodes[self.node].disk);
        let aps = render::config::aps(&disk.tool.files);
        let bsses = render::wifi::bsses(world, self.node, &aps, &disk.bss_off());
        let own: Vec<Value> = bsses
            .iter()
            .map(|(ifname, ssid, bssid, band, channel)| {
                // BSSID, BSSID information, operating class, channel and PHY type (HE).
                let class = if *band == crate::world::radio::Band::G2 {
                    81
                } else {
                    128
                };
                let hex = bssid.to_string().replace(':', "");
                let nr = format!("{hex}8f000000{class:02x}{channel:02x}0e");
                json!({"ifname": ifname, "bssid": bssid.to_string(), "ssid": ssid, "nr": nr})
            })
            .collect();
        let mut held = disk.rrm();
        let (mut set, mut failed) = (Vec::new(), Vec::new());
        for (ifname, mut list) in lists {
            if !bsses.iter().any(|(i, ..)| *i == ifname) {
                failed
                    .push(json!({"ifname": ifname, "error": "no access point with 802.11k there"}));
                continue;
            }
            list.sort();
            if held.get(&ifname) != Some(&list) {
                set.push(ifname.clone());
                held.insert(ifname, list);
            }
        }
        let wireless = disk.tool.files.get("wireless").cloned().unwrap_or_default();
        disk.rrm = Some((wireless, held));
        Ok(json!({"own": own, "set": set, "failed": failed}))
    }

    /// `read_file` of a package in `/etc/config`, which is all the controller reads so.
    fn read_file(&self, op: &str, args: &RawValue) -> Result<Value> {
        let path: String = field(op, args, "path")?;
        let disk = lock(&self.shared.nodes[self.node].disk);
        let file = path
            .strip_prefix("/etc/config/")
            .and_then(|name| disk.tool.files.get(name));
        match file {
            Some(data) => Ok(json!({"data": data, "truncated": false})),
            None => Err(Error::Remote {
                op: op.to_owned(),
                code: "not_found".to_owned(),
                msg: format!("{path}: No such file or directory"),
            }),
        }
    }

    /// The `exec` op: the same command engine as [`NodeLink::exec`], answering the agent's
    /// `{"code","signal","stdout","stderr"}` shape.
    fn exec_op(&self, world: &mut crate::world::World, op: &str, args: &RawValue) -> Result<Value> {
        let raw: Value = serde_json::from_str(args.get())
            .map_err(|err| bad_request(op, &format!("arguments: {err}")))?;
        let Some(parts) = raw.get("argv").and_then(Value::as_array) else {
            return Err(bad_request(op, "argv must be a non-empty array"));
        };
        if parts.is_empty() {
            return Err(bad_request(op, "argv must be a non-empty array"));
        }
        let mut list = Vec::with_capacity(parts.len());
        for arg in parts {
            let Some(text) = arg.as_str() else {
                return Err(bad_request(op, "argv must hold strings without NUL bytes"));
            };
            if text.contains('\0') {
                return Err(bad_request(op, "argv must hold strings without NUL bytes"));
            }
            list.push(text.to_owned());
        }
        let timeout_ms = match raw.get("timeout_ms") {
            None | Some(Value::Null) => uniwrt_node::proto::ops::Exec::DEFAULT_TIMEOUT_MS,
            Some(value) => value
                .as_u64()
                .ok_or_else(|| bad_request(op, "timeout_ms must be between 1 and 600000"))?,
        };
        if !(1..=600_000).contains(&timeout_ms) {
            return Err(bad_request(op, "timeout_ms must be between 1 and 600000"));
        }
        let max_output = match raw.get("max_output") {
            None | Some(Value::Null) => uniwrt_node::proto::ops::Exec::DEFAULT_MAX_OUTPUT,
            Some(value) => value
                .as_u64()
                .ok_or_else(|| bad_request(op, "max_output must be between 0 and 16777216"))?,
        };
        if max_output > 16 * 1024 * 1024 {
            return Err(bad_request(op, "max_output must be between 0 and 16777216"));
        }
        let request = ExecRequest::new(list)
            .timeout(Duration::from_millis(timeout_ms))
            .max_output(usize::try_from(max_output).unwrap_or(usize::MAX));
        let output = self.run_with_world(world, &request);
        if !within_limit(
            output.stdout.len(),
            output.stderr.len(),
            usize::try_from(max_output).unwrap_or(usize::MAX),
        ) {
            return Err(remote(op, "too_large", "the command's output is too large"));
        }
        let (code, signal) = match &output.status {
            ExitStatus::Code(code) => (i32::try_from(*code).ok(), None),
            ExitStatus::Signal(name) => (None, signal_number(name)),
            ExitStatus::Unknown => (None, None),
        };
        Ok(json!({
            "code": code,
            "signal": signal,
            "stdout": String::from_utf8_lossy(&output.stdout),
            "stderr": String::from_utf8_lossy(&output.stderr),
        }))
    }

    fn run(&self, request: &ExecRequest) -> Result<ExecOutput> {
        if !self.running() {
            return Err(Error::Disconnected {
                what: "exec".to_owned(),
            });
        }
        let mut world = self.shared.world();
        Ok(self.run_with_world(&mut world, request))
    }

    fn run_with_world(&self, world: &mut crate::world::World, request: &ExecRequest) -> ExecOutput {
        {
            let disk = lock(&self.shared.nodes[self.node].disk);
            let tables = render::tables::exec(world, self.node, &disk.tool.files, &request.argv);
            if let Some(output) = tables {
                return output;
            }
        }
        if request.argv == ["reboot"] {
            let mut happenings = Vec::new();
            world.restart(self.node, &mut happenings);
            self.shared.dispatch(world, &happenings);
            return render::commands::ok(Vec::new());
        }
        if self.node == 0 {
            // The world, then the gateway's disk, then the device's, as everywhere.
            let bench = world.bench.as_ref().map(|bench| bench.node);
            let gateway = lock(&self.shared.nodes[0].disk);
            let device = bench.map(|n| lock(&self.shared.nodes[n].disk));
            let device = device.as_ref().map(|disk| &disk.tool.files);
            if let Some(output) = port::exec(world, &gateway.tool.files, device, request) {
                return output;
            }
        }
        let reload = request.argv == ["wifi", "reload"];
        let mut disk = lock(&self.shared.nodes[self.node].disk);
        let output =
            render::commands::exec(&world.nodes[self.node], request, &mut disk, world.now_ms());
        crate::fleet::follow_bounces(world, self.node, &mut disk);
        if reload && let Some((wireless, network)) = disk.configured() {
            crate::world::apply_config(
                &mut world.nodes[self.node],
                wireless.as_deref(),
                network.as_deref(),
            );
        }
        output
    }

    /// An upload: only to `/tmp` (the DNS blocklist's files, D-133).
    fn write(&self, path: &str, data: &[u8]) -> Result<()> {
        if !self.running() {
            return Err(Error::Disconnected {
                what: "upload".to_owned(),
            });
        }
        if !render::tmp::under_tmp(path) {
            return Err(remote(
                "upload",
                "unsupported",
                "a simulated node takes uploads to /tmp only",
            ));
        }
        let booted_ms = self.shared.world().nodes[self.node].booted_ms;
        let mut disk = lock(&self.shared.nodes[self.node].disk);
        disk.tmp
            .write(booted_ms, path, data.to_vec())
            .map_err(|msg| remote("upload", "failed", &msg))
    }

    /// What the node has for the toolkit's optional tools: `ethtool-full`, tcpdump, and its ports with
    /// whether each has a link (the WAN port of the gateway and of a wired access point, and
    /// ports with a wired client).
    fn kit(&self) -> diag::Kit {
        let world = self.shared.world();
        let node = &world.nodes[self.node];
        let disk = lock(&self.shared.nodes[self.node].disk);
        let wired = |port: &str| {
            world
                .clients
                .iter()
                .any(|client| client.port == Some((self.node, port)) && client.away_until.is_none())
        };
        let mut ports: Vec<(&'static str, bool)> = node
            .model
            .lan_ports
            .iter()
            .map(|port| (*port, wired(port)))
            .collect();
        ports.push((node.model.wan_port, node.gateway || node.wired));
        diag::Kit {
            ethtool: disk.installed.contains("ethtool-full"),
            tcpdump: disk.installed.contains("tcpdump-mini") || disk.installed.contains("tcpdump"),
            iperf3: disk.installed.contains("iperf3") || disk.installed.contains("iperf3-ssl"),
            ports,
            ip: node.ip,
            // A wired uplink runs at gigabit Ethernet's rate, a mesh one at about half its PHY's.
            uplink_mbps: if node.gateway || node.wired { 940 } else { 430 },
        }
    }

    fn running(&self) -> bool {
        matches!(
            &*self.shared.nodes[self.node].state.borrow(),
            LinkState::Up {
                agent: AgentState::Running(_),
                ..
            }
        )
    }
}

fn field<T: DeserializeOwned>(op: &str, args: &RawValue, name: &str) -> Result<T> {
    let args: Value = serde_json::from_str(args.get())
        .map_err(|err| bad_request(op, &format!("arguments: {err}")))?;
    serde_json::from_value(args[name].clone())
        .map_err(|err| bad_request(op, &format!("{name}: {err}")))
}

fn bad_request(op: &str, msg: &str) -> Error {
    Error::Remote {
        op: op.to_owned(),
        code: "bad_request".to_owned(),
        msg: msg.to_owned(),
    }
}

fn remote(op: &str, code: &str, msg: &str) -> Error {
    Error::Remote {
        op: op.to_owned(),
        code: code.to_owned(),
        msg: msg.to_owned(),
    }
}

fn unsupported(op: &str) -> Error {
    Error::Remote {
        op: op.to_owned(),
        code: "unsupported".to_owned(),
        msg: "a simulated node runs no commands".to_owned(),
    }
}

/// Whether a command's output fits the agent's per-stream limit (`node-agent/exec.uc` checks
/// stdout and stderr each against `max_output`, not their sum).
fn within_limit(stdout_len: usize, stderr_len: usize, max_output: usize) -> bool {
    stdout_len <= max_output && stderr_len <= max_output
}

/// The signal number the agent's exec op reports for a signal's name.
fn signal_number(name: &str) -> Option<i32> {
    Some(match name {
        "HUP" => 1,
        "INT" => 2,
        "QUIT" => 3,
        "ABRT" => 6,
        "KILL" => 9,
        "SEGV" => 11,
        "PIPE" => 13,
        "ALRM" => 14,
        "TERM" => 15,
        _ => return None,
    })
}

impl NodeLink for SimLink {
    fn call(
        &self,
        op: &str,
        args: &RawValue,
        timeout: Duration,
    ) -> impl Future<Output = Result<Box<RawValue>>> + Send {
        let delay = {
            let faults = lock(&self.shared.nodes[self.node].faults);
            let op_delay = faults.op_delays.get(op).copied();
            // The `exec` op runs a command too: apply the same command-delay fault as `exec()`.
            let command = (op == "exec")
                .then(|| serde_json::from_str::<uniwrt_node::proto::ops::Exec>(args.get()).ok())
                .flatten()
                .and_then(|request| {
                    let delay = faults
                        .command_delays
                        .iter()
                        .find(|(prefix, _)| request.argv.starts_with(prefix))
                        .map(|(_, delay)| *delay)?;
                    Some((delay, request.argv.first().cloned().unwrap_or_default()))
                });
            match (op_delay, command) {
                (op_delay, Some((command_delay, argv0))) => Some((
                    op_delay.unwrap_or_default() + command_delay,
                    format!("`{argv0}`"),
                )),
                (Some(delay), None) => Some((delay, format!("agent op {op}"))),
                (None, None) => None,
            }
        };
        let op = op.to_owned();
        async move {
            if let Some((delay, what)) = delay
                && self.running()
            {
                if delay >= timeout {
                    tokio::time::sleep(timeout).await;
                    return Err(Error::Timeout {
                        what,
                        after: timeout,
                    });
                }
                tokio::time::sleep(delay).await;
            }
            let answer = self.answer(&op, args).and_then(|answer| {
                serde_json::value::to_raw_value(&answer)
                    .map_err(|err| Error::Protocol(format!("cannot encode the answer: {err}")))
            });
            std::future::ready(answer).await
        }
    }

    fn exec(&self, request: ExecRequest) -> impl Future<Output = Result<ExecOutput>> + Send {
        let delay = lock(&self.shared.nodes[self.node].faults)
            .command_delays
            .iter()
            .find(|(prefix, _)| request.argv.starts_with(prefix))
            .map(|(_, delay)| *delay);
        async move {
            if let Some(delay) = delay
                && self.running()
            {
                if delay >= request.timeout {
                    tokio::time::sleep(request.timeout).await;
                    return Err(Error::Timeout {
                        what: format!("`{}`", request.argv.first().map_or("", String::as_str)),
                        after: request.timeout,
                    });
                }
                tokio::time::sleep(delay).await;
            }
            std::future::ready(self.run(&request)).await
        }
    }

    fn stream(&self, argv: Vec<String>) -> impl Future<Output = Result<ExecStream>> + Send {
        let stream = if self.running() {
            diag::stream(&argv, &self.kit()).ok_or_else(|| unsupported("stream"))
        } else {
            Err(Error::Disconnected {
                what: argv.first().cloned().unwrap_or_default(),
            })
        };
        std::future::ready(stream)
    }

    fn terminal(&self, size: PtySize) -> impl Future<Output = Result<Terminal>> + Send {
        let terminal = if self.running() {
            let world = self.shared.world();
            let node = &world.nodes[self.node];
            let host = terminal::Host {
                name: node.name.clone(),
                version: node.release.version,
                revision: node.release.revision,
                kernel: node.release.kernel,
                arch: node.model.arch,
                target: node.model.target,
            };
            drop(world);
            Ok(terminal::open(host, size))
        } else {
            Err(Error::Disconnected {
                what: "a terminal".to_owned(),
            })
        };
        std::future::ready(terminal)
    }

    fn upload(
        &self,
        path: &str,
        data: Bytes,
        _mode: u32,
    ) -> impl Future<Output = Result<()>> + Send {
        std::future::ready(self.write(path, &data))
    }

    fn events(&self) -> broadcast::Receiver<AgentEvent> {
        self.shared.nodes[self.node].pushes.subscribe()
    }

    fn state(&self) -> watch::Receiver<LinkState> {
        self.shared.nodes[self.node].state.subscribe()
    }
}

#[cfg(test)]
mod tests {
    use super::within_limit;

    #[test]
    fn exec_output_limits_are_per_stream() {
        assert!(
            within_limit(60, 60, 100),
            "sum is over the limit, each stream is not"
        );
        assert!(within_limit(100, 100, 100));
        assert!(!within_limit(101, 0, 100));
        assert!(!within_limit(0, 101, 100));
    }
}
