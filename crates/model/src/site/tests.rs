//! The site document: the fixture of every schema, defaults, secrets, validation and the diff.

use std::{collections::BTreeSet, net::Ipv4Addr};

use serde_json::{Value, json};
use uniwrt_core::{Ipv4Net, Ipv6Net, NodeId};

use super::{
    SCHEMA_VERSION, SecretRef, SiteConfig,
    diff::{ChangeOp, diff},
    gateway::{BackupLink, BackupProto, DhcpClient, Failover, WanIpv6, WanProto},
    migrate::{SchemaError, upgrade},
    network::Purpose,
    validate::{Severity, has_errors, validate},
    wireless::{BandPolicy, Channel, WlanSecurity},
};
use crate::wifi::{Band, ChannelWidth};

/// The fixture of every schema, `FIXTURES[n - 1]` for version n.
const FIXTURES: [&str; SCHEMA_VERSION as usize] = [
    include_str!("../../fixtures/site/v1.json"),
    include_str!("../../fixtures/site/v2.json"),
    include_str!("../../fixtures/site/v3.json"),
    include_str!("../../fixtures/site/v4.json"),
    include_str!("../../fixtures/site/v5.json"),
    include_str!("../../fixtures/site/v6.json"),
    include_str!("../../fixtures/site/v7.json"),
    include_str!("../../fixtures/site/v8.json"),
    include_str!("../../fixtures/site/v9.json"),
    include_str!("../../fixtures/site/v10.json"),
    include_str!("../../fixtures/site/v11.json"),
    include_str!("../../fixtures/site/v12.json"),
    include_str!("../../fixtures/site/v13.json"),
    include_str!("../../fixtures/site/v14.json"),
    include_str!("../../fixtures/site/v15.json"),
    include_str!("../../fixtures/site/v16.json"),
    include_str!("../../fixtures/site/v17.json"),
    include_str!("../../fixtures/site/v18.json"),
    include_str!("../../fixtures/site/v19.json"),
    include_str!("../../fixtures/site/v20.json"),
    include_str!("../../fixtures/site/v21.json"),
    include_str!("../../fixtures/site/v22.json"),
    include_str!("../../fixtures/site/v23.json"),
];

fn fixture(version: u32) -> Value {
    serde_json::from_str(FIXTURES[version as usize - 1]).unwrap()
}

fn sample() -> SiteConfig {
    upgrade(fixture(1)).unwrap()
}

fn adopted() -> BTreeSet<NodeId> {
    [NodeId::new(1), NodeId::new(2)].into()
}

fn ula() -> Ipv6Net {
    "fd12:3456:789a::/48".parse().unwrap()
}

/// The issues of `sample()` after `edit`, as (path, severity).
fn issues_after(edit: impl FnOnce(&mut SiteConfig)) -> Vec<(String, Severity)> {
    let mut config = sample();
    edit(&mut config);
    validate(&config, &adopted())
        .into_iter()
        .map(|issue| (issue.path, issue.severity))
        .collect()
}

fn has(issues: &[(String, Severity)], path: &str, severity: Severity) -> bool {
    issues.iter().any(|(p, s)| p == path && *s == severity)
}

#[test]
fn ssh_hardening_needs_dropbear_and_its_binding_the_network() {
    use crate::site::node::ManagedPackage;
    let at = format!("nodes/{}/ssh", sample().nodes[0].node);
    let issues = issues_after(|c| {
        let node = &mut c.nodes[0];
        node.ssh.key_only = true;
        node.ssh.management_only = true;
        node.managed.remove(&ManagedPackage::Dropbear);
        node.managed.remove(&ManagedPackage::Network);
    });
    assert!(has(&issues, &at, Severity::Warning), "{issues:?}");
    let issues = issues_after(|c| {
        let node = &mut c.nodes[0];
        node.ssh.management_only = true;
        node.managed.insert(ManagedPackage::Dropbear);
        node.managed.remove(&ManagedPackage::Network);
    });
    assert!(
        has(&issues, &format!("{at}/management_only"), Severity::Error),
        "{issues:?}"
    );
    let issues = issues_after(|c| {
        let node = &mut c.nodes[0];
        node.ssh.management_only = true;
        node.managed
            .extend([ManagedPackage::Dropbear, ManagedPackage::Network]);
    });
    assert!(
        !issues.iter().any(|(path, _)| path.starts_with(&at)),
        "{issues:?}"
    );
}

#[test]
fn every_schemas_fixture_upgrades_and_validates() {
    for version in 1..=SCHEMA_VERSION {
        let config = upgrade(fixture(version)).unwrap();
        assert_eq!(config.schema, SCHEMA_VERSION);
        assert_eq!(validate(&config, &adopted()), vec![], "v{version}");
    }
}

#[test]
fn the_current_fixture_round_trips_without_losing_a_field() {
    let value = fixture(SCHEMA_VERSION);
    assert_eq!(
        serde_json::to_value(upgrade(value.clone()).unwrap()).unwrap(),
        value
    );
}

#[test]
fn documents_without_a_known_schema_are_refused() {
    let mut value = fixture(1);
    value["schema"] = json!(SCHEMA_VERSION + 1);
    assert!(matches!(
        upgrade(value.clone()),
        Err(SchemaError::TooNew { .. })
    ));
    value["schema"] = json!(0);
    assert!(matches!(upgrade(value.clone()), Err(SchemaError::Missing)));
    value.as_object_mut().unwrap().remove("schema");
    assert!(matches!(upgrade(value), Err(SchemaError::Missing)));
    let mut value = fixture(1);
    value["networks"][0]["purpose"] = json!("lab");
    assert!(matches!(upgrade(value), Err(SchemaError::Invalid(_))));
}

#[test]
fn v1_wans_upgrade_to_an_ipv6_mode() {
    let config = upgrade(fixture(1)).unwrap();
    assert_eq!(config.wan.ipv6, WanIpv6::Dhcpv6 { reqprefix: None });
    assert_eq!(
        (config.wan.pcp, config.wan.mtu, config.wan.preset),
        (None, None, None)
    );
    assert!(matches!(
        config.wan.proto,
        WanProto::Pppoe { service: None, .. }
    ));
    let mut value = fixture(1);
    value["wan"]["ipv6"] = json!(false);
    value["wan"]["proto"] = json!({ "kind": "dhcp" });
    let config = upgrade(value).unwrap();
    assert_eq!(config.wan.ipv6, WanIpv6::Off);
    assert_eq!(config.wan.proto, WanProto::Dhcp(DhcpClient::default()));
}

type Edit = Box<dyn Fn(&mut SiteConfig)>;

#[test]
fn wan_rules() {
    let sixrd = WanIpv6::SixRd {
        prefix: "2602::/24".parse().unwrap(),
        border_relay: Ipv4Addr::new(205, 171, 2, 64),
        ipv4_mask_len: 0,
    };
    let cases: Vec<(Edit, &str)> = vec![
        (Box::new(|c| c.wan.pcp = Some(8)), "wan/pcp"),
        (
            Box::new(|c| {
                c.wan.vlan = None;
                c.wan.pcp = Some(3);
            }),
            "wan/pcp",
        ),
        (Box::new(|c| c.wan.mtu = Some(1200)), "wan/mtu"),
        (
            Box::new(|c| {
                c.wan.proto = WanProto::Dhcp(DhcpClient {
                    client_id: Some("abc".to_owned()),
                    ..DhcpClient::default()
                });
            }),
            "wan/proto/client_id",
        ),
        (
            Box::new(|c| {
                c.wan.proto = WanProto::Dhcp(DhcpClient {
                    send_options: vec!["0:x".to_owned()],
                    ..DhcpClient::default()
                });
            }),
            "wan/proto/send_options/0",
        ),
        (
            Box::new(|c| {
                c.wan.proto = WanProto::DsLite { aftr: None };
                c.wan.ipv6 = WanIpv6::Off;
            }),
            "wan/ipv6",
        ),
        (
            Box::new(|c| {
                c.wan.proto = WanProto::None;
                c.wan.ipv6 = WanIpv6::Off;
            }),
            "wan/ipv6",
        ),
        (
            Box::new(|c| {
                c.wan.ipv6 = WanIpv6::Dhcpv6 {
                    reqprefix: Some(40),
                }
            }),
            "wan/ipv6/reqprefix",
        ),
        (
            Box::new(|c| {
                c.wan.ipv6 = WanIpv6::SixRd {
                    prefix: "2602::/48".parse().unwrap(),
                    border_relay: Ipv4Addr::new(205, 171, 2, 64),
                    ipv4_mask_len: 0,
                };
            }),
            "wan/ipv6/prefix",
        ),
        (
            Box::new(|c| {
                c.wan.ipv6 = WanIpv6::SixRd {
                    prefix: "2602::/24".parse().unwrap(),
                    border_relay: Ipv4Addr::BROADCAST,
                    ipv4_mask_len: 0,
                };
            }),
            "wan/ipv6/border_relay",
        ),
    ];
    for (edit, path) in cases {
        let issues = issues_after(edit);
        assert!(has(&issues, path, Severity::Error), "{path}: {issues:?}");
    }
    let issues = issues_after(|c| {
        c.wan.proto = WanProto::DsLite {
            aftr: Some("aftr.example.net".to_owned()),
        };
        c.wan.ipv6 = WanIpv6::Dhcpv6 {
            reqprefix: Some(56),
        };
    });
    assert!(
        !issues.iter().any(|(p, _)| p.starts_with("wan")),
        "{issues:?}"
    );
    let issues = issues_after(move |c| {
        c.wan.proto = WanProto::None;
        c.wan.ipv6 = sixrd.clone();
    });
    assert!(has(&issues, "wan/ipv6", Severity::Error));
}

#[test]
fn defaults_are_valid_with_or_without_a_ula() {
    for ula in [Some(ula()), None] {
        let config = SiteConfig::defaults(ula);
        assert_eq!(validate(&config, &BTreeSet::new()), vec![]);
        assert_eq!(config.networks[0].purpose, Purpose::Default);
        assert_eq!(config.addressing.ula, ula);
    }
}

#[test]
fn secret_refs_name_configuration_secrets_only() {
    assert!(SecretRef::new("config/0123456789abcdef0123456789abcdef").is_some());
    assert!(SecretRef::new("config/0123456789ABCDEF0123456789abcdef").is_none());
    assert!(SecretRef::new("config/0123").is_none());
    assert!(SecretRef::new("controller/ssh_key").is_none());
    let ok: SecretRef =
        serde_json::from_value(json!("config/0123456789abcdef0123456789abcdef")).unwrap();
    assert_eq!(
        ok,
        SecretRef::numbered(0x0123_4567_89ab_cdef_0123_4567_89ab_cdef)
    );
    for bad in ["config/0123", "controller/ssh_key", "config/ABCDEF"] {
        assert!(
            serde_json::from_value::<SecretRef>(json!(bad)).is_err(),
            "{bad}"
        );
        assert!(SecretRef::try_from(bad).is_err(), "{bad}");
    }
    let mut value = serde_json::to_value(sample()).unwrap();
    value["wlans"][0]["passphrase"] = json!("config/nothex");
    assert!(serde_json::from_value::<SiteConfig>(value).is_err());
}

#[test]
fn secrets_are_listed_and_set_by_path() {
    let mut config = sample();
    let paths: Vec<_> = config.secrets().into_iter().map(|slot| slot.path).collect();
    assert_eq!(
        paths,
        [
            "wlans/home/passphrase",
            "wlans/things/passphrase",
            "wlans/visitors/passphrase",
            "mesh/key",
            "wan/password"
        ]
    );
    assert!(config.secret("wlans/visitors/passphrase").is_none());
    assert_eq!(
        config.secret("mesh/key").map(SecretRef::name),
        Some("config/00112233445566778899aabbccddeeff")
    );
    let new = SecretRef::new(format!("config/{}", "a".repeat(32))).unwrap();
    *config.secret_mut("wan/password").unwrap() = Some(new.clone());
    assert_eq!(config.secret("wan/password"), Some(&new));
    assert!(config.secret_mut("wlans/nope/passphrase").is_none());
    assert!(config.secret_mut("site/name").is_none());
    config.wan.proto = WanProto::Dhcp(DhcpClient::default());
    assert!(config.secret_mut("wan/password").is_none());
    assert_eq!(config.secrets().len(), 4);
}

#[test]
fn raw_secrets_are_slots_that_replace_secret_renames() {
    let mut config = sample();
    let old = SecretRef::new(format!("config/{}", "b".repeat(32))).unwrap();
    let options = &mut config.nodes[1].raw[0].options;
    options.insert(
        "private_key".to_owned(),
        super::node::RawValue::Secret {
            secret: old.clone(),
        },
    );
    let json = serde_json::to_value(&config.nodes[1].raw[0]).unwrap();
    assert_eq!(
        json["options"]["private_key"],
        json!({"secret": old.name()})
    );
    let back: super::node::RawSection = serde_json::from_value(json).unwrap();
    assert_eq!(back, config.nodes[1].raw[0]);
    let path = format!("nodes/{}/raw/0/private_key", config.nodes[1].node);
    assert_eq!(config.secret(&path), Some(&old));
    assert!(config.secret_mut(&path).is_none());
    // A save seals any option of a raw section, held or not, and clearing one removes it.
    let typed = SecretRef::new(format!("config/{}", "d".repeat(32))).unwrap();
    let node = config.nodes[1].node;
    assert!(config.set_secret(&format!("nodes/{node}/raw/0/psk"), Some(typed.clone())));
    assert_eq!(
        config.secret(&format!("nodes/{node}/raw/0/psk")),
        Some(&typed)
    );
    assert!(config.set_secret(&format!("nodes/{node}/raw/0/psk"), None));
    assert!(!config.nodes[1].raw[0].options.contains_key("psk"));
    for bad in [
        format!("nodes/{node}/raw/9/psk"),
        format!("nodes/{node}/raw/00/psk"),
        format!("nodes/{node}/raw/0/bad-name"),
        "nodes/999/raw/0/psk".to_owned(),
        "site/name".to_owned(),
    ] {
        assert!(!config.set_secret(&bad, None), "{bad}");
    }
    assert!(config.set_secret("wan/password", None));
    let new = SecretRef::new(format!("config/{}", "c".repeat(32))).unwrap();
    let mesh = config.mesh.key.clone().unwrap();
    config.replace_secret(&old, &new);
    config.replace_secret(&mesh, &new);
    assert_eq!(config.secret(&path), Some(&new));
    assert_eq!(config.mesh.key.as_ref(), Some(&new));
    assert!(super::check_secret(&path, "aGVsbG8=").is_ok());
    assert!(super::check_secret(&path, "a\nb").is_err());
    assert!(super::node::is_secret_option("preshared_key"));
    assert!(super::node::is_secret_option("pre_shared_key"));
    assert!(super::node::is_secret_option("Pre-Shared-Key"));
    assert!(super::node::is_secret_option("shared_key"));
    assert!(super::node::is_secret_option("community"));
    assert!(super::node::is_secret_option("privkey"));
    assert!(super::node::is_secret_option("auth_key"));
    assert!(super::node::is_secret_option("authkey"));
    assert!(super::node::is_secret_option("wpa_psk"));
    assert!(super::node::is_secret_option("psk_key"));
    assert!(super::node::is_secret_option("passwd"));
    assert!(super::node::is_secret_option("token"));
    assert!(super::node::is_secret_option("passphrase"));
    assert!(!super::node::is_secret_option("ssid"));
    assert!(!super::node::is_secret_option("public_key"));
    assert!(!super::node::is_secret_option("PasswordAuth"));
    assert!(!super::node::is_secret_option("RootPasswordAuth"));
}

#[test]
fn secret_values() {
    use super::check_secret;
    assert!(check_secret("wlans/home/passphrase", "correct horse").is_ok());
    assert!(check_secret("wlans/home/passphrase", &"a".repeat(64)).is_ok());
    assert!(check_secret("mesh/key", &"a".repeat(64)).is_err());
    assert!(check_secret("wlans/home/passphrase", "short").is_err());
    assert!(check_secret("wlans/home/passphrase", "naïve passphrase").is_err());
    assert!(check_secret("wan/password", "p").is_ok());
    assert!(check_secret("wan/password", "").is_err());
    assert!(check_secret("wan/password", "a\nb").is_err());
    assert!(check_secret("wan/password", "a\u{7}b").is_err());
}

#[test]
fn addressing_guarantees() {
    let issues = issues_after(|c| {
        let iot = c.networks[1].ipv4.as_mut().unwrap();
        iot.address = Ipv4Net::new(Ipv4Addr::new(10, 0, 0, 2), 23).unwrap();
    });
    assert!(
        has(&issues, "networks/iot/ipv4/address", Severity::Error),
        "{issues:?}"
    );
    let issues = issues_after(|c| {
        c.networks[1].ipv4.as_mut().unwrap().address = "100.64.0.1/24".parse().unwrap();
    });
    assert!(has(&issues, "networks/iot/ipv4/address", Severity::Error));
    let issues = issues_after(|c| {
        c.networks[1].ipv4.as_mut().unwrap().address = "192.168.1.1/24".parse().unwrap();
    });
    assert!(has(&issues, "networks/iot/ipv4/address", Severity::Warning));
    assert!(!has_errors(&validate(
        &{
            let mut c = sample();
            c.networks[1].ipv4.as_mut().unwrap().address = "192.168.1.1/24".parse().unwrap();
            c
        },
        &adopted()
    )));
    let issues = issues_after(|c| {
        c.networks[0].ipv4.as_mut().unwrap().address = "10.0.0.0/24".parse().unwrap();
    });
    assert!(has(&issues, "networks/lan/ipv4/address", Severity::Error));
    let issues = issues_after(|c| {
        let dhcp = c.networks[0].ipv4.as_mut().unwrap().dhcp.as_mut().unwrap();
        dhcp.start = Ipv4Addr::new(10, 0, 0, 1);
        dhcp.end = Ipv4Addr::new(10, 0, 1, 9);
        dhcp.reservations.push(dhcp.reservations[0].clone());
        dhcp.lease_time_s = 60;
    });
    for path in [
        "start",
        "end",
        "lease_time_s",
        "reservations/aa:bb:cc:00:00:01",
    ] {
        let path = format!("networks/lan/ipv4/dhcp/{path}");
        assert!(has(&issues, &path, Severity::Error), "{path}: {issues:?}");
    }
    let issues = issues_after(|c| c.addressing.ipv4 = "8.8.0.0/16".parse().unwrap());
    assert!(has(&issues, "addressing/ipv4", Severity::Error));
    assert!(has(&issues, "networks/lan/ipv4/address", Severity::Warning));
}

#[test]
fn the_management_network_needs_ipv4_and_dhcp_is_a_warning() {
    let issues = issues_after(|c| c.networks[0].ipv4 = None);
    assert!(
        has(&issues, "networks/lan/ipv4", Severity::Error),
        "{issues:?}"
    );
    let issues = issues_after(|c| c.networks[0].ipv4.as_mut().unwrap().dhcp = None);
    assert!(
        has(&issues, "networks/lan/ipv4/dhcp", Severity::Warning),
        "{issues:?}"
    );
    assert!(
        !has(&issues, "networks/lan/ipv4/dhcp", Severity::Error),
        "a site with another DHCP server stays valid and editable: {issues:?}"
    );
    let issues = issues_after(|c| {
        let mut mgmt = c.networks[1].clone();
        mgmt.id = "mgmt".to_owned();
        mgmt.name = "Management".to_owned();
        mgmt.purpose = Purpose::Mgmt;
        mgmt.vlan = Some(99);
        mgmt.ipv4 = None;
        c.networks.push(mgmt);
    });
    assert!(
        has(&issues, "networks/mgmt/ipv4", Severity::Error),
        "{issues:?}"
    );
    assert!(
        !has(&issues, "networks/lan/ipv4", Severity::Error),
        "the mgmt network is the management one: {issues:?}"
    );
}

#[test]
fn network_identity() {
    let issues = issues_after(|c| {
        c.networks[1].id = "lan".to_owned();
        c.networks[2].vlan = Some(30);
        c.networks[2].purpose = Purpose::Default;
        c.networks[0].name = "Guest".to_owned();
    });
    assert!(has(&issues, "networks/lan", Severity::Error));
    assert!(has(&issues, "networks/guest/vlan", Severity::Error));
    assert!(has(&issues, "networks", Severity::Error));
    assert!(has(&issues, "networks/guest/name", Severity::Error));
    let issues = issues_after(|c| c.networks[1].id = "Iot-Things".to_owned());
    assert!(has(&issues, "networks/Iot-Things", Severity::Error));
    // The WLAN on it now names a network that does not exist.
    assert!(has(&issues, "wlans/things/network", Severity::Error));
    let issues = issues_after(|c| c.addressing.ula = None);
    assert!(has(&issues, "networks/lan/ipv6", Severity::Error));
    for reserved in ["wan", "bat0", "uw_mesh", "wanl1", "wanl12"] {
        let issues = issues_after(|c| c.networks[1].id = reserved.to_owned());
        assert!(
            has(&issues, &format!("networks/{reserved}"), Severity::Error),
            "{reserved}"
        );
    }
    let issues = issues_after(|c| c.site.timezone = "Mars/Olympus".to_owned());
    assert!(has(&issues, "site/timezone", Severity::Error));
}

#[test]
fn the_address_plan_and_static_gateways_are_checked() {
    for (prefix, error) in [
        ("10.0.0.0/8", false),
        ("10.0.0.0/24", false),
        ("10.0.0.0/25", true),
        ("10.0.0.0/7", true),
    ] {
        let issues = issues_after(|c| c.addressing.ipv4 = prefix.parse().unwrap());
        assert_eq!(
            has(&issues, "addressing/ipv4", Severity::Error),
            error,
            "{prefix}: {issues:?}"
        );
    }
    let issues_for = |gateway: &str| {
        issues_after(|c| {
            c.wan.proto = WanProto::Static {
                address: "203.0.113.10/29".parse().unwrap(),
                gateway: gateway.parse().unwrap(),
                dns: vec!["203.0.113.9".parse().unwrap()],
            };
        })
    };
    for gateway in ["203.0.113.8", "203.0.113.15"] {
        let issues = issues_for(gateway);
        assert!(
            has(&issues, "wan/proto/gateway", Severity::Error),
            "{gateway}: {issues:?}"
        );
    }
    let ok = issues_for("203.0.113.9");
    assert!(!has(&ok, "wan/proto/gateway", Severity::Error), "{ok:?}");
}

#[test]
fn fast_roaming_follows_the_security_mode_unless_set() {
    let config = upgrade(fixture(6)).unwrap();
    let [home, things, visitors] = &config.wlans[..] else {
        panic!("three WLANs")
    };
    // Unset: on for WPA2 alone; never without a passphrase.
    assert!(!home.fast_roams() && things.fast_roams() && !visitors.fast_roams());
    let mut on = home.clone();
    on.roaming.fast = Some(true);
    assert!(on.fast_roams());
    let mut owe = visitors.clone();
    owe.roaming.fast = Some(true);
    assert!(!owe.fast_roams());
    // The same id gives the same domain wherever it renders; another id, another.
    assert_eq!(home.mobility_domain(), home.clone().mobility_domain());
    assert_eq!(home.mobility_domain().len(), 4);
    assert_ne!(home.mobility_domain(), things.mobility_domain());

    let issues = issues_after(|c| {
        c.wlans[0].roaming.fast = Some(true);
        c.wlans[2].roaming.fast = Some(true);
    });
    assert!(has(&issues, "wlans/home/roaming", Severity::Warning));
    assert!(has(&issues, "wlans/visitors/roaming", Severity::Warning));
    assert!(!has(&issues, "wlans/things/roaming", Severity::Warning));
}

#[test]
fn a_band_may_run_its_own_security_mode() {
    let config = upgrade(fixture(SCHEMA_VERSION)).unwrap();
    let home = &config.wlans[0];
    // The current fixture runs WPA2 alone on 2.4 GHz beside WPA2/WPA3 (D-157).
    assert_eq!(home.security_on(Band::G2), WlanSecurity::Wpa2);
    assert_eq!(home.security_on(Band::G5), WlanSecurity::Wpa2Wpa3);
    assert_eq!(
        home.securities(),
        [WlanSecurity::Wpa2, WlanSecurity::Wpa2Wpa3]
    );
    // 802.11r is on by default only while every band runs WPA2 alone.
    let mut unset = home.clone();
    unset.roaming.fast = None;
    assert!(home.needs_passphrase() && !unset.fast_roams());
    let mut wpa2 = home.clone();
    wpa2.security = WlanSecurity::Wpa2;
    wpa2.roaming.fast = None;
    assert!(wpa2.fast_roams() && wpa2.fast_roams_on(Band::G5));
    let mut open = home.clone();
    open.band_security.insert(Band::G2, WlanSecurity::Owe);
    open.roaming.fast = Some(true);
    assert!(!open.fast_roams_on(Band::G2) && open.fast_roams_on(Band::G5));

    // WPA3 on 6 GHz beside WPA2/WPA3 elsewhere is one WLAN.
    let issues = issues_after(|c| {
        c.wlans[0].bands.push(Band::G6);
        c.wlans[0]
            .band_security
            .insert(Band::G6, WlanSecurity::Wpa3);
    });
    assert!(
        !issues
            .iter()
            .any(|(path, _)| path.starts_with("wlans/home")),
        "{issues:?}"
    );
    let issues = issues_after(|c| {
        // Not one of its bands.
        c.wlans[1]
            .band_security
            .insert(Band::G5, WlanSecurity::Wpa3);
        // 6 GHz needs WPA3 or OWE, whichever mode sets it.
        c.wlans[2]
            .band_security
            .insert(Band::G6, WlanSecurity::Wpa2Wpa3);
    });
    assert!(has(&issues, "wlans/things/band_security", Severity::Error));
    assert!(has(
        &issues,
        "wlans/visitors/band_security",
        Severity::Error
    ));
    // A band with a passphrase needs one; an open band warns.
    let issues = issues_after(|c| {
        c.wlans[2]
            .band_security
            .insert(Band::G5, WlanSecurity::Wpa2);
        c.wlans[1]
            .band_security
            .insert(Band::G2, WlanSecurity::Open);
    });
    assert!(has(&issues, "wlans/visitors/passphrase", Severity::Error));
    assert!(has(&issues, "wlans/things/security", Severity::Warning));
}

#[test]
fn wlan_limits_companions_and_schedules() {
    use super::wireless::{Schedule, Span, Weekday};
    let span = |days: &[Weekday], from, to| Span {
        days: days.to_vec(),
        from,
        to,
    };
    let issues = issues_after(|c| {
        c.wlans[0].max_clients = Some(0);
        c.wlans[1].schedule = Some(Schedule { spans: vec![] });
        c.wlans[2].security = WlanSecurity::OweTransition;
        c.wlans[2].bands.push(Band::G6);
        c.wlans[2].ssid = "x".repeat(30);
        c.wlans[2].schedule = Some(Schedule {
            spans: vec![
                span(&[], 0, 60),
                span(&[Weekday::Mon, Weekday::Mon], 0, 60),
                span(&[Weekday::Mon], 0, 1440),
                span(&[Weekday::Sun], 60, 60),
            ],
        });
    });
    for path in [
        "wlans/home/max_clients",
        "wlans/things/schedule",
        "wlans/visitors/ssid",
        "wlans/visitors/schedule/spans/0",
        "wlans/visitors/schedule/spans/1",
        "wlans/visitors/schedule/spans/2",
    ] {
        assert!(has(&issues, path, Severity::Error), "{path}: {issues:?}");
    }
    assert!(!has(&issues, "wlans/visitors/security", Severity::Error));
    assert!(!has(
        &issues,
        "wlans/visitors/schedule/spans/3",
        Severity::Error
    ));

    // 22:00 to 06:00 on Fridays runs into Saturday morning; equal ends are the whole day.
    let night = span(&[Weekday::Fri], 22 * 60, 6 * 60);
    assert!(night.holds(Weekday::Fri, 23 * 60));
    assert!(night.holds(Weekday::Sat, 5 * 60 + 59));
    assert!(!night.holds(Weekday::Sat, 6 * 60));
    assert!(!night.holds(Weekday::Fri, 5 * 60));
    let day = span(&[Weekday::Mon], 8 * 60, 17 * 60);
    assert!(day.holds(Weekday::Mon, 8 * 60) && !day.holds(Weekday::Mon, 17 * 60));
    assert!(!day.holds(Weekday::Tue, 9 * 60));
    let whole = span(&[Weekday::Mon], 60, 60);
    assert!(whole.holds(Weekday::Mon, 0) || whole.holds(Weekday::Mon, 60));
    assert!(whole.holds(Weekday::Mon, 1439) && whole.holds(Weekday::Tue, 59));
    assert_eq!(Weekday::Mon.previous(), Weekday::Sun);
}

#[test]
fn a_wlan_knows_its_sections() {
    let mut wlan = sample().wlans[0].clone();
    wlan.id = "home".to_owned();
    for own in [
        "uw_home_2g",
        "uw_home_5g2",
        "uw_home_6g",
        "uw_home_5go",
        "uw_home_2g3o",
    ] {
        assert!(wlan.owns_section(own), "{own}");
    }
    for other in [
        "uw_home",
        "uw_home_",
        "uw_home_7g",
        "uw_home_2g0",
        "uw_home_2gx",
        "uw_home_2_2g",
        "uw_homes_2g",
        "uw_mesh",
        "default_radio0",
    ] {
        assert!(!wlan.owns_section(other), "{other}");
    }
    // An id with an underscore doesn't claim another's sections.
    wlan.id = "home_2g".to_owned();
    assert!(wlan.owns_section("uw_home_2g_5g") && !wlan.owns_section("uw_home_2g"));
}

#[test]
fn wireless_rules() {
    let issues = issues_after(|c| {
        c.wlans[0].security = WlanSecurity::Wpa2;
        c.wlans[0].bands.push(Band::G6);
        c.wlans[1].passphrase = None;
        c.wlans[2].ssid = "x".repeat(33);
        c.wlans[2].bands = vec![];
        c.mesh.key = None;
        c.site.country = None;
        c.radio.bands[0].channel = Channel::Fixed(36);
        c.radio.bands[0].width = ChannelWidth::Mhz80;
        c.radio.bands.push(c.radio.bands[1].clone());
    });
    for (path, severity) in [
        ("wlans/home/security", Severity::Error),
        ("wlans/things/passphrase", Severity::Error),
        ("wlans/visitors/ssid", Severity::Error),
        ("wlans/visitors/bands", Severity::Error),
        ("mesh/key", Severity::Error),
        ("site/country", Severity::Warning),
        ("radio/bands/2.4 GHz/channel", Severity::Error),
        ("radio/bands/2.4 GHz/width", Severity::Error),
        ("radio/bands/5 GHz", Severity::Error),
    ] {
        assert!(has(&issues, path, severity), "{path}: {issues:?}");
    }
    let issues =
        issues_after(|c| c.wlans[1].nodes = super::wireless::NodeScope::Only(vec![NodeId::new(9)]));
    assert!(has(&issues, "wlans/things/nodes", Severity::Warning));
}

#[test]
fn radio_channels_and_widths_must_fit_their_band() {
    // Every UI-offered choice passes: 2.4 GHz channels 1–14 at 20 or 40 MHz, 5 GHz 132–144 at
    // 160 MHz, and 6 GHz's trailing channels at 320 MHz.
    let issues = issues_after(|c| {
        let two = &mut c.radio.bands[0];
        two.channel = Channel::Fixed(2);
        two.width = ChannelWidth::Mhz40;
        let five = &mut c.radio.bands[1];
        five.channel = Channel::Fixed(144);
        five.width = ChannelWidth::Mhz160;
        c.radio.bands.push(BandPolicy {
            band: Band::G6,
            channel: Channel::Fixed(233),
            width: ChannelWidth::Mhz320,
            tx_power: super::wireless::TxPower::Auto,
        });
    });
    assert!(
        !issues
            .iter()
            .any(|(path, severity)| path.starts_with("radio/bands") && *severity == Severity::Error),
        "{issues:?}"
    );
    // Channel 14 is accepted on 2.4 GHz, and the 6 GHz channel 2 too.
    let issues = issues_after(|c| {
        c.radio.bands[0].channel = Channel::Fixed(14);
        c.radio.bands.push(BandPolicy {
            band: Band::G6,
            channel: Channel::Fixed(2),
            width: ChannelWidth::Mhz20,
            tx_power: super::wireless::TxPower::Auto,
        });
    });
    assert!(
        !issues
            .iter()
            .any(|(path, severity)| path.starts_with("radio/bands") && *severity == Severity::Error),
        "{issues:?}"
    );
    // 2.4 GHz has no 80 MHz channels.
    let issues = issues_after(|c| {
        let policy = &mut c.radio.bands[0];
        policy.channel = Channel::Fixed(6);
        policy.width = ChannelWidth::Mhz80;
    });
    assert!(
        has(&issues, "radio/bands/2.4 GHz/width", Severity::Error),
        "{issues:?}"
    );
    // 5 GHz channel 32 is not one of its channels, and 320 MHz is wider than it has.
    let issues = issues_after(|c| {
        let policy = &mut c.radio.bands[1];
        policy.channel = Channel::Fixed(32);
        policy.width = ChannelWidth::Mhz20;
    });
    assert!(
        has(&issues, "radio/bands/5 GHz/channel", Severity::Error),
        "{issues:?}"
    );
    let issues = issues_after(|c| {
        let policy = &mut c.radio.bands[1];
        policy.channel = Channel::Fixed(36);
        policy.width = ChannelWidth::Mhz320;
    });
    assert!(
        has(&issues, "radio/bands/5 GHz/width", Severity::Error),
        "{issues:?}"
    );
    // 6 GHz channels step by 4 from 1: 230 isn't one.
    let issues = issues_after(|c| {
        c.radio.bands.push(BandPolicy {
            band: Band::G6,
            channel: Channel::Fixed(230),
            width: ChannelWidth::Mhz320,
            tx_power: super::wireless::TxPower::Auto,
        });
    });
    assert!(
        has(&issues, "radio/bands/6 GHz/channel", Severity::Error),
        "{issues:?}"
    );
    // The RF plan is checked the same way.
    let issues = issues_after(|c| {
        c.radio.plan.radios.push(super::wireless::PlannedRadio {
            node: NodeId::new(1),
            radio: "radio0".to_owned(),
            band: Band::G2,
            channel: 6,
            width: ChannelWidth::Mhz80,
            tx_power: super::wireless::TxPower::Auto,
        });
    });
    assert!(
        has(&issues, "radio/plan/radios/0/width", Severity::Error),
        "{issues:?}"
    );
}

fn error_paths(edit: impl FnOnce(&mut SiteConfig)) -> Vec<String> {
    let mut config = upgrade(fixture(SCHEMA_VERSION)).unwrap();
    edit(&mut config);
    validate(&config, &adopted())
        .into_iter()
        .filter(|issue| issue.severity == Severity::Error)
        .map(|issue| issue.path)
        .collect()
}

fn static_proto(ip: &str, gateway: &str) -> BackupProto {
    BackupProto::Static {
        address: ip.parse().unwrap(),
        gateway: gateway.parse().unwrap(),
        dns: vec![],
    }
}

fn backup_failover(ip: &str) -> Failover {
    Failover {
        link: BackupLink::Usb {
            device: "usb0".to_owned(),
        },
        proto: static_proto(ip, "192.0.2.1"),
    }
}

#[test]
fn failover_and_lines_do_not_overlap_other_subnets() {
    // The backup line's static subnet against a network.
    let paths = error_paths(|c| {
        c.wan.failover = Some(Failover {
            link: BackupLink::Usb {
                device: "usb0".to_owned(),
            },
            proto: static_proto("10.0.0.10/24", "10.0.0.1"),
        });
    });
    assert!(
        paths.contains(&"wan/failover/proto/address".to_owned()),
        "{paths:?}"
    );
    assert!(
        paths.contains(&"networks/lan/ipv4/address".to_owned()),
        "{paths:?}"
    );
    // A line's static uplink against a network.
    let paths = error_paths(|c| {
        c.wan.lines[0].proto = static_proto("10.0.30.10/24", "10.0.30.1");
    });
    assert!(
        paths.contains(&"wan/lines/1/proto/address".to_owned()),
        "{paths:?}"
    );
    // Against the failover line and the tunnel.
    let paths = error_paths(|c| {
        c.wan.failover = Some(backup_failover("10.0.20.10/24"));
        c.wan.lines[0].proto = static_proto("10.0.20.20/24", "10.0.20.1");
    });
    assert!(
        paths.contains(&"wan/failover/proto/address".to_owned())
            && paths.contains(&"wan/lines/1/proto/address".to_owned()),
        "{paths:?}"
    );
    let paths = error_paths(|c| {
        c.wan.lines[0].proto = static_proto("10.0.250.10/24", "10.0.250.1");
    });
    assert!(
        paths.contains(&"vpn/wireguard/address".to_owned())
            && paths.contains(&"wan/lines/1/proto/address".to_owned()),
        "{paths:?}"
    );
    let paths = error_paths(|c| {
        c.wan.failover = Some(Failover {
            link: BackupLink::Usb {
                device: "usb0".to_owned(),
            },
            proto: static_proto("10.0.250.10/24", "10.0.250.1"),
        });
    });
    assert!(
        paths.contains(&"vpn/wireguard/address".to_owned())
            && paths.contains(&"wan/failover/proto/address".to_owned()),
        "{paths:?}"
    );
    // Two lines' static uplinks against each other.
    let paths = error_paths(|c| {
        c.wan.lines[0].proto = static_proto("192.0.2.10/24", "192.0.2.1");
        let mut second = c.wan.lines[0].clone();
        second.id = 2;
        second.node = NodeId::new(1);
        second.vlan = 4092;
        second.proto = static_proto("192.0.2.20/24", "192.0.2.1");
        c.wan.lines.push(second);
    });
    assert!(
        paths.contains(&"wan/lines/2/proto/address".to_owned()),
        "{paths:?}"
    );
}

#[test]
fn a_site_without_lines_may_use_the_default_transit_space() {
    let paths = error_paths(|c| {
        c.wan.lines.clear();
        c.wan.transit = "172.31.255.0/24".parse().unwrap();
        let lan = c.networks[0].ipv4.as_mut().unwrap();
        lan.address = "172.31.0.1/16".parse().unwrap();
        lan.dhcp = None;
    });
    assert!(!paths.contains(&"wan/transit".to_owned()), "{paths:?}");
    assert!(
        !paths.contains(&"networks/lan/ipv4/address".to_owned()),
        "{paths:?}"
    );
    // Once a line exists, the transit must stay clear of that network again.
    let paths = error_paths(|c| {
        c.wan.transit = "172.31.255.0/24".parse().unwrap();
        let lan = c.networks[0].ipv4.as_mut().unwrap();
        lan.address = "172.31.0.1/16".parse().unwrap();
        lan.dhcp = None;
    });
    assert!(paths.contains(&"wan/transit".to_owned()), "{paths:?}");
    assert!(
        paths.contains(&"networks/lan/ipv4/address".to_owned()),
        "{paths:?}"
    );
}

#[test]
fn failover_and_networks_stay_clear_of_the_adoption_port() {
    let paths = error_paths(|c| {
        c.wan.failover = Some(Failover {
            link: BackupLink::Usb {
                device: "usb0".to_owned(),
            },
            proto: static_proto("192.168.1.50/24", "192.168.1.1"),
        });
    });
    assert!(
        paths.contains(&"wan/failover/proto/address".to_owned()),
        "{paths:?}"
    );
    let paths = error_paths(|c| {
        let lan = c.networks[0].ipv4.as_mut().unwrap();
        lan.address = "192.168.1.2/24".parse().unwrap();
        lan.dhcp = None;
    });
    assert!(
        paths.contains(&"networks/lan/ipv4/address".to_owned())
            && paths.contains(&"adoption_port".to_owned()),
        "{paths:?}"
    );
    // Without the adoption port the factory subnet is only a warning, not a conflict.
    let paths = error_paths(|c| {
        c.adoption_port = None;
        c.wan.failover = Some(Failover {
            link: BackupLink::Usb {
                device: "usb0".to_owned(),
            },
            proto: static_proto("192.168.1.50/24", "192.168.1.1"),
        });
    });
    assert!(
        !paths.contains(&"wan/failover/proto/address".to_owned()),
        "{paths:?}"
    );
    // A static WAN in the adoption port's subnet clashes too, on both sides.
    let paths = error_paths(|c| {
        c.wan.proto = WanProto::Static {
            address: "192.168.1.50/24".parse().unwrap(),
            gateway: "192.168.1.1".parse().unwrap(),
            dns: vec!["9.9.9.9".parse().unwrap()],
        };
    });
    assert!(
        paths.contains(&"wan/proto/address".to_owned())
            && paths.contains(&"adoption_port".to_owned()),
        "{paths:?}"
    );
    let paths = error_paths(|c| {
        c.adoption_port = None;
        c.wan.proto = WanProto::Static {
            address: "192.168.1.50/24".parse().unwrap(),
            gateway: "192.168.1.1".parse().unwrap(),
            dns: vec!["9.9.9.9".parse().unwrap()],
        };
    });
    assert!(
        !paths.contains(&"wan/proto/address".to_owned())
            && !paths.contains(&"adoption_port".to_owned()),
        "{paths:?}"
    );
}

#[test]
fn static_line_dns_is_not_warned_where_render_ignores_it() {
    let mut config = upgrade(fixture(SCHEMA_VERSION)).unwrap();
    config.wan.lines[0].proto = static_proto("192.0.2.10/24", "192.0.2.1");
    let issues = validate(&config, &adopted());
    assert!(
        !issues
            .iter()
            .any(|issue| issue.path == "wan/lines/1/proto/dns"),
        "{issues:?}"
    );
    // The WAN's static DNS still warns: its resolvers are rendered.
    config.wan.proto = WanProto::Static {
        address: "192.0.2.10/24".parse().unwrap(),
        gateway: "192.0.2.1".parse().unwrap(),
        dns: Vec::new(),
    };
    let issues = validate(&config, &adopted());
    assert!(
        issues
            .iter()
            .any(|issue| issue.path == "wan/proto/dns" && issue.severity == Severity::Warning),
        "{issues:?}"
    );
}

#[test]
fn transit_and_tunnel_are_pairwise_checked() {
    // Against the transit, from both sides.
    let paths = error_paths(|c| {
        c.wan.failover = Some(Failover {
            link: BackupLink::Usb {
                device: "usb0".to_owned(),
            },
            proto: static_proto("172.31.255.10/24", "172.31.255.1"),
        });
    });
    assert!(
        paths.contains(&"wan/transit".to_owned())
            && paths.contains(&"wan/failover/proto/address".to_owned()),
        "{paths:?}"
    );
    let paths = error_paths(|c| {
        c.wan.lines[0].proto = static_proto("172.31.255.10/24", "172.31.255.1");
    });
    assert!(paths.contains(&"wan/transit".to_owned()), "{paths:?}");
    let paths = error_paths(|c| {
        c.wan.transit = c.vpn.wireguard.as_ref().unwrap().address.trunc();
    });
    assert!(
        paths.contains(&"vpn/wireguard/address".to_owned())
            && paths.contains(&"wan/transit".to_owned()),
        "{paths:?}"
    );
}

#[test]
fn the_wired_backhaul_needs_a_vlan_of_its_own() {
    let taken = issues_after(|c| c.mesh.wired_vlan = c.networks[1].vlan.unwrap());
    assert!(has(&taken, "mesh/wired_vlan", Severity::Error), "{taken:?}");
    let out_of_range = issues_after(|c| c.mesh.wired_vlan = 4095);
    assert!(has(&out_of_range, "mesh/wired_vlan", Severity::Error));
    // Render reserves the wired backhaul's VLAN even with the mesh off.
    let off = issues_after(|c| {
        c.mesh.enabled = false;
        c.mesh.wired_vlan = 0;
    });
    assert!(has(&off, "mesh/wired_vlan", Severity::Error), "{off:?}");
    // The WAN may not take the wired backhaul's VLAN either.
    let wan = issues_after(|c| c.wan.vlan = Some(c.mesh.wired_vlan));
    assert!(has(&wan, "wan/vlan", Severity::Error), "{wan:?}");
    let wan_off = issues_after(|c| {
        c.mesh.enabled = false;
        c.wan.vlan = Some(c.mesh.wired_vlan);
    });
    assert!(has(&wan_off, "wan/vlan", Severity::Error), "{wan_off:?}");
}

#[test]
fn gateway_and_node_rules() {
    let issues = issues_after(|c| {
        c.wan.proto = WanProto::Pppoe {
            username: String::new(),
            password: None,
            service: Some(String::new()),
        };
        c.firewall.policies.push(c.firewall.policies[0].clone());
        c.firewall.policies.push(super::firewall::ZonePolicy {
            from: "lab".to_owned(),
            to: "lab".to_owned(),
            action: super::firewall::ZoneAction::Block,
        });
        c.nodes[0].hostname = Some("bad name".to_owned());
        c.nodes[1].raw[0].options.insert(
            "bad-option".to_owned(),
            super::node::RawValue::Option("a\nb".to_owned()),
        );
        c.nodes.push(super::node::NodeConfig::new(NodeId::new(7)));
    });
    for (path, severity) in [
        ("wan/proto/username", Severity::Error),
        ("wan/password", Severity::Error),
        ("wan/proto/service", Severity::Error),
        ("firewall/policies/1", Severity::Error),
        ("firewall/policies/2/from", Severity::Error),
        ("firewall/policies/2", Severity::Error),
        ("nodes/1/hostname", Severity::Error),
        ("nodes/2/raw/0/options/bad-option", Severity::Error),
        ("nodes/7", Severity::Warning),
    ] {
        assert!(has(&issues, path, severity), "{path}: {issues:?}");
    }
}

#[test]
fn the_diff_matches_list_items_by_key() {
    let before = sample();
    let mut after = before.clone();
    after.networks[1].vlan = Some(31);
    after.networks.swap(0, 2);
    after.wlans.remove(2);
    after.site.ntp_servers.push("pool.ntp.org".to_owned());
    after.nodes[1].radios[0].disabled = true;
    after
        .nodes
        .push(super::node::NodeConfig::new(NodeId::new(3)));
    let changes: Vec<_> = diff(&before, &after)
        .into_iter()
        .map(|change| (change.path.join("/"), change.op))
        .collect();
    assert_eq!(
        changes,
        [
            ("networks/iot/vlan".to_owned(), ChangeOp::Changed),
            (
                "nodes/2/radios/radio1/disabled".to_owned(),
                ChangeOp::Changed
            ),
            ("nodes/3".to_owned(), ChangeOp::Added),
            ("site/ntp_servers".to_owned(), ChangeOp::Changed),
            ("wlans/visitors".to_owned(), ChangeOp::Removed),
        ]
    );
    assert_eq!(diff(&before, &before), vec![]);
    let change = &diff(&before, &after)[0];
    assert_eq!(
        (change.before.clone(), change.after.clone()),
        (Some(json!(30)), Some(json!(31)))
    );
}

#[test]
fn serde_names() {
    assert_eq!(
        serde_json::to_value(Channel::Fixed(36)).unwrap(),
        json!({ "fixed": 36 })
    );
    assert_eq!(serde_json::to_value(Channel::Auto).unwrap(), json!("auto"));
    assert_eq!(
        serde_json::to_value(WlanSecurity::Wpa2Wpa3).unwrap(),
        json!("wpa2_wpa3")
    );
    assert_eq!(
        serde_json::to_value(super::revision::RevisionKind::Restore).unwrap(),
        json!("restore")
    );
}

#[test]
fn v7_documents_gain_steering_off_with_every_wlan_in_and_usteer_beside_wireless() {
    use super::{node::ManagedPackage, steering::SteeringProfile};
    let config = upgrade(fixture(7)).unwrap();
    assert_eq!(config.steering.profile, SteeringProfile::Off);
    assert!(config.wlans.iter().all(|w| w.roaming.steer));
    // The gateway has no `wireless` here, the AP does.
    assert!(!config.nodes[0].managed.contains(&ManagedPackage::Usteer));
    assert!(config.nodes[1].managed.contains(&ManagedPackage::Usteer));
}

#[test]
fn steering_warns_when_nothing_steers_or_one_ssid_is_split() {
    use super::steering::SteeringProfile;
    let none = issues_after(|c| {
        c.steering.profile = SteeringProfile::Balanced;
        for wlan in &mut c.wlans {
            wlan.roaming.steer = false;
        }
    });
    assert!(has(&none, "steering", Severity::Warning));
    let off = issues_after(|c| {
        for wlan in &mut c.wlans {
            wlan.roaming.steer = false;
        }
    });
    assert!(!has(&off, "steering", Severity::Warning));
    let split = issues_after(|c| {
        c.steering.profile = SteeringProfile::Conservative;
        let ssid = c.wlans[0].ssid.clone();
        c.wlans[1].ssid = ssid;
        c.wlans[1].roaming.steer = false;
    });
    let at = format!("wlans/{}/roaming", sample().wlans[1].id);
    assert!(has(&split, &at, Severity::Warning));
    assert!(!has(&split, "steering", Severity::Warning));
}
