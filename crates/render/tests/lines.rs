//! Backup lines at access points (D-169): the gateway's `wanl<id>` and mwan3, the line's AP
//! (transit, uplink, routing table, firewall, Wi-Fi client), and the VLAN every other node
//! carries.

// Tests and their fixtures may panic on what they set up.
#![allow(clippy::unwrap_used)]

mod support;

use insta::assert_snapshot;
use uniwrt_core::NodeId;
use uniwrt_model::{
    node::NodeRole,
    site::{
        SiteConfig,
        gateway::{BackupLink, BackupProto, Failover},
        lines::{ApLine, Uplink, UplinkSecurity},
        node::{ManagedPackage, RadioOverride},
        wireless::{PlannedRadio, TxPower},
    },
    wifi::{Band, ChannelWidth},
};
use uniwrt_render::{Issue, Rendered};

use support::*;

fn ok(result: Result<Rendered, Vec<Issue>>) -> Rendered {
    result.unwrap_or_else(|issues| panic!("{issues:?}"))
}

fn wifi(band: Band) -> Uplink {
    Uplink::Wifi {
        band,
        ssid: "Neighbour".to_owned(),
        bssid: Some("02:00:00:00:aa:01".parse().unwrap()),
        security: UplinkSecurity::Wpa2Wpa3,
        passphrase: Some(secret(2)),
    }
}

fn line(id: u8, node: NodeId, vlan: u16, uplink: Uplink) -> ApLine {
    ApLine {
        id,
        node,
        vlan,
        uplink,
        proto: BackupProto::Dhcp,
    }
}

/// The home site with a backup port on the gateway and a neighbour's Wi-Fi at the AP.
fn site() -> SiteConfig {
    let mut site = home_site();
    site.wan.failover = Some(Failover {
        link: BackupLink::Usb {
            device: "usb0".to_owned(),
        },
        proto: BackupProto::Dhcp,
    });
    site.wan.lines = vec![line(1, AP, 4093, wifi(Band::G2))];
    site
}

fn errors(result: Result<Rendered, Vec<Issue>>) -> Vec<String> {
    result
        .err()
        .unwrap()
        .into_iter()
        .map(|issue| format!("{}: {}", issue.path, issue.message))
        .collect()
}

#[test]
fn gateway_with_a_line_at_an_ap() {
    let result = run(&site(), GATEWAY, NodeRole::Gateway, &gateway_facts());
    let rendered = ok(result.clone());
    assert_eq!(rendered.services.get("mwan3"), Some(&true));
    assert_snapshot!("gateway_with_a_line_at_an_ap", show(&result));
}

#[test]
fn ap_with_a_wifi_line() {
    let result = run(&site(), AP, NodeRole::Ap, &gateway_facts());
    let rendered = ok(result.clone());
    assert_eq!(rendered.services.get("firewall"), Some(&true));
    assert_snapshot!("ap_with_a_wifi_line", show(&result));
}

#[test]
fn ap_with_a_static_port_line_on_a_vlan() {
    let mut site = site();
    site.wan.failover = None;
    site.wan.lines[0].uplink = Uplink::Port {
        port: "lan4".to_owned(),
        vlan: Some(10),
    };
    site.wan.lines[0].proto = BackupProto::Static {
        address: "192.0.2.10/24".parse().unwrap(),
        gateway: "192.0.2.1".parse().unwrap(),
        dns: vec!["192.0.2.1".parse().unwrap()],
    };
    let result = run(&site, AP, NodeRole::Ap, &gateway_facts());
    let rendered = ok(result.clone());
    let network = &rendered.packages[&ManagedPackage::Network];
    let bridge = network
        .sections_of("device")
        .find(|d| d.option("name") == Some("br-lan"))
        .unwrap();
    assert!(
        !bridge
            .get("ports")
            .unwrap()
            .items()
            .contains(&"lan4".to_owned()),
        "the line's port leaves the bridge"
    );
    assert_snapshot!("ap_with_a_static_port_line_on_a_vlan", show(&result));
    // Without wanb, the line is the gateway's second member.
    let gateway = ok(run(&site, GATEWAY, NodeRole::Gateway, &gateway_facts()));
    let mwan3 = &gateway.packages[&ManagedPackage::Mwan3];
    let policy = mwan3.section("failover").unwrap();
    assert_eq!(
        policy.get("use_member").unwrap().items(),
        ["wan_m1", "wanl1_m2"]
    );
}

#[test]
fn ap_swconfig_with_a_usb_line() {
    let mut site = pppoe_site();
    site.wan.lines = vec![line(
        2,
        AP,
        4000,
        Uplink::Usb {
            device: "usb0".to_owned(),
        },
    )];
    let result = run(&site, AP, NodeRole::Ap, &swconfig_facts());
    let rendered = ok(result.clone());
    assert!(
        rendered
            .requires
            .iter()
            .any(|r| r.package == "kmod-usb-net-rndis")
    );
    assert_snapshot!("ap_swconfig_with_a_usb_line", show(&result));
}

#[test]
fn the_line_s_client_radio_ignores_the_rf_plan() {
    let facts = gateway_facts();
    let mut site = site();
    let client = site.wan.lines[0]
        .client_radio(&facts.radios, None, None)
        .unwrap()
        .clone();
    let wireless = |site: &SiteConfig| {
        ok(run(site, AP, NodeRole::Ap, &facts)).packages[&ManagedPackage::Wireless].clone()
    };
    let before = wireless(&site);
    site.radio.plan.radios.push(PlannedRadio {
        node: AP,
        radio: client.name.clone(),
        band: client.band,
        channel: 11,
        width: ChannelWidth::Mhz20,
        tx_power: TxPower::Dbm(5),
    });
    // The upstream sets its channel: a plan saved before the line has no say.
    assert_eq!(wireless(&site), before);
}

#[test]
fn another_ap_carries_the_line_s_vlan_only() {
    let mut site = site();
    site.wan.lines[0].node = NodeId::new(3);
    let rendered = ok(run(&site, AP, NodeRole::Ap, &gateway_facts()));
    let network = &rendered.packages[&ManagedPackage::Network];
    let vlan = network
        .sections_of("bridge-vlan")
        .find(|s| s.option("vlan") == Some("4093"))
        .unwrap();
    assert!(
        vlan.get("ports")
            .unwrap()
            .items()
            .contains(&"bat0:t".to_owned())
    );
    assert!(network.section("uw_tr").is_none() && network.section("uw_up").is_none());
    assert_eq!(rendered.services.get("firewall"), Some(&false));
}

#[test]
fn gateway_swconfig_auto_wan_vlan_avoids_line_and_wired_vlans() {
    let mut site = pppoe_site();
    site.wan.lines = vec![line(1, AP, 2, wifi(Band::G2))];
    site.mesh.wired_vlan = 3;
    let rendered = ok(run(&site, GATEWAY, NodeRole::Gateway, &swconfig_facts()));
    let network = &rendered.packages[&ManagedPackage::Network];
    let device = network.section("wan").unwrap().option("device").unwrap();
    assert_eq!(
        device, "eth0.4",
        "skips the networks, line 2 and wired VLAN 3"
    );
    let mut seen = std::collections::BTreeSet::new();
    for section in network.sections_of("switch_vlan") {
        let vid = section.option("vid").unwrap();
        assert!(seen.insert(vid.to_owned()), "duplicate switch VLAN {vid}");
    }
    assert_eq!(
        seen.len(),
        5,
        "three networks, the line and the WAN: {seen:?}"
    );
}

#[test]
fn gateway_swconfig_explicit_wan_vlan_colliding_with_a_line_is_refused() {
    let mut site = pppoe_site();
    site.wan.lines = vec![line(1, AP, 2, wifi(Band::G2))];
    site.wan.vlan = Some(2);
    let issues = run(&site, GATEWAY, NodeRole::Gateway, &swconfig_facts()).unwrap_err();
    assert_eq!(issues.len(), 1);
    assert_eq!(issues[0].path, "wan/vlan");
}

#[test]
fn a_wifi_line_maps_pmf_like_an_ap_s_wlan() {
    let facts = gateway_facts();
    for (security, encryption, pmf) in [
        (UplinkSecurity::Wpa2, "psk2", None),
        (UplinkSecurity::Wpa2Wpa3, "sae-mixed", Some("1")),
        (UplinkSecurity::Wpa3, "sae", Some("2")),
    ] {
        let mut site = site();
        site.wan.lines[0].uplink = Uplink::Wifi {
            band: Band::G2,
            ssid: "Neighbour".to_owned(),
            bssid: Some("02:00:00:00:aa:01".parse().unwrap()),
            security,
            passphrase: Some(secret(2)),
        };
        let rendered = ok(run(&site, AP, NodeRole::Ap, &facts));
        let up = rendered.packages[&ManagedPackage::Wireless]
            .section("uw_up")
            .unwrap();
        assert_eq!(up.option("encryption"), Some(encryption), "{security:?}");
        assert_eq!(up.option("ieee80211w"), pmf, "{security:?}");
    }
}

#[test]
fn a_wifi_line_on_a_disabled_radio_is_refused() {
    let facts = gateway_facts();
    let mut site = site();
    let radio = site.wan.lines[0]
        .client_radio(&facts.radios, None, None)
        .unwrap()
        .name
        .clone();
    let ap = site.nodes.iter_mut().find(|n| n.node == AP).unwrap();
    if let Some(entry) = ap.radios.iter_mut().find(|r| r.radio == radio) {
        entry.disabled = true;
    } else {
        ap.radios.push(RadioOverride {
            radio: radio.clone(),
            disabled: true,
            channel: None,
            width: None,
            tx_power: None,
        });
    }
    let found = errors(run(&site, AP, NodeRole::Ap, &facts));
    assert!(found.iter().any(|e| e.contains("turned off")), "{found:?}");
}

#[test]
fn what_keeps_a_line_from_rendering() {
    // Only an access point carries one.
    let mut gateway = site();
    gateway.wan.lines[0].node = GATEWAY;
    let found = errors(run(&gateway, GATEWAY, NodeRole::Gateway, &gateway_facts()));
    assert!(
        found
            .iter()
            .any(|e| e.starts_with("wan/lines/1: The node carries")),
        "{found:?}"
    );

    // The mesh's radio can't follow the upstream's channel.
    let mut mesh = site();
    mesh.wan.lines[0].uplink = wifi(Band::G5);
    let found = errors(run(&mesh, AP, NodeRole::Ap, &gateway_facts()));
    assert!(
        found.iter().any(|e| e.contains("the mesh doesn't use")),
        "{found:?}"
    );

    // A port the node lacks.
    let mut port = site();
    port.wan.lines[0].uplink = Uplink::Port {
        port: "lan9".to_owned(),
        vlan: None,
    };
    let found = errors(run(&port, AP, NodeRole::Ap, &gateway_facts()));
    assert!(
        found.iter().any(|e| e.contains("no Ethernet port lan9")),
        "{found:?}"
    );

    // The packages it renders into.
    let mut unmanaged = site();
    let mut config = managed(AP);
    config.managed.remove(&ManagedPackage::Firewall);
    unmanaged.nodes.retain(|n| n.node != AP);
    unmanaged.nodes.push(config);
    let found = errors(run(&unmanaged, AP, NodeRole::Ap, &gateway_facts()));
    assert!(
        found.iter().any(|e| e.contains("must manage firewall")),
        "{found:?}"
    );
}

#[test]
fn a_radio_carrying_only_the_lines_client_stays_on_and_auto() {
    let facts = gateway_facts();
    let mut site = site();
    // Only 5 GHz WLANs; the 2.4 GHz radio carries nothing but the line's Wi-Fi client.
    for wlan in &mut site.wlans {
        wlan.bands = vec![Band::G5];
    }
    let rendered = ok(run(&site, AP, NodeRole::Ap, &facts));
    let wireless = &rendered.packages[&ManagedPackage::Wireless];
    let up = wireless.section("uw_up").unwrap();
    assert_eq!(up.option("device"), Some("radio0"));
    let radio = wireless.section("radio0").unwrap();
    assert_eq!(
        radio.option("disabled"),
        None,
        "the client radio is carried"
    );
    assert_eq!(radio.option("channel"), Some("auto"));
    assert!(
        wireless
            .sections_of("wifi-iface")
            .all(|iface| iface.option("device") != Some("radio0")
                || iface.name.as_deref() == Some("uw_up"))
    );

    // A fixed band channel is ignored with a warning: the upstream sets the channel.
    site.radio
        .bands
        .iter_mut()
        .find(|policy| policy.band == Band::G2)
        .unwrap()
        .channel = uniwrt_model::site::wireless::Channel::Fixed(6);
    let rendered = ok(run(&site, AP, NodeRole::Ap, &facts));
    let wireless = &rendered.packages[&ManagedPackage::Wireless];
    assert_eq!(
        wireless.section("radio0").unwrap().option("channel"),
        Some("auto")
    );
    assert!(
        rendered
            .warnings
            .iter()
            .any(|issue| issue.message.contains("line's Wi-Fi client")),
        "{:?}",
        rendered.warnings
    );
}

#[test]
fn a_disabled_first_dual_5ghz_radio_leaves_the_line_to_the_second() {
    let facts = triband_facts();
    let mut configured = site();
    configured.mesh.enabled = false;
    configured.wan.lines[0].uplink = wifi(Band::G5);
    let ap = configured.nodes.iter_mut().find(|n| n.node == AP).unwrap();
    // radio1 is the first 5 GHz radio; radio2 stays enabled for the line.
    ap.radios.push(RadioOverride {
        radio: "radio1".to_owned(),
        disabled: true,
        channel: None,
        width: None,
        tx_power: None,
    });
    let selected = configured.wan.lines[0]
        .client_radio(&facts.radios, None, Some(ap))
        .unwrap();
    assert_eq!(selected.name, "radio2");
    let rendered = ok(run(&configured, AP, NodeRole::Ap, &facts));
    let wireless = &rendered.packages[&ManagedPackage::Wireless];
    assert_eq!(
        wireless.section("uw_up").unwrap().option("device"),
        Some("radio2")
    );
    assert_eq!(
        wireless.section("radio1").unwrap().option("disabled"),
        Some("1")
    );
    assert_eq!(wireless.section("radio2").unwrap().option("disabled"), None);

    // A radio the facts report disabled is still chosen: render turns it on with the line,
    // as it does with the mesh; only a node override turns a radio off.
    let mut facts = triband_facts();
    facts
        .radios
        .iter_mut()
        .find(|radio| radio.name == "radio1")
        .unwrap()
        .disabled = true;
    let mut from_facts = site();
    from_facts.mesh.enabled = false;
    from_facts.wan.lines[0].uplink = wifi(Band::G5);
    let config = from_facts.nodes.iter().find(|n| n.node == AP).unwrap();
    let selected = from_facts.wan.lines[0]
        .client_radio(&facts.radios, None, Some(config))
        .unwrap();
    assert_eq!(selected.name, "radio1");
    let rendered = ok(run(&from_facts, AP, NodeRole::Ap, &facts));
    let wireless = &rendered.packages[&ManagedPackage::Wireless];
    assert_eq!(
        wireless.section("uw_up").unwrap().option("device"),
        Some("radio1")
    );
    assert_eq!(wireless.section("radio1").unwrap().option("disabled"), None);
}
