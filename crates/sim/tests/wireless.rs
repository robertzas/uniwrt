//! Applied wireless and network configuration reaches the simulated nodes' radios, mesh,
//! batman-adv facts, scans and topology; `wifi reload` refreshes the radios from the applied
//! `wireless`.

#![allow(clippy::unwrap_used)]

use std::time::Duration;

use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use uniwrt_core::{NodeId, SystemClock};
use uniwrt_model::{
    facts::{BatmanAlgorithm, GatewayMode, NodeFacts, WifiIfaceMode},
    status::NodeState,
    wifi::{Band, ChannelWidth},
};
use uniwrt_node::{
    ExecRequest, NodeLink as _, facts,
    proto::ops::{Ban, BanEntry, Collect, Scan, Set},
    txn::{self, Footprint, TxnId},
};
use uniwrt_sim::{SimConfig, SimFleet, SimLink};
use uniwrt_topo::{Medium, Member};

const WAIT: Duration = Duration::from_secs(5);

const WIRELESS: &str = "
config wifi-device 'radio0'
	option type 'mac80211'
	option path 'platform/soc/18000000.wifi'
	option band '2g'
	option channel '11'
	option htmode 'HT40'
	option txpower '12'
config wifi-device 'radio1'
	option type 'mac80211'
	option path 'platform/soc/18000000.wifi+1'
	option band '5g'
	option channel '149'
	option htmode 'HE80'
	option disabled '1'
config wifi-iface 'uw_home_2g'
	option device 'radio0'
	option network 'lan'
	option mode 'ap'
	option ssid 'uniwrt-demo'
config wifi-iface 'uw_mesh'
	option device 'radio0'
	option network 'uw_mesh'
	option mode 'mesh'
	option mesh_id 'new-mesh'
";

async fn run<T: DeserializeOwned>(link: &SimLink, command: &txn::Command<T>) -> T {
    let output = link.exec(command.request.clone()).await.unwrap();
    command.parse(output).unwrap()
}

async fn read_config(link: &SimLink, package: &str) -> String {
    let args = serde_json::value::to_raw_value(&json!({
        "path": format!("/etc/config/{package}")
    }))
    .unwrap();
    let answer = link.call("read_file", args.as_ref(), WAIT).await.unwrap();
    let value: Value = serde_json::from_str(answer.get()).unwrap();
    value["data"].as_str().unwrap().to_owned()
}

async fn apply(link: &SimLink, id: &str, files: &[(&str, &str)]) {
    let _ = run(link, &Footprint::get().install()).await;
    let id = TxnId::new(id).unwrap();
    run(link, &txn::stage(&id, []).unwrap()).await;
    for (package, text) in files {
        run(link, &txn::put(&id, package, (*text).to_owned()).unwrap()).await;
    }
    run(link, &txn::check(&id)).await;
    run(link, &txn::apply(&id, Duration::from_secs(120))).await;
    run(link, &txn::confirm(&id)).await;
}

async fn facts(link: &SimLink) -> NodeFacts {
    let collected = link.request(&Collect::all(), WAIT).await.unwrap();
    let mut found = NodeFacts::default();
    let errors = facts::apply(&collected, &mut found);
    assert!(errors.is_empty(), "{errors:?}");
    found
}

fn patched_network(network: &str) -> String {
    network
        .replace(
            "option routing_algo 'BATMAN_IV'",
            "option routing_algo 'BATMAN_V'",
        )
        .replace("option gw_mode 'client'", "option gw_mode 'off'")
}

fn mesh_band(fleet: &SimFleet, facts: &[NodeFacts]) -> Vec<Option<Band>> {
    let nodes = fleet.nodes();
    let members: Vec<_> = nodes
        .iter()
        .zip(facts)
        .enumerate()
        .map(|(index, (node, facts))| Member {
            id: NodeId::new(i64::try_from(index).expect("a small index") + 1),
            role: node.role,
            mac: node.mac,
            state: NodeState::Online,
            facts: Some(facts),
        })
        .collect();
    uniwrt_topo::build(&members, None)
        .edges
        .into_iter()
        .filter(|edge| edge.medium == Medium::Mesh)
        .map(|edge| edge.band)
        .collect()
}

#[tokio::test(start_paused = true)]
async fn every_access_point_on_a_radio_has_interfaces_stations_and_bans() {
    let fleet = SimFleet::spawn(
        &SimConfig {
            reboot_every: None,
            ..SimConfig::default()
        },
        &SystemClock,
    );
    let link = fleet.link(1).unwrap();
    let wireless = read_config(&link, "wireless").await;
    let with_guest = format!(
        "{wireless}\nconfig wifi-iface 'guest_2g'\n\toption device 'radio0'\n\
         \toption network 'lan'\n\toption mode 'ap'\n\toption ssid 'Guest'\n"
    );
    apply(&link, "guest-2g", &[("wireless", &with_guest)]).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let facts = facts_of(&fleet, 1).await;
    let radio0 = facts
        .radios
        .iter()
        .find(|radio| radio.name == "radio0")
        .unwrap();
    assert!(
        radio0
            .ifaces
            .iter()
            .any(|iface| iface.name.as_deref() == Some("phy0-ap1")
                && iface.ssid.as_deref() == Some("Guest")),
        "{:?}",
        radio0.ifaces
    );
    assert!(facts.devices.iter().any(|device| device.name == "phy0-ap1"));
    let collected = link
        .request(
            &Collect {
                sets: vec![Set::Stations],
            },
            WAIT,
        )
        .await
        .unwrap();
    let raw: Value = serde_json::from_str(collected.sets[&Set::Stations].get()).unwrap();
    assert!(raw["stations"].get("phy0-ap1").is_some(), "{raw}");
    assert!(raw["clients"].get("phy0-ap1").is_some(), "{raw}");
    let ban = Ban {
        bans: vec![BanEntry {
            addr: "02:00:00:00:00:01".to_owned(),
            ms: 0,
            kick: false,
        }],
    };
    let answer = link.request(&ban, WAIT).await.unwrap();
    assert!(
        answer.bsses.iter().any(|ifname| ifname == "phy0-ap1"),
        "{answer:?}"
    );
    assert!(
        answer.bsses.iter().any(|ifname| ifname == "phy0-ap0"),
        "{answer:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn applied_wireless_and_batman_config_reach_facts_scans_and_topology() {
    let fleet = SimFleet::spawn(
        &SimConfig {
            reboot_every: None,
            ..SimConfig::default()
        },
        &SystemClock,
    );
    // Apply the same new wireless and network configuration to the access points.
    for node in 1..4 {
        let link = fleet.link(node).unwrap();
        let network = patched_network(&read_config(&link, "network").await);
        apply(
            &link,
            &format!("cfg{node}"),
            &[("wireless", WIRELESS), ("network", &network)],
        )
        .await;
    }
    // The per-step sync picks up the changed files.
    tokio::time::sleep(Duration::from_secs(2)).await;

    let ap = facts_of(&fleet, 1).await;
    let g2 = ap.radios.iter().find(|r| r.name == "radio0").unwrap();
    assert_eq!(g2.band, Band::G2);
    assert_eq!(g2.channel, Some(11));
    assert_eq!(g2.width, Some(ChannelWidth::Mhz40));
    assert_eq!(g2.tx_power_dbm, Some(12));
    assert!(!g2.disabled && g2.up);
    assert!(g2.ifaces.iter().any(|iface| {
        iface.mode == WifiIfaceMode::Mesh
            && iface.section.as_deref() == Some("uw_mesh")
            && iface.name.as_deref() == Some("phy0-mesh0")
            && iface.mesh_id.as_deref() == Some("new-mesh")
    }));
    let g5 = ap.radios.iter().find(|r| r.name == "radio1").unwrap();
    assert!(g5.disabled && !g5.up);
    let bat = &ap.batman[0];
    assert_eq!(bat.algorithm, Some(BatmanAlgorithm::BatmanV));
    assert_eq!(bat.gw_mode, Some(GatewayMode::Off));
    assert!(
        bat.hard_ifs
            .iter()
            .any(|hardif| hardif.name == "phy0-mesh0")
    );
    assert!(
        ap.stations
            .iter()
            .any(|station| station.iface == "phy0-mesh0")
    );

    // A scan from the gateway's 2.4 GHz radio hears the APs' mesh with the new ID and width.
    let gateway = fleet.link(0).unwrap();
    let scanned = gateway
        .request(&Scan::new("phy0-ap0", vec![2412, 2462]), WAIT)
        .await
        .unwrap();
    let heard = uniwrt_node::facts::scan::heard(&scanned, Band::G2);
    assert!(
        heard.bsss.iter().any(|bss| {
            bss.mesh_id.as_deref() == Some("new-mesh")
                && bss.channel == 11
                && bss.width == ChannelWidth::Mhz40
        }),
        "{:?}",
        heard.bsss
    );

    let all: Vec<NodeFacts> = {
        let mut all = Vec::new();
        for n in 0..4 {
            all.push(facts_of(&fleet, n).await);
        }
        all
    };
    let bands = mesh_band(&fleet, &all);
    assert!(!bands.is_empty(), "the APs still form a mesh");
    assert!(
        bands.iter().all(|band| *band == Some(Band::G2)),
        "the topology's mesh links moved to 2.4 GHz: {bands:?}"
    );
    assert_eq!(
        all.iter()
            .filter(|facts| facts.board.hostname != "gateway")
            .map(|facts| facts.batman[0].algorithm)
            .collect::<Vec<_>>(),
        [Some(BatmanAlgorithm::BatmanV); 3]
    );

    // A `wifi reload` applies a newly written wireless file to the world's radios at once.
    let link = fleet.link(1).unwrap();
    let reloaded = WIRELESS
        .replace("option channel '11'", "option channel '6'")
        .replace("option htmode 'HT40'", "option htmode 'HE20'");
    apply(&link, "retune", &[("wireless", &reloaded)]).await;
    link.exec(ExecRequest::new(["wifi", "reload"]))
        .await
        .unwrap();
    let refreshed = facts_of(&fleet, 1).await;
    let g2 = refreshed
        .radios
        .iter()
        .find(|r| r.name == "radio0")
        .unwrap();
    assert_eq!((g2.channel, g2.width), (Some(6), Some(ChannelWidth::Mhz20)));
}

#[tokio::test(start_paused = true)]
async fn a_mesh_only_radio_serves_no_clients_or_stations() {
    let fleet = SimFleet::spawn(
        &SimConfig {
            reboot_every: None,
            ..SimConfig::default()
        },
        &SystemClock,
    );
    let link = fleet.link(1).unwrap();
    let wireless = "
config wifi-device 'radio0'
	option type 'mac80211'
	option path 'platform/soc/18000000.wifi'
	option band '2g'
	option channel '11'
	option htmode 'HT40'
config wifi-device 'radio1'
	option type 'mac80211'
	option path 'platform/soc/18000000.wifi+1'
	option band '5g'
	option channel '149'
	option htmode 'HE80'
config wifi-iface 'uw_home_2g'
	option device 'radio0'
	option network 'lan'
	option mode 'ap'
	option ssid 'uniwrt-demo'
config wifi-iface 'uw_mesh'
	option device 'radio1'
	option network 'batmesh'
	option mode 'mesh'
	option mesh_id 'uniwrt-demo-mesh'
";
    let before = facts_of(&fleet, 1).await;
    assert!(
        before
            .stations
            .iter()
            .any(|station| station.iface == "phy1-ap0")
    );
    apply(&link, "mesh-only-radio1", &[("wireless", wireless)]).await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    let facts = facts_of(&fleet, 1).await;
    let five = facts
        .radios
        .iter()
        .find(|radio| radio.name == "radio1")
        .unwrap();
    assert!(!five.disabled && five.up);
    assert!(
        !five
            .ifaces
            .iter()
            .any(|iface| iface.mode == WifiIfaceMode::Ap),
        "{:?}",
        five.ifaces
    );
    assert!(
        five.ifaces
            .iter()
            .any(|iface| iface.mode == WifiIfaceMode::Mesh),
        "{:?}",
        five.ifaces
    );
    assert!(
        facts
            .stations
            .iter()
            .all(|station| station.iface != "phy1-ap0"),
        "{:?}",
        facts.stations
    );
    assert!(
        facts.devices.iter().all(|device| device.name != "phy1-ap0"),
        "{:?}",
        facts.devices
    );
}

#[tokio::test(start_paused = true)]
#[allow(clippy::too_many_lines)]
async fn disabled_radio_has_no_clients_mesh_or_devices_and_reenable_restores() {
    let fleet = SimFleet::spawn(
        &SimConfig {
            reboot_every: None,
            ..SimConfig::default()
        },
        &SystemClock,
    );
    let link = fleet.link(1).unwrap();
    let wireless = read_config(&link, "wireless").await;
    let disabled = wireless.replace(
        "\toption channel '36'\n\toption htmode 'HE80'\n",
        "\toption channel '36'\n\toption htmode 'HE80'\n\toption disabled '1'\n",
    );
    assert_ne!(disabled, wireless, "radio1 is the 5 GHz device");
    let before = facts_of(&fleet, 1).await;
    assert!(
        before
            .stations
            .iter()
            .any(|station| station.iface == "phy1-ap0"),
        "the AP starts with 5 GHz clients"
    );

    apply(&link, "disable-radio1", &[("wireless", &disabled)]).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let facts = facts_of(&fleet, 1).await;
    let five = facts.radios.iter().find(|r| r.name == "radio1").unwrap();
    assert!(five.disabled && !five.up);
    assert!(
        facts
            .stations
            .iter()
            .all(|station| station.iface != "phy1-ap0" && station.iface != "phy1-mesh0"),
        "{:?}",
        facts.stations
    );
    assert!(
        facts
            .devices
            .iter()
            .all(|device| device.name != "phy1-ap0" && device.name != "phy1-mesh0"),
        "{:?}",
        facts
            .devices
            .iter()
            .map(|device| &device.name)
            .collect::<Vec<_>>()
    );
    assert!(
        facts.interfaces.iter().all(|iface| iface.name != "batmesh"),
        "{:?}",
        facts
            .interfaces
            .iter()
            .map(|iface| &iface.name)
            .collect::<Vec<_>>()
    );
    let bat = &facts.batman[0];
    assert!(
        bat.hard_ifs
            .iter()
            .all(|hardif| hardif.name != "phy1-mesh0"),
        "{:?}",
        bat.hard_ifs
    );
    assert!(
        bat.neighbors
            .iter()
            .all(|neighbor| neighbor.hard_if != "phy1-mesh0"),
        "{:?}",
        bat.neighbors
    );
    assert!(
        bat.originators
            .iter()
            .all(|originator| originator.hard_if != "phy1-mesh0"),
        "{:?}",
        bat.originators
    );
    // The gateway hears no mesh peer on the disabled radio either.
    let gateway = facts_of(&fleet, 0).await;
    let mesh_mac = mesh_mac(&fleet, 1);
    assert!(
        gateway
            .stations
            .iter()
            .filter(|station| station.iface == "phy1-mesh0")
            .all(|station| station.mac != mesh_mac)
    );

    apply(&link, "enable-radio1", &[("wireless", &wireless)]).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let facts = facts_of(&fleet, 1).await;
    assert!(
        facts
            .radios
            .iter()
            .any(|radio| radio.name == "radio1" && !radio.disabled && radio.up)
    );
    assert!(facts.devices.iter().any(|device| device.name == "phy1-ap0"));
    assert!(
        facts
            .devices
            .iter()
            .any(|device| device.name == "phy1-mesh0")
    );
    assert!(facts.interfaces.iter().any(|iface| iface.name == "batmesh"));
    assert!(
        facts.batman[0]
            .hard_ifs
            .iter()
            .any(|hardif| hardif.name == "phy1-mesh0")
    );
    assert!(
        facts
            .stations
            .iter()
            .any(|station| station.iface == "phy1-mesh0")
    );
}

fn mesh_edges(fleet: &SimFleet, facts: &[NodeFacts]) -> Vec<(String, String)> {
    let nodes = fleet.nodes();
    let members: Vec<_> = nodes
        .iter()
        .zip(facts)
        .enumerate()
        .map(|(index, (node, facts))| Member {
            id: NodeId::new(i64::try_from(index).expect("a small index") + 1),
            role: node.role,
            mac: node.mac,
            state: NodeState::Online,
            facts: Some(facts),
        })
        .collect();
    uniwrt_topo::build(&members, None)
        .edges
        .into_iter()
        .filter(|edge| edge.medium == Medium::Mesh)
        .map(|edge| (edge.a, edge.b))
        .collect()
}

#[tokio::test(start_paused = true)]
async fn different_mesh_ids_form_no_links_peers_or_topology_edges() {
    let fleet = SimFleet::spawn(
        &SimConfig {
            reboot_every: None,
            ..SimConfig::default()
        },
        &SystemClock,
    );
    for node in 0..4 {
        let link = fleet.link(node).unwrap();
        let wireless = read_config(&link, "wireless").await;
        let mesh_id = if node < 2 { "group-a" } else { "group-b" };
        let wireless = wireless.replace(
            "option mesh_id 'uniwrt-demo-mesh'",
            &format!("option mesh_id '{mesh_id}'"),
        );
        apply(
            &link,
            &format!("mesh-id-{node}"),
            &[("wireless", &wireless)],
        )
        .await;
    }
    tokio::time::sleep(Duration::from_secs(2)).await;
    let mut all = Vec::new();
    for n in 0..4 {
        all.push(facts_of(&fleet, n).await);
    }
    let edges = mesh_edges(&fleet, &all);
    assert!(!edges.is_empty(), "the same-ID halves still mesh");
    for (a, b) in &edges {
        let left: i64 = a.strip_prefix("node:").unwrap().parse().unwrap();
        let right: i64 = b.strip_prefix("node:").unwrap().parse().unwrap();
        assert_eq!(
            left <= 2,
            right <= 2,
            "a mesh edge crosses the two mesh IDs: {a} -- {b}"
        );
    }
    // Node 1's mesh point (group-a) never sees node 3's (group-b) or node 2's peers.
    let ap = &all[1];
    let cross_ids = [mesh_mac(&fleet, 2), mesh_mac(&fleet, 3)];
    assert!(
        ap.stations
            .iter()
            .all(|station| !cross_ids.contains(&station.mac)),
        "{:?}",
        ap.stations
    );
    assert!(
        ap.batman[0]
            .neighbors
            .iter()
            .all(|neighbor| !cross_ids.contains(&neighbor.mac)),
        "{:?}",
        ap.batman[0].neighbors
    );
}

#[tokio::test(start_paused = true)]
async fn removing_bat0_hides_batman_interfaces_and_devices_and_readding_restores() {
    let fleet = SimFleet::spawn(
        &SimConfig {
            reboot_every: None,
            ..SimConfig::default()
        },
        &SystemClock,
    );
    let link = fleet.link(1).unwrap();
    let network = read_config(&link, "network").await;
    let wireless = read_config(&link, "wireless").await;
    let no_bat0 = "\nconfig interface 'loopback'\n\toption device 'lo'\n\toption proto 'static'\n\
         \tlist ipaddr '127.0.0.1/8'\n\
         \nconfig interface 'lan'\n\toption device 'br-lan'\n\toption proto 'dhcp'\n";
    let no_mesh = wireless
        .split("\nconfig wifi-iface 'mesh_radio1'")
        .next()
        .unwrap()
        .to_owned()
        + "\n";
    apply(
        &link,
        "no-bat0",
        &[("network", no_bat0), ("wireless", &no_mesh)],
    )
    .await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let facts = facts_of(&fleet, 1).await;
    assert!(facts.batman.is_empty(), "{:?}", facts.batman);
    for name in ["bat0", "batmesh", "batwired"] {
        assert!(
            facts.interfaces.iter().all(|iface| iface.name != name),
            "{name} in {:?}",
            facts
                .interfaces
                .iter()
                .map(|iface| &iface.name)
                .collect::<Vec<_>>()
        );
    }
    assert!(facts.devices.iter().all(|device| device.name != "bat0"));
    assert!(
        facts
            .devices
            .iter()
            .all(|device| device.master.as_deref() != Some("bat0")),
        "{:?}",
        facts
            .devices
            .iter()
            .filter(|device| device.master.is_some())
            .map(|device| (&device.name, &device.master))
            .collect::<Vec<_>>()
    );
    assert!(
        facts
            .devices
            .iter()
            .all(|device| device.name != "phy1-mesh0")
    );

    apply(
        &link,
        "with-bat0",
        &[("network", &network), ("wireless", &wireless)],
    )
    .await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let facts = facts_of(&fleet, 1).await;
    assert_eq!(facts.batman.len(), 1);
    assert!(facts.interfaces.iter().any(|iface| iface.name == "bat0"));
    assert!(facts.interfaces.iter().any(|iface| iface.name == "batmesh"));
    assert!(facts.devices.iter().any(|device| device.name == "bat0"));
    assert!(
        facts
            .devices
            .iter()
            .any(|device| device.name == "phy1-mesh0" && device.master.as_deref() == Some("bat0"))
    );
    assert!(
        facts
            .stations
            .iter()
            .any(|station| station.iface == "phy1-mesh0")
    );
}

fn mesh_mac(fleet: &SimFleet, node: usize) -> uniwrt_core::MacAddr {
    let mut octets = fleet.nodes()[node].mac.octets();
    octets[5] = octets[5].wrapping_add(4);
    uniwrt_core::MacAddr::new(octets)
}

async fn facts_of(fleet: &SimFleet, node: usize) -> NodeFacts {
    facts(&fleet.link(node).unwrap()).await
}
