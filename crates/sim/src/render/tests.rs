//! Every rendered set and push, through the node crate's parsers: what a simulated node reports
//! must read as a real one's does, and agree with the world.

use uniwrt_node::txn::{self, Footprint};

use super::commands::Disk;
use std::sync::Arc;

use serde_json::{Value, value::to_raw_value};
use uniwrt_core::Timestamp;
use uniwrt_model::{
    event::{LeaseChange, NodeEvent, StationChange, SteerAction, SteerTarget},
    facts::{DeviceKind, NodeFacts},
};
use uniwrt_node::{
    AgentEvent,
    events::{self, Push},
    facts,
    proto::ops::{Collected, Set},
};

use super::{collect, log_entries, log_lines, notification};
use crate::{
    SimConfig,
    world::{What, World, radio::Band},
};

const START: Timestamp = Timestamp::from_unix_ms(1_793_245_539_000);

fn world() -> World {
    World::new(&SimConfig::default(), START)
}

fn facts_of(world: &World, node: usize) -> NodeFacts {
    facts_with(world, node, super::config::files(world, node))
}

fn facts_with(
    world: &World,
    node: usize,
    files: std::collections::BTreeMap<String, String>,
) -> NodeFacts {
    let collected: Collected = serde_json::from_value(collect(
        world,
        node,
        &Set::ALL,
        &super::commands::Disk::holding(files),
    ))
    .expect("a collect answer");
    let mut facts = NodeFacts::default();
    let errors = facts::apply(&collected, &mut facts);
    assert!(errors.is_empty(), "node {node}: {errors:?}");
    facts
}

#[test]
fn the_hello_lists_every_op_the_link_answers() {
    let world = world();
    let hello = super::hello(&world, 0);
    let mut ops: Vec<&str> = hello.caps.ops.iter().map(String::as_str).collect();
    assert_eq!(ops, super::OPS, "sorted as the real agent's hello is");
    for op in [
        "ban",
        "bss",
        "btm",
        "collect",
        "exec",
        "leds",
        "log_follow",
        "mtu",
        "ping",
        "read_file",
        "rrm",
        "scan",
        "set_interval",
        "subscribe",
        "tailscale",
        "ubus",
        "unsubscribe",
    ] {
        assert!(ops.contains(&op), "{op} in {ops:?}");
    }
    ops.sort_unstable();
    assert_eq!(ops, super::OPS);
    // The real agent's ops (`node-agent/ops.uc`) are exactly these, in the same sorted order.
    let real = include_str!("../../../../node-agent/ops.uc");
    let body = real
        .split_once("const OPS = {")
        .and_then(|(_, rest)| rest.split_once("};"))
        .map(|(body, _)| body)
        .expect("OPS in node-agent/ops.uc");
    let mut real_ops: Vec<&str> = body
        .split(',')
        .filter_map(|entry| entry.split(':').next())
        .map(str::trim)
        .filter(|key| !key.is_empty() && !key.starts_with("//"))
        .collect();
    real_ops.sort_unstable();
    assert_eq!(real_ops, ops, "sim ops match node-agent/ops.uc");
}

#[test]
fn every_set_of_every_node_parses() {
    let mut world = world();
    for _ in 0..3 {
        for node in 0..world.nodes.len() {
            facts_of(&world, node);
        }
        for _ in 0..600 {
            world.step();
        }
    }
}

#[test]
fn the_facts_agree_with_the_world() {
    let world = world();
    let all: Vec<_> = (0..world.nodes.len())
        .map(|n| facts_of(&world, n))
        .collect();
    let gateway = &all[0];
    assert_eq!(gateway.board.hostname, "gateway");
    assert_eq!(gateway.board.model, "GL.iNet GL-MT6000");
    assert_eq!(all[3].board.release.version, "24.10.8");
    assert!(gateway.system.uptime_s > 86_400 * 12);

    // Every client at home on Wi-Fi is a station of exactly one node.
    let wireless = world
        .clients
        .iter()
        .filter(|client| client.assoc.is_some())
        .count();
    let stations: usize = all
        .iter()
        .map(|facts| {
            facts
                .stations
                .iter()
                .filter(|s| s.iface.ends_with("-ap0"))
                .count()
        })
        .sum();
    assert_eq!(stations, wireless);
    assert!(wireless >= 25, "{wireless} of 30 clients on Wi-Fi");
    // Each node has a mesh link with at least one other.
    for facts in &all {
        assert!(facts.stations.iter().any(|s| s.iface == "phy1-mesh0"));
        assert_eq!(facts.radios.len(), 2);
        assert_eq!(facts.phys.len(), 2);
        assert!(
            facts
                .radios
                .iter()
                .all(|radio| radio.phy.is_some() && radio.noise_dbm.is_some())
        );
        let batman = &facts.batman[0];
        let mut reached: Vec<_> = batman.originators.iter().map(|o| o.mac).collect();
        reached.dedup();
        assert_eq!(reached.len(), 3, "{batman:?}");
    }
    // The gateway leases to every client and access point, and routes to the ISP.
    assert_eq!(gateway.leases.iter().filter(|l| l.ip.is_ipv4()).count(), 33);
    let wan = gateway
        .interfaces
        .iter()
        .find(|i| i.name == "wan")
        .expect("wan");
    assert_eq!(wan.device.as_deref(), Some("eth1.201"));
    assert!(gateway.neighbors.len() > 20);
    assert!(
        gateway
            .devices
            .iter()
            .any(|d| d.name == "br-lan" && d.counters.rx_bytes > 0)
    );
    let kind = |name: &str| {
        gateway
            .devices
            .iter()
            .find(|d| d.name == name)
            .map(|d| d.kind)
    };
    assert_eq!(kind("lan1"), Some(DeviceKind::Ethernet));
    assert_eq!(kind("eth1.201"), Some(DeviceKind::Vlan));
    assert_eq!(kind("br-lan"), Some(DeviceKind::Bridge));
    assert_eq!(kind("phy1-mesh0"), Some(DeviceKind::Wireless));
    assert_eq!(kind("lo"), Some(DeviceKind::Loopback));
    // An access point reaches the gateway as its batman gateway.
    assert_eq!(all[2].batman[0].gateways.len(), 1);
    assert_eq!(all[1].leases, []);
}

#[test]
fn disabled_radios_have_no_clients_stations_mesh_devices_or_hardifs() {
    let mut world = world();
    let node = 1;
    assert!(
        world
            .stations(node)
            .any(|(_, assoc)| assoc.band == Band::G5),
        "the node starts with 5 GHz clients"
    );
    world.nodes[node].radios[1].disabled = true;
    let facts = facts_of(&world, node);
    let five = facts.radios.iter().find(|r| r.name == "radio1").unwrap();
    assert!(five.disabled && !five.up);
    assert!(
        facts
            .stations
            .iter()
            .all(|s| s.iface != "phy1-ap0" && s.iface != "phy1-mesh0"),
        "{:?}",
        facts.stations
    );
    assert!(
        facts
            .devices
            .iter()
            .all(|d| d.name != "phy1-ap0" && d.name != "phy1-mesh0"),
        "{:?}",
        facts.devices.iter().map(|d| &d.name).collect::<Vec<_>>()
    );
    assert!(
        facts.interfaces.iter().all(|i| i.name != "batmesh"),
        "{:?}",
        facts.interfaces.iter().map(|i| &i.name).collect::<Vec<_>>()
    );
    let mesh = &facts.batman[0];
    assert!(
        mesh.hard_ifs.iter().all(|h| h.name != "phy1-mesh0"),
        "{:?}",
        mesh.hard_ifs
    );
    assert!(
        mesh.neighbors.iter().all(|n| n.hard_if != "phy1-mesh0"),
        "{:?}",
        mesh.neighbors
    );

    // Re-enabling the radio brings its AP, mesh point, devices, hard interface and peers back.
    world.nodes[node].radios[1].disabled = false;
    let facts = facts_of(&world, node);
    assert!(
        facts
            .radios
            .iter()
            .any(|r| r.name == "radio1" && !r.disabled && r.up)
    );
    assert!(facts.devices.iter().any(|d| d.name == "phy1-ap0"));
    assert!(facts.devices.iter().any(|d| d.name == "phy1-mesh0"));
    assert!(facts.interfaces.iter().any(|i| i.name == "batmesh"));
    assert!(
        facts.batman[0]
            .hard_ifs
            .iter()
            .any(|h| h.name == "phy1-mesh0")
    );
    assert!(facts.stations.iter().any(|s| s.iface == "phy1-mesh0"));
}

#[test]
fn off_air_nodes_report_no_mesh_peers_and_widths_must_match() {
    let mut base = world();
    let gateway = facts_of(&base, 0);
    assert!(
        gateway
            .stations
            .iter()
            .any(|station| station.iface == "phy1-mesh0"),
        "{:?}",
        gateway.stations
    );
    let mut out = Vec::new();
    assert!(base.restart(0, &mut out));
    assert!(!base.nodes[0].on_air());
    let down = facts_of(&base, 0);
    assert!(
        down.stations
            .iter()
            .all(|station| station.iface != "phy1-mesh0"),
        "{:?}",
        down.stations
    );

    let mut changed = world();
    let other = 2;
    let mesh_mac = changed.nodes[other].mesh_mac();
    changed.nodes[other].radios[1].width_mhz = 40;
    let narrow = facts_of(&changed, 0);
    assert!(
        narrow
            .stations
            .iter()
            .filter(|station| station.iface == "phy1-mesh0")
            .all(|station| station.mac != mesh_mac),
        "{:?}",
        narrow.stations
    );
}

#[test]
fn different_mesh_ids_form_no_links_peers_or_originators() {
    let mut world = world();
    let other = 2;
    world.nodes[other].mesh_id = Some("other-mesh".to_owned());
    let mac = world.nodes[other].mesh_mac();
    let facts = facts_of(&world, other);
    assert!(
        facts.stations.iter().all(|s| s.iface != "phy1-mesh0"),
        "{:?}",
        facts.stations
    );
    let mesh = &facts.batman[0];
    assert!(mesh.neighbors.is_empty(), "{:?}", mesh.neighbors);
    assert!(mesh.originators.is_empty(), "{:?}", mesh.originators);
    let gateway = facts_of(&world, 0);
    let bat = &gateway.batman[0];
    assert!(
        bat.neighbors.iter().all(|n| n.mac != mac),
        "{:?}",
        bat.neighbors
    );
    assert!(
        bat.originators.iter().all(|o| o.mac != mac),
        "{:?}",
        bat.originators
    );
    assert!(
        gateway
            .stations
            .iter()
            .filter(|s| s.iface == "phy1-mesh0")
            .all(|s| s.mac != mac)
    );

    world.nodes[other].mesh_id = world.nodes[0].mesh_id.clone();
    let facts = facts_of(&world, other);
    assert_ne!(
        facts.batman[0].neighbors.len(),
        0,
        "same mesh_id forms links again"
    );
    assert!(facts.stations.iter().any(|s| s.iface == "phy1-mesh0"));
}

#[test]
fn without_bat0_there_are_no_batman_facts_interfaces_or_devices() {
    let mut world = world();
    let node = 1;
    world.nodes[node].bat0 = false;
    let facts = facts_of(&world, node);
    assert!(facts.batman.is_empty(), "{:?}", facts.batman);
    for name in ["bat0", "batmesh", "batwired"] {
        assert!(
            facts.interfaces.iter().all(|i| i.name != name),
            "{name} in {:?}",
            facts.interfaces.iter().map(|i| &i.name).collect::<Vec<_>>()
        );
    }
    assert!(facts.devices.iter().all(|d| d.name != "bat0"));
    assert!(
        facts
            .devices
            .iter()
            .all(|d| d.master.as_deref() != Some("bat0")),
        "{:?}",
        facts
            .devices
            .iter()
            .filter(|d| d.master.is_some())
            .map(|d| (&d.name, &d.master))
            .collect::<Vec<_>>()
    );

    world.nodes[node].bat0 = true;
    let facts = facts_of(&world, node);
    assert_eq!(facts.batman.len(), 1);
    assert!(facts.interfaces.iter().any(|i| i.name == "bat0"));
    assert!(facts.devices.iter().any(|d| d.name == "bat0"));
    assert!(
        facts
            .devices
            .iter()
            .any(|d| d.name == "phy1-mesh0" && d.master.as_deref() == Some("bat0"))
    );
}

#[test]
fn a_160_mhz_radio_reports_its_block_center() {
    let mut world = world();
    world.nodes[1].radios[1].channel = 36;
    world.nodes[1].radios[1].width_mhz = 160;
    let facts = facts_of(&world, 1);
    let five = facts.radios.iter().find(|r| r.name == "radio1").unwrap();
    assert_eq!(five.center_frequency_mhz, Some(5250));
}

#[test]
fn the_far_access_point_routes_through_a_nearer_one() {
    let world = world();
    let garden = facts_of(&world, 3);
    let gateway_mac = world.nodes[0].mesh_mac();
    let best = garden.batman[0]
        .originators
        .iter()
        .find(|o| o.mac == gateway_mac && o.best)
        .expect("a best route to the gateway");
    assert_ne!(best.next_hop, gateway_mac, "{best:?}");
}

#[test]
fn notifications_and_logs_parse() {
    let mut world = world();
    for node in &mut world.nodes {
        node.steers = true;
    }
    let (mut stations, mut leases, mut steers) = (0, 0, 0);
    for second in 0..1800 {
        if second % 300 == 299 {
            // The controller asks every 802.11v client to move anywhere it can.
            let everywhere: Vec<_> = (0..world.nodes.len())
                .flat_map(|n| Band::BOTH.map(|b| world.nodes[n].bssid(b)))
                .collect();
            let asked: Vec<_> = world
                .clients
                .iter()
                .filter(|c| c.spec.sae)
                .filter_map(|c| Some((c.assoc.as_ref()?.node, c.mac)))
                .collect();
            for (node, mac) in asked {
                world.transition(node, mac, &everywhere).unwrap();
            }
        }
        for happening in world.step() {
            let Some((_, topic, data)) = notification(&world, &happening) else {
                assert!(matches!(happening.what, What::Down | What::Up));
                continue;
            };
            let event = AgentEvent::Event {
                topic,
                ts: Some(happening.at),
                data: raw(&data),
            };
            match events::parse(&event).expect("a push") {
                Some(Push::Event(NodeEvent::Station(station))) => {
                    stations += 1;
                    if station.change == StationChange::AssocRequest {
                        assert!(station.signal_dbm.is_some() && station.freq_mhz.is_some());
                    }
                }
                Some(Push::Event(NodeEvent::Lease(lease))) => {
                    assert_eq!(lease.change, LeaseChange::Acked);
                    leases += 1;
                }
                Some(Push::Event(NodeEvent::Steer(steer))) => {
                    assert_eq!(steer.action, SteerAction::TransitionAccepted);
                    assert!(steer.mac.is_some());
                    assert!(matches!(steer.target, Some(SteerTarget::Bssid { .. })));
                    steers += 1;
                }
                other => panic!("unexpected {other:?}"),
            }
        }
    }
    assert!(
        stations > 20 && leases > 2 && steers > 0,
        "{stations} station, {leases} lease and {steers} steering events"
    );

    let records: Vec<_> = world.nodes[0].logd.records.iter().collect();
    assert!(records.len() > 20);
    for batch in [log_entries(&records, 0), log_lines(&records)] {
        let event = AgentEvent::Event {
            topic: "log".to_owned(),
            ts: None,
            data: raw(&batch),
        };
        let Some(Push::Log { entries, dropped }) = events::parse(&event).expect("a log batch")
        else {
            panic!("not a log batch");
        };
        assert_eq!((entries.len(), dropped), (records.len(), 0));
        assert!(
            entries
                .iter()
                .any(|e| e.program.as_deref() == Some("dnsmasq-dhcp"))
        );
    }
}

fn raw(value: &Value) -> Arc<serde_json::value::RawValue> {
    to_raw_value(value).unwrap().into()
}

#[test]
fn adoption_s_commands_answer_as_on_openwrt() {
    let world = world();
    let run = |node: usize, argv: &[&str], disk: &mut Disk| {
        let request = uniwrt_node::ExecRequest::new(argv.iter().copied());
        super::commands::exec(&world.nodes[node], &request, disk, world.now_ms())
    };
    let mut keys = Disk::default();
    let release = run(0, &["cat", "/etc/openwrt_release"], &mut keys);
    let release = String::from_utf8(release.stdout).unwrap();
    assert!(release.starts_with("DISTRIB_ID='OpenWrt'\nDISTRIB_RELEASE='"));

    let install = [
        "sh",
        "-c",
        "f=/etc/dropbear/authorized_keys …",
        "sh",
        "ssh-ed25519 AAAA uniwrt",
    ];
    assert_eq!(run(0, &install, &mut keys).stdout, b"added\n");
    assert_eq!(run(0, &install, &mut keys).stdout, b"present\n");
    assert_eq!(keys.authorized_keys, ["ssh-ed25519 AAAA uniwrt"]);

    // Each node reads its own package manager's database, and only that one.
    let opkg = [
        "grep",
        "-E",
        "^(Package|Version|Status):",
        "/usr/lib/opkg/status",
    ];
    let apk = ["grep", "-E", "^[PV]:", "/lib/apk/db/installed"];
    let opkg_based: Vec<bool> = (world.nodes.iter())
        .map(|node| node.release.package_manager == "opkg")
        .collect();
    for (node, opkg_based) in opkg_based.into_iter().enumerate() {
        let (theirs, other) = if opkg_based {
            (&opkg, &apk)
        } else {
            (&apk, &opkg)
        };
        let output = run(node, theirs, &mut keys);
        assert!(output.status.success());
        assert!(
            String::from_utf8(output.stdout)
                .unwrap()
                .contains("dropbear")
        );
        assert!(!run(node, other, &mut keys).status.success());
    }

    let backup = run(0, &["sysupgrade", "-b", "-"], &mut keys);
    assert!(backup.stdout.starts_with(&[0x1f, 0x8b]));
    let missing = run(0, &["reboot"], &mut keys);
    assert_eq!(missing.status, uniwrt_node::ExitStatus::Code(127));
}

#[test]
fn configured_reports_the_files_once_until_either_changes() {
    let mut files = std::collections::BTreeMap::new();
    files.insert("wireless".to_owned(), "wireless-a".to_owned());
    files.insert("network".to_owned(), "network-a".to_owned());
    let mut disk = Disk::holding(files);
    let expected = |wireless: Option<&str>, network: Option<&str>| {
        Some((wireless.map(str::to_owned), network.map(str::to_owned)))
    };
    assert_eq!(
        disk.configured(),
        expected(Some("wireless-a"), Some("network-a"))
    );
    assert_eq!(disk.configured(), None);
    disk.tool
        .files
        .insert("wireless".to_owned(), "wireless-b".to_owned());
    assert_eq!(
        disk.configured(),
        expected(Some("wireless-b"), Some("network-a"))
    );
    assert_eq!(disk.configured(), None);
    disk.tool.files.remove("network");
    assert_eq!(disk.configured(), expected(Some("wireless-b"), None));
    assert_eq!(disk.configured(), None);
}

#[test]
fn management_installs_and_removes_the_transaction_tool() {
    let world = world();
    let mut disk = Disk::default();
    let mut run = |command: &uniwrt_node::ExecRequest| {
        super::commands::exec(&world.nodes[1], command, &mut disk, world.now_ms())
    };
    let status = txn::status();
    assert_eq!(status.parse(run(&status.request)).unwrap(), None);
    let install = Footprint::get().install();
    install.parse(run(&install.request)).unwrap();
    let installed = status.parse(run(&status.request)).unwrap().unwrap();
    assert_eq!(installed.version, Footprint::get().version());
    assert_eq!(installed.open, None);
    let uninstall = txn::uninstall();
    uninstall.parse(run(&uninstall.request)).unwrap();
    assert_eq!(status.parse(run(&status.request)).unwrap(), None);
}

#[test]
fn every_configured_ap_has_station_and_client_keys() {
    let world = world();
    let node = (1..world.nodes.len())
        .find(|&node| {
            world
                .stations(node)
                .any(|(_, assoc)| assoc.band == Band::G2)
        })
        .expect("an access point with 2.4 GHz clients");
    let mut files = super::config::files(&world, node);
    let wireless = files.get("wireless").cloned().unwrap();
    files.insert(
        "wireless".to_owned(),
        format!(
            "{wireless}\nconfig wifi-iface 'guest_2g'\n\toption device 'radio0'\n\
             \toption network 'lan'\n\toption mode 'ap'\n\toption ssid 'Guest'\n"
        ),
    );
    let raw = collect(&world, node, &[Set::Stations], &Disk::holding(files));
    let stations = raw["sets"]["stations"]["stations"].as_object().unwrap();
    let clients = raw["sets"]["stations"]["clients"].as_object().unwrap();
    for ifname in ["phy0-ap0", "phy0-ap1"] {
        assert!(stations.contains_key(ifname), "{ifname}: {stations:?}");
        assert!(clients.contains_key(ifname), "{ifname}: {clients:?}");
    }
    assert_ne!(stations["phy0-ap0"].as_array().unwrap().len(), 0);
    assert_eq!(stations["phy0-ap1"].as_array().unwrap().len(), 0);
    assert_ne!(clients["phy0-ap0"].as_object().unwrap().len(), 0);
    assert_eq!(clients["phy0-ap1"].as_object().unwrap().len(), 0);
}

#[test]
fn anonymous_wifi_iface_sections_are_kept_and_no_demo_wlan_is_fabricated() {
    use uniwrt_model::facts::WifiIfaceMode;

    let world = world();
    let mut files = super::config::files(&world, 1);
    files.insert(
        "wireless".to_owned(),
        "config wifi-device 'radio0'\n\toption band '2g'\n\toption channel '6'\n\
         config wifi-device 'radio1'\n\toption band '5g'\n\toption channel '36'\n\
         config wifi-iface\n\toption device 'radio0'\n\toption mode 'ap'\n\
         \toption ssid 'Anonymous'\n"
            .to_owned(),
    );
    let facts = facts_with(&world, 1, files.clone());
    let ap = facts
        .radios
        .iter()
        .flat_map(|radio| &radio.ifaces)
        .find(|iface| iface.mode == WifiIfaceMode::Ap)
        .expect("the anonymous AP");
    assert_eq!(ap.ssid.as_deref(), Some("Anonymous"));
    assert_eq!(ap.section.as_deref(), Some("wifi_iface_0"));

    // A wireless file with a mesh but no AP section has no APs, not the demo WLAN.
    files.insert(
        "wireless".to_owned(),
        "config wifi-iface\n\toption device 'radio1'\n\toption mode 'mesh'\n\
         \toption mesh_id 'only-mesh'\n"
            .to_owned(),
    );
    let facts = facts_with(&world, 1, files.clone());
    assert!(
        !facts
            .radios
            .iter()
            .flat_map(|radio| &radio.ifaces)
            .any(|iface| iface.mode == WifiIfaceMode::Ap),
        "{:?}",
        facts.radios
    );

    // Only a wireless file without any wifi-iface section falls back to the demo WLAN.
    files.insert(
        "wireless".to_owned(),
        "config wifi-device 'radio0'\n\toption band '2g'\n\toption channel '6'\n".to_owned(),
    );
    let facts = facts_with(&world, 1, files);
    assert!(
        facts
            .radios
            .iter()
            .flat_map(|radio| &radio.ifaces)
            .any(|iface| iface.mode == WifiIfaceMode::Ap
                && iface.ssid.as_deref() == Some(super::wifi::SSID))
    );
}
