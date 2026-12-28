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
    proto::ops::{Collect, Scan},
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

async fn facts_of(fleet: &SimFleet, node: usize) -> NodeFacts {
    facts(&fleet.link(node).unwrap()).await
}
