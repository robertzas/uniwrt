//! Gathering over the small site of `build::tests`: nodes 1 and 2 with a 5 GHz radio on 36 at
//! 80 MHz carrying an AP and the mesh, node 2 peered with node 1, node 1's scan.

use uniwrt_core::NodeId;
use uniwrt_model::{
    facts::{NodeFacts, StationFacts, WifiIfaceMode},
    node::NodeMode,
    rf::DfsPolicy,
    site::{
        SiteConfig,
        gateway::BackupProto,
        lines::{ApLine, Uplink, UplinkSecurity},
        mesh,
        node::{ManagedPackage, NodeConfig, RadioOverride},
        wireless::{Channel, TxPower},
    },
    wifi::{Band, ChannelWidth},
};

use super::{Gathered, Sources, gather};
use crate::{
    build::tests::{built, channel, facts, iface, radio, scan},
    plan::{Reason, nightly::movable, plan},
};

const ONE: NodeId = NodeId::new(1);
const TWO: NodeId = NodeId::new(2);

fn site(managed: &[NodeId]) -> SiteConfig {
    let mut site = SiteConfig::defaults(None);
    site.mesh.enabled = true;
    site.nodes = managed
        .iter()
        .map(|node| {
            let mut config = NodeConfig::new(*node);
            config.managed.insert(ManagedPackage::Wireless);
            config
        })
        .collect();
    site
}

fn band_channel(site: &mut SiteConfig, band: Band, channel: Channel) {
    if let Some(policy) = site.radio.bands.iter_mut().find(|p| p.band == band) {
        policy.channel = channel;
    }
}

fn run(site: &SiteConfig, nodes: &[(NodeFacts, NodeMode)]) -> Gathered {
    let nodes: Vec<(NodeId, &NodeFacts, NodeMode)> = nodes
        .iter()
        .zip(1..)
        .map(|((facts, mode), n)| (NodeId::new(n), facts, *mode))
        .collect();
    let report = built();
    let scans = [scan()];
    gather(&Sources {
        nodes: &nodes,
        report: &report,
        scans: &scans,
        site,
        dfs: DfsPolicy::NonWeather,
    })
}

fn managed() -> Vec<(NodeFacts, NodeMode)> {
    vec![(facts(1), NodeMode::Managed), (facts(2), NodeMode::Managed)]
}

/// `n`'s facts with a second 5 GHz radio `radio2` on its own phy reaching `high`.
fn dual_5ghz(n: u8, high: u16) -> NodeFacts {
    let mut facts = facts(n);
    let mut second = radio(n, Band::G5, None);
    second.name = "radio2".to_owned();
    second.phy = Some("phy2".to_owned());
    second.ifaces = vec![iface(WifiIfaceMode::Ap, "phy2-ap0", "02:01:00:00:00:19")];
    facts.radios.push(second);
    let mut phy = facts.phys[0].clone();
    phy.name = "phy2".to_owned();
    phy.bands[0].channels = vec![channel(36, None), channel(high, None)];
    facts.phys.push(phy);
    facts
}

#[test]
fn a_managed_radio_is_pinned_by_its_override_then_its_band() {
    let mut site = site(&[ONE, TWO]);
    band_channel(&mut site, Band::G5, Channel::Fixed(44));
    site.nodes[0].radios.push(RadioOverride {
        radio: "radio1".to_owned(),
        disabled: false,
        channel: None,
        width: Some(ChannelWidth::Mhz40),
        tx_power: Some(TxPower::Dbm(17)),
    });
    let gathered = run(&site, &managed());
    assert_eq!(gathered.dfs, DfsPolicy::NonWeather);
    // The 2.4 GHz radios are disabled.
    assert_eq!(gathered.radios.len(), 2);
    let (one, two) = (&gathered.radios[0], &gathered.radios[1]);
    assert_eq!((one.node, one.band, one.mesh), (ONE, Band::G5, true));
    assert_eq!(one.pin, Some(44));
    assert_eq!(one.pin_width, Some(ChannelWidth::Mhz40));
    assert_eq!(one.tx_power, TxPower::Dbm(17));
    assert_eq!(one.channels.len(), 6);
    assert_eq!(
        one.current.map(|c| (c.channel, c.width)),
        Some((36, ChannelWidth::Mhz80))
    );
    assert!(!one.observed);
    // The band's width doesn't pin (D-111); its power is auto.
    assert_eq!(
        (two.pin, two.pin_width, two.tx_power),
        (Some(44), None, TxPower::Auto)
    );

    // An override's auto channel frees the radio from the band's.
    site.nodes[0].radios[0].channel = Some(Channel::Auto);
    assert_eq!(run(&site, &managed()).radios[0].pin, None);
    band_channel(&mut site, Band::G5, Channel::Auto);
    assert_eq!(run(&site, &managed()).radios[1].pin, None);
}

#[test]
fn a_radio_the_controller_may_not_change_is_pinned_to_what_it_runs() {
    // Node 1 observed; node 2 managed, but the site doesn't manage its Wi-Fi.
    let unmanaged = site(&[]);
    let nodes = vec![(facts(1), NodeMode::Observe), (facts(2), NodeMode::Managed)];
    let gathered = run(&unmanaged, &nodes);
    for radio in &gathered.radios {
        assert!(radio.observed);
        assert_eq!(radio.pin, Some(36));
        assert_eq!(radio.pin_width, Some(ChannelWidth::Mhz80));
        assert_eq!(radio.tx_power, TxPower::Dbm(20));
    }
    assert_eq!(gathered.radios.len(), 2);

    // Down, it neither transmits nor can be changed: left out.
    let mut down = facts(1);
    down.radios[0].up = false;
    let gathered = run(&unmanaged, &[(down, NodeMode::Observe)]);
    assert_eq!(gathered.radios, Vec::new());

    // The same holds for a managed radio: it can't be planned while down.
    let mut three = facts(1);
    for radio in &mut three.radios {
        radio.up = false;
    }
    let managed_site = site(&[ONE]);
    let gathered = run(&managed_site, &[(three, NodeMode::Managed)]);
    assert_eq!(gathered.radios, Vec::new());
}

#[test]
fn a_disabled_override_leaves_a_managed_radio_out() {
    let mut site = site(&[ONE, TWO]);
    site.nodes[1].radios.push(RadioOverride {
        radio: "radio1".to_owned(),
        disabled: true,
        channel: None,
        width: None,
        tx_power: None,
    });
    let gathered = run(&site, &managed());
    assert_eq!(
        gathered.radios.iter().map(|r| r.node).collect::<Vec<_>>(),
        [ONE]
    );
}

#[test]
fn the_radio_beside_the_mesh_is_not_pinned_by_the_band() {
    let mut site = site(&[ONE, TWO]);
    band_channel(&mut site, Band::G5, Channel::Fixed(44));
    let mut tri = facts(1);
    let mut high = radio(1, Band::G5, None);
    high.name = "radio2".to_owned();
    high.ifaces = vec![iface(WifiIfaceMode::Ap, "phy1-ap1", "02:01:00:00:00:09")];
    tri.radios.push(high);
    let gathered = run(&site, &[(tri, NodeMode::Managed)]);
    let pins: Vec<_> = gathered
        .radios
        .iter()
        .map(|r| (r.radio.as_str(), r.mesh, r.pin))
        .collect();
    assert_eq!(pins, [("radio1", true, Some(44)), ("radio2", false, None)]);
}

#[test]
fn clients_leave_out_mesh_peers() {
    let site = site(&[ONE, TWO]);
    let mut two = facts(2);
    let mut client: StationFacts = two.stations[0].clone();
    client.mac = "0a:00:00:00:00:01".parse().unwrap();
    client.iface = "phy1-ap0".to_owned();
    client.peer_link = None;
    let gathered = run(
        &site,
        &[
            (facts(1), NodeMode::Managed),
            (two.clone(), NodeMode::Managed),
        ],
    );
    assert_eq!(gathered.radios[1].clients, 0);
    two.stations.push(client);
    let gathered = run(
        &site,
        &[(facts(1), NodeMode::Managed), (two, NodeMode::Managed)],
    );
    assert_eq!(gathered.radios[1].clients, 1);
}

#[test]
fn links_networks_and_channels_come_from_the_report_and_the_surveys() {
    let gathered = run(&site(&[ONE, TWO]), &managed());
    let link = |from, to| {
        gathered
            .links
            .iter()
            .find(|l| (l.band, l.from, l.to) == (Band::G5, from, to))
            .unwrap()
    };
    assert!(link(TWO, ONE).mesh, "node 2's live peer link to node 1");
    assert!(!link(ONE, TWO).mesh, "node 1 only scanned node 2");

    // Foreign networks and the lookalike, not node 2's own BSSs.
    let mut primaries: Vec<(NodeId, u16, i16)> = gathered
        .heard
        .iter()
        .map(|h| (h.node, h.primary, h.signal_dbm))
        .collect();
    primaries.sort_unstable();
    assert_eq!(primaries, [(ONE, 36, -80), (ONE, 44, -70), (ONE, 149, -88)]);

    let channel = |number| {
        gathered
            .channels
            .iter()
            .find(|c| c.band == Band::G5 && c.channel == number)
            .unwrap()
    };
    // The survey's 30 %, not the radio's live 12.5 %.
    assert_eq!(channel(36).busy_percent, Some(30.0));
    assert_eq!(channel(40).busy_percent, None);
    assert_eq!(
        (channel(52).busy_percent, channel(52).radar_hits),
        (Some(5.0), 1)
    );
}

#[test]
fn an_observed_radio_keeps_what_it_runs_in_the_plan() {
    let nodes = vec![(facts(1), NodeMode::Observe), (facts(2), NodeMode::Managed)];
    let gathered = run(&site(&[TWO]), &nodes);
    let planned = plan(&gathered.inputs());
    let band = &planned.bands[0];
    let one = band.radios.iter().find(|r| r.node == ONE).unwrap();
    assert!(!one.changed);
    assert_eq!(
        one.reasons,
        [Reason::Observed, Reason::MeshGroup { radios: 2 }]
    );
    // Node 2 shares the mesh, so it follows node 1's channel.
    let two = band.radios.iter().find(|r| r.node == TWO).unwrap();
    assert_eq!(
        (two.planned.channel, two.planned.width),
        (36, ChannelWidth::Mhz80)
    );
}

/// A node's facts are untrusted: a channel or width its band hasn't would make the whole plan
/// invalid for every node (threat-model.md, §4).
#[test]
fn channels_and_widths_the_band_hasn_t_are_left_out() {
    let site = site(&[ONE, TWO]);
    let mut hostile = facts(1);
    for band in hostile
        .phys
        .iter_mut()
        .flat_map(|phy| phy.bands.iter_mut())
        .filter(|band| band.band == Band::G5)
    {
        let mut bogus = band.channels[0];
        bogus.number = 999;
        band.channels.push(bogus);
        band.widths.insert(ChannelWidth::Mhz320);
    }
    let gathered = run(
        &site,
        &[(hostile, NodeMode::Managed), (facts(2), NodeMode::Managed)],
    );
    let one = &gathered.radios[0];
    assert_eq!(one.node, ONE);
    assert_eq!(one.channels.len(), 6);
    assert!(one.channels.iter().all(|c| c.number != 999));
    assert!(!one.widths.contains(&ChannelWidth::Mhz320));
}

#[test]
fn a_line_s_wifi_client_keeps_the_channel_its_upstream_sets() {
    // Node 1's second 5 GHz radio, beside the mesh's, carries a line's client (D-169).
    let mut site = site(&[ONE]);
    band_channel(&mut site, Band::G5, Channel::Fixed(44));
    site.wan.lines.push(ApLine {
        id: 1,
        node: ONE,
        vlan: 4093,
        uplink: Uplink::Wifi {
            band: Band::G5,
            ssid: "Neighbour".to_owned(),
            bssid: None,
            security: UplinkSecurity::Open,
            passphrase: None,
        },
        proto: BackupProto::Dhcp,
    });
    let mut tri = facts(1);
    let mut high = radio(1, Band::G5, None);
    high.name = "radio2".to_owned();
    high.ifaces = vec![iface(WifiIfaceMode::Sta, "phy1-sta0", "02:01:00:00:00:09")];
    let runs = (high.channel, high.width);
    tri.radios.push(high);
    let gathered = run(&site, &[(tri, NodeMode::Managed)]);
    let pins: Vec<_> = gathered
        .radios
        .iter()
        .map(|r| (r.radio.as_str(), r.uplink, r.observed, r.pin, r.pin_width))
        .collect();
    assert_eq!(
        pins,
        [
            ("radio1", false, false, Some(44), None),
            ("radio2", true, false, runs.0, runs.1)
        ]
    );
    let planned = plan(&gathered.inputs());
    let client = planned.bands[0]
        .radios
        .iter()
        .find(|r| r.radio == "radio2")
        .unwrap();
    assert_eq!(client.reasons, [Reason::Uplink]);
    assert!(!client.changed);
    // The nightly optimizer and a saved plan leave it out.
    assert!(!movable(client));
}

#[test]
fn the_mesh_radio_follows_the_site_policy_not_stale_mesh_facts() {
    // radio1 still reports a mesh interface, but radio2 reaches a higher channel and is the
    // radio render chooses for the mesh.
    let mut site = site(&[ONE]);
    site.mesh.enabled = true;
    let tri = dual_5ghz(1, 149);
    let render_choice =
        mesh::radio(&site, Some(&site.nodes[0]), &tri).map(|radio| radio.name.clone());
    let gathered = run(&site, &[(tri, NodeMode::Managed)]);
    let mesh: Vec<_> = gathered
        .radios
        .iter()
        .filter(|r| r.mesh)
        .map(|r| r.radio.as_str())
        .collect();
    assert_eq!(render_choice.as_deref(), Some("radio2"));
    assert_eq!(mesh, ["radio2"], "{:?}", gathered.radios);

    // A disabled or down first 5 GHz radio with a stale mesh interface gives way to the enabled
    // one in both render and the planner.
    for disable in [true, false] {
        let mut facts = dual_5ghz(1, 56);
        if disable {
            facts.radios[0].disabled = true;
        } else {
            facts.radios[0].up = false;
        }
        let render_choice =
            mesh::radio(&site, Some(&site.nodes[0]), &facts).map(|radio| radio.name.clone());
        let gathered = run(&site, &[(facts, NodeMode::Managed)]);
        let radios: Vec<_> = gathered
            .radios
            .iter()
            .map(|r| (r.radio.as_str(), r.mesh))
            .collect();
        assert_eq!(
            render_choice.as_deref(),
            Some("radio2"),
            "disable={disable}"
        );
        assert_eq!(radios, [("radio2", true)], "disable={disable}");
    }

    // No up, enabled radio at all (fresh OpenWrt): render still picks one to turn on for the
    // mesh, while the planner plans neither.
    let mut off = dual_5ghz(1, 56);
    for radio in &mut off.radios {
        radio.disabled = true;
        radio.up = false;
    }
    let render_choice =
        mesh::radio(&site, Some(&site.nodes[0]), &off).map(|radio| radio.name.clone());
    let gathered = run(&site, &[(off, NodeMode::Managed)]);
    assert_eq!(render_choice.as_deref(), Some("radio1"));
    assert!(gathered.radios.is_empty(), "{:?}", gathered.radios);

    let tri = dual_5ghz(1, 56);
    site.nodes[0].radios.push(RadioOverride {
        radio: "radio1".to_owned(),
        disabled: true,
        channel: None,
        width: None,
        tx_power: None,
    });
    let gathered = run(&site, &[(tri, NodeMode::Managed)]);
    let radios: Vec<_> = gathered
        .radios
        .iter()
        .map(|r| (r.radio.as_str(), r.mesh))
        .collect();
    assert_eq!(radios, [("radio2", true)]);
}
