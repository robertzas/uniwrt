//! The site as a file: an export imports back unchanged, onto the same controller or another
//! with the same nodes under other ids; secrets from the file, kept or missing; files refused.

use std::collections::BTreeMap;

use serde_json::{Value, json};
use uniwrt_core::{MacAddr, NodeId, RevisionId, Timestamp};
use zeroize::Zeroizing;

use super::{
    FileError, FileNode, Head, SecretSource, SiteFile, SiteImport, VERSION, exported_secrets,
    fill_secret, import::import,
};
use crate::{
    node::{Node, NodeMode, NodeRole},
    site::{
        SecretRef, SiteConfig,
        gateway::BackupProto,
        lines::{ApLine, Uplink},
        migrate::upgrade,
        node::RawValue,
        validate::{Severity, has_errors},
        wireless::{NodeScope, PlannedRadio, TxPower},
    },
    wifi::{Band, ChannelWidth},
};

const HOME: &str = "wlans/home/passphrase";
const THINGS: &str = "wlans/things/passphrase";
const MESH: &str = "mesh/key";
const WAN: &str = "wan/password";

fn head() -> SiteConfig {
    let mut site =
        upgrade(serde_json::from_str(include_str!("../../../fixtures/site/v11.json")).unwrap())
            .unwrap();
    // A raw secret, as brownfield import keeps a WireGuard key.
    site.nodes[1].raw[0].options.insert(
        "key".to_owned(),
        RawValue::Secret {
            secret: SecretRef::numbered(0xabc),
        },
    );
    site
}

fn node(id: i64, mac: u8, name: &str) -> Node {
    Node {
        id: NodeId::new(id),
        name: name.to_owned(),
        mac: MacAddr::new([0x02, 0, 0, 0, 0, mac]),
        board_name: "test,board".to_owned(),
        host: format!("10.0.0.{mac}"),
        port: 22,
        role: if id == 1 {
            NodeRole::Gateway
        } else {
            NodeRole::Ap
        },
        mode: NodeMode::Managed,
        created_at: Timestamp::from_unix_ms(0),
        updated_at: Timestamp::from_unix_ms(0),
    }
}

fn adopted() -> Vec<Node> {
    vec![node(1, 1, "gateway"), node(2, 2, "garden")]
}

fn values() -> BTreeMap<String, Zeroizing<String>> {
    [
        (HOME, "home passphrase"),
        (THINGS, "things passphrase"),
        (MESH, "mesh key 123"),
        (WAN, "pppoe-secret"),
        ("nodes/2/raw/0/key", "wg private key"),
    ]
    .into_iter()
    .map(|(path, value)| (path.to_owned(), Zeroizing::new(value.to_owned())))
    .collect()
}

fn exported(site: &SiteConfig, nodes: &[Node]) -> SiteFile {
    let file = SiteFile::new(
        RevisionId::new(7),
        site,
        nodes,
        Timestamp::from_unix_ms(1_000),
        "1.2.3",
        Some("armored".to_owned()),
    )
    .unwrap();
    // Through JSON, as a file travels.
    SiteFile::parse(serde_json::to_value(&file).unwrap()).unwrap()
}

fn sources(import: &SiteImport) -> Vec<(&str, SecretSource)> {
    import
        .preview
        .secrets
        .iter()
        .map(|secret| (secret.path.as_str(), secret.source))
        .collect()
}

#[test]
fn an_export_names_its_nodes_and_exports_their_secrets() {
    let mut site = head();
    // Overrides of a node no longer adopted can't be named: left out.
    let mut gone = site.nodes[1].clone();
    gone.node = NodeId::new(9);
    site.nodes.push(gone);
    let file = exported(&site, &adopted());
    assert_eq!(file.format, "uniwrt-site");
    assert_eq!(file.version, 1);
    assert_eq!(
        file.nodes
            .iter()
            .map(|n| (n.node, n.name.as_str()))
            .collect::<Vec<_>>(),
        [(NodeId::new(1), "gateway"), (NodeId::new(2), "garden")]
    );
    assert_eq!(file.config["nodes"].as_array().unwrap().len(), 2);
    let paths: Vec<String> = exported_secrets(&site, &adopted())
        .into_iter()
        .map(|(p, _)| p)
        .collect();
    assert_eq!(paths, [HOME, THINGS, MESH, WAN, "nodes/2/raw/0/key"]);
}

#[test]
fn an_export_imports_back_unchanged() {
    let head = head();
    let current = values();
    let at = Head {
        config: &head,
        values: &current,
    };
    // With its secrets, the same values keep their references.
    let with = import(exported(&head, &adopted()), Some(values()), at, &adopted()).unwrap();
    assert_eq!(with.site, head);
    assert!(with.values.is_empty());
    assert_eq!(with.preview.changes, []);
    assert!(!has_errors(&with.preview.issues));
    assert!(with.preview.file.opened && with.preview.file.secrets);
    assert!(sources(&with).iter().all(|(_, s)| *s == SecretSource::File));
    // Without them, every one is kept.
    let without = import(exported(&head, &adopted()), None, at, &adopted()).unwrap();
    assert_eq!(without.site, head);
    assert!(!without.preview.file.opened);
    assert!(
        sources(&without)
            .iter()
            .all(|(_, s)| *s == SecretSource::Kept)
    );
}

#[test]
fn another_controller_maps_the_nodes_by_mac() {
    let file = exported(&head(), &adopted());
    // A new host: the garden AP is node 5 there, the gateway isn't adopted, another AP is.
    let mut there = SiteConfig::defaults(None);
    let mut shed = head().nodes[0].clone();
    shed.node = NodeId::new(4);
    there.nodes.push(shed.clone());
    let nodes = [node(4, 4, "shed"), node(5, 2, "garden-ap")];
    let none = BTreeMap::new();
    let at = Head {
        config: &there,
        values: &none,
    };
    let imported = import(file, Some(values()), at, &nodes).unwrap();
    let ids: Vec<NodeId> = imported.site.nodes.iter().map(|n| n.node).collect();
    assert_eq!(ids, [NodeId::new(4), NodeId::new(5)]);
    assert_eq!(
        imported.site.nodes[0], shed,
        "the node the file doesn't name keeps its own"
    );
    assert_eq!(imported.preview.kept, [NodeId::new(4)]);
    let matches: Vec<(NodeId, Option<NodeId>)> = imported
        .preview
        .nodes
        .iter()
        .map(|m| (m.file_node, m.node))
        .collect();
    assert_eq!(
        matches,
        [
            (NodeId::new(1), None),
            (NodeId::new(2), Some(NodeId::new(5)))
        ]
    );
    // Every secret is new there: sealed from the file, the raw one under its node's new id.
    assert_eq!(
        sources(&imported),
        [
            (HOME, SecretSource::File),
            (THINGS, SecretSource::File),
            (MESH, SecretSource::File),
            (WAN, SecretSource::File),
            ("nodes/5/raw/0/key", SecretSource::File),
        ]
    );
    let raw = imported.site.secret("nodes/5/raw/0/key").unwrap();
    assert_eq!(imported.values[raw].as_str(), "wg private key");
    assert_eq!(imported.values.len(), 5);
    // No reference of the file survives: each is a placeholder with its value.
    for slot in imported.site.secrets() {
        if let Some(value) = slot.value {
            assert!(imported.values.contains_key(value), "{}", slot.path);
        }
    }
    assert!(
        imported
            .preview
            .changes
            .iter()
            .any(|c| c.path.first().is_some_and(|p| p == "wlans"))
    );
}

fn planned(node: i64, radio: &str) -> PlannedRadio {
    PlannedRadio {
        node: NodeId::new(node),
        radio: radio.to_owned(),
        band: Band::G2,
        channel: 6,
        width: ChannelWidth::Mhz20,
        tx_power: TxPower::Auto,
    }
}

#[test]
fn import_remaps_or_drops_every_node_reference() {
    let mut site = head();
    let (one, two) = (NodeId::new(1), NodeId::new(2));
    let line = |id, node| ApLine {
        id,
        node,
        vlan: 4090 + u16::from(id),
        uplink: Uplink::Usb {
            device: "usb0".to_owned(),
        },
        proto: BackupProto::Dhcp,
    };
    site.wlans[0].nodes = NodeScope::Only(vec![two, one]);
    site.wlans[1].nodes = NodeScope::Except(vec![two, one]);
    site.wan.lines = vec![line(1, two), line(2, one)];
    site.radio.plan.radios = vec![planned(2, "radio0"), planned(1, "radio1")];
    let file = exported(&site, &adopted());
    // The garden AP (file node 2) is adopted as node 5; file node 1 is unmatched.
    let mut there = SiteConfig::defaults(None);
    let mut shed = head().nodes[0].clone();
    shed.node = NodeId::new(4);
    there.nodes.push(shed);
    let nodes = [node(4, 4, "shed"), node(5, 2, "garden-ap")];
    let none = BTreeMap::new();
    let at = Head {
        config: &there,
        values: &none,
    };
    let imported = import(file, Some(values()), at, &nodes).unwrap();
    let new_node = NodeId::new(5);
    assert_eq!(
        imported.site.wlans[0].nodes,
        NodeScope::Only(vec![new_node])
    );
    assert_eq!(
        imported.site.wlans[1].nodes,
        NodeScope::Except(vec![new_node])
    );
    assert_eq!(
        imported
            .site
            .wan
            .lines
            .iter()
            .map(|l| (l.id, l.node))
            .collect::<Vec<_>>(),
        [(1, new_node)]
    );
    assert_eq!(
        imported
            .site
            .radio
            .plan
            .radios
            .iter()
            .map(|r| (r.node, r.radio.as_str()))
            .collect::<Vec<_>>(),
        [(new_node, "radio0")]
    );
    let overrides: Vec<NodeId> = imported.site.nodes.iter().map(|n| n.node).collect();
    assert_eq!(overrides, [NodeId::new(4), new_node]);
    assert!(
        !has_errors(&imported.preview.issues),
        "{:?}",
        imported.preview.issues
    );
}

#[test]
fn an_export_names_every_node_referenced_by_the_document() {
    let mut site = head();
    // Drop the garden's overrides: it is only referenced by WLAN scopes, lines and RF plans.
    site.nodes.retain(|entry| entry.node != NodeId::new(2));
    site.wlans[0].nodes = NodeScope::Only(vec![NodeId::new(1), NodeId::new(2)]);
    site.wlans[1].nodes = NodeScope::Except(vec![NodeId::new(2)]);
    site.wan.lines = vec![ApLine {
        id: 1,
        node: NodeId::new(2),
        vlan: 4093,
        uplink: Uplink::Usb {
            device: "usb0".to_owned(),
        },
        proto: BackupProto::Dhcp,
    }];
    site.radio.plan.radios = vec![planned(2, "radio0"), planned(1, "radio0")];
    let file = exported(&site, &adopted());
    let named: Vec<(NodeId, &str)> = file
        .nodes
        .iter()
        .map(|n| (n.node, n.name.as_str()))
        .collect();
    assert_eq!(
        named,
        [(NodeId::new(1), "gateway"), (NodeId::new(2), "garden")]
    );
}

#[test]
fn a_legacy_file_that_omits_referenced_nodes_keeps_their_references() {
    let file = SiteFile::parse(
        serde_json::from_str(include_str!(
            "../../../fixtures/site-file/legacy-v1-referenced-only.json"
        ))
        .unwrap(),
    )
    .unwrap();
    // Older releases named only nodes with overrides; node 2 is only referenced.
    assert_eq!(file.nodes.len(), 1);
    let head = head();
    let mut current = values();
    current.insert(
        "wan/lines/1/passphrase".to_owned(),
        Zeroizing::new("line passphrase".to_owned()),
    );
    current.insert(
        "services/ddns/home/secret".to_owned(),
        Zeroizing::new("ddns-token".to_owned()),
    );
    let at = Head {
        config: &head,
        values: &current,
    };
    let imported = import(file, Some(current.clone()), at, &adopted()).unwrap();
    assert_eq!(
        imported.site.wlans[1].nodes,
        NodeScope::Except(vec![NodeId::new(2)])
    );
    assert_eq!(
        imported.site.wlans[2].nodes,
        NodeScope::Only(vec![NodeId::new(1), NodeId::new(2)])
    );
    assert_eq!(imported.site.wan.lines[0].node, NodeId::new(2));
    assert!(
        imported
            .site
            .radio
            .plan
            .radios
            .iter()
            .any(|radio| radio.node == NodeId::new(2) && radio.radio == "radio1")
    );
    assert!(
        !has_errors(&imported.preview.issues),
        "{:?}",
        imported.preview.issues
    );
}

#[test]
fn a_node_the_file_only_references_keeps_the_head_s_overrides() {
    let mut site = head();
    site.nodes.retain(|entry| entry.node != NodeId::new(2));
    site.wlans[1].nodes = NodeScope::Except(vec![NodeId::new(2)]);
    site.wlans[2].nodes = NodeScope::Only(vec![NodeId::new(1), NodeId::new(2)]);
    let file = exported(&site, &adopted());
    assert!(
        file.nodes.iter().any(|entry| entry.node == NodeId::new(2)),
        "the referenced node is named for its MAC"
    );
    let mut there = head();
    there.nodes[1].hostname = Some("custom-b".to_owned());
    let none = BTreeMap::new();
    let at = Head {
        config: &there,
        values: &none,
    };
    let imported = import(file, None, at, &adopted()).unwrap();
    assert_eq!(imported.preview.kept, [NodeId::new(2)]);
    let kept = imported
        .site
        .nodes
        .iter()
        .find(|entry| entry.node == NodeId::new(2))
        .unwrap();
    assert_eq!(kept.hostname.as_deref(), Some("custom-b"));
    assert_eq!(
        imported.site.wlans[1].nodes,
        NodeScope::Except(vec![NodeId::new(2)])
    );
    assert!(
        !has_errors(&imported.preview.issues),
        "{:?}",
        imported.preview.issues
    );
}

#[test]
fn an_export_drops_references_to_nodes_it_cannot_name() {
    let mut site = head();
    site.wlans[0].nodes = NodeScope::Only(vec![NodeId::new(1), NodeId::new(9)]);
    site.radio.plan.radios = vec![planned(9, "radio0")];
    let file = exported(&site, &adopted());
    let config: SiteConfig = serde_json::from_value(file.config).unwrap();
    assert_eq!(config.wlans[0].nodes, NodeScope::Only(vec![NodeId::new(1)]));
    assert_eq!(config.radio.plan.radios, Vec::new());
}

#[test]
fn missing_secrets_are_cleared_and_can_be_given() {
    let file = exported(&head(), &adopted());
    let mut there = head();
    there.wlans[0].passphrase = None;
    there.wan = SiteConfig::defaults(None).wan;
    let none = BTreeMap::new();
    let at = Head {
        config: &there,
        values: &none,
    };
    let mut imported = import(file, None, at, &adopted()).unwrap();
    assert_eq!(
        sources(&imported),
        [
            (HOME, SecretSource::Missing),
            (THINGS, SecretSource::Kept),
            (MESH, SecretSource::Kept),
            (WAN, SecretSource::Missing),
            ("nodes/2/raw/0/key", SecretSource::Kept),
        ]
    );
    assert_eq!(imported.site.wlans[0].passphrase, None);
    let errors: Vec<&str> = imported
        .preview
        .issues
        .iter()
        .filter(|i| i.severity == Severity::Error)
        .map(|i| i.path.as_str())
        .collect();
    assert!(errors.contains(&HOME), "{errors:?}");
    // Too short for Wi-Fi, then right.
    let short = fill_secret(&mut imported, HOME, Zeroizing::new("short".to_owned()));
    assert_eq!(short.unwrap_err().path, HOME);
    fill_secret(
        &mut imported,
        HOME,
        Zeroizing::new("long enough".to_owned()),
    )
    .unwrap();
    let placeholder = imported.site.secret(HOME).unwrap();
    assert_eq!(imported.values[placeholder].as_str(), "long enough");
    assert_eq!(sources(&imported)[0], (HOME, SecretSource::File));
    // The preview was refreshed: the passphrase's error is gone and its change is shown.
    assert!(
        !imported
            .preview
            .issues
            .iter()
            .any(|i| i.path == HOME && i.severity == Severity::Error),
        "{:?}",
        imported.preview.issues
    );
    assert!(
        imported
            .preview
            .changes
            .iter()
            .any(|c| c.path.first().is_some_and(|p| p == "wlans")),
        "{:?}",
        imported.preview.changes
    );
    assert!(
        fill_secret(
            &mut imported,
            "wlans/nope/passphrase",
            Zeroizing::new("long enough".to_owned())
        )
        .is_err()
    );
}

#[test]
fn a_missing_raw_secret_can_be_filled() {
    let mut site = head();
    let old = site.nodes[1].raw[0].options.remove("key").unwrap();
    site.nodes[1].raw[0]
        .options
        .insert("pre_shared_key".to_owned(), old);
    let file = exported(&site, &adopted());
    assert!(
        exported_secrets(&site, &adopted())
            .iter()
            .any(|(path, _)| path == "nodes/2/raw/0/pre_shared_key")
    );
    let mut there = head();
    there.nodes[1].raw[0].options.remove("key");
    let none = BTreeMap::new();
    let at = Head {
        config: &there,
        values: &none,
    };
    let mut imported = import(file, None, at, &adopted()).unwrap();
    assert_eq!(
        sources(&imported).last(),
        Some(&("nodes/2/raw/0/pre_shared_key", SecretSource::Missing))
    );
    assert!(
        !imported.site.nodes[1].raw[0]
            .options
            .contains_key("pre_shared_key")
    );
    assert!(
        fill_secret(
            &mut imported,
            "nodes/2/raw/9/pre_shared_key",
            Zeroizing::new("new shared value".to_owned())
        )
        .is_err()
    );
    fill_secret(
        &mut imported,
        "nodes/2/raw/0/pre_shared_key",
        Zeroizing::new("new shared value".to_owned()),
    )
    .unwrap();
    let secret = imported
        .site
        .secret("nodes/2/raw/0/pre_shared_key")
        .unwrap();
    assert_eq!(imported.values[secret].as_str(), "new shared value");
    assert!(matches!(
        imported.site.nodes[1].raw[0].options.get("pre_shared_key"),
        Some(RawValue::Secret { .. })
    ));
    assert_eq!(
        sources(&imported).last(),
        Some(&("nodes/2/raw/0/pre_shared_key", SecretSource::File))
    );
    assert!(
        !has_errors(&imported.preview.issues),
        "{:?}",
        imported.preview.issues
    );
    assert!(
        fill_secret(
            &mut imported,
            "nodes/2/raw/0/pre_shared_key",
            Zeroizing::new("a\nb".to_owned())
        )
        .is_err()
    );
}

#[test]
fn a_legacy_file_s_plain_secret_raw_options_are_sealed() {
    let file = SiteFile::parse(
        serde_json::from_str(include_str!(
            "../../../fixtures/site-file/legacy-v1-plain-secrets.json"
        ))
        .unwrap(),
    )
    .unwrap();
    let head = head();
    let none = BTreeMap::new();
    let at = Head {
        config: &head,
        values: &none,
    };
    let imported = import(file, None, at, &adopted()).unwrap();
    assert!(
        !has_errors(&imported.preview.issues),
        "{:?}",
        imported.preview.issues
    );
    let token = match &imported.site.nodes[0].raw[0].options["token"] {
        RawValue::Secret { secret } => secret,
        other => panic!("token isn't sealed: {other:?}"),
    };
    assert_eq!(imported.values[token].as_str(), "tok-123");
    let community = match &imported.site.nodes[1].raw[0].options["community"] {
        RawValue::Secret { secret } => secret,
        other => panic!("community isn't sealed: {other:?}"),
    };
    assert_eq!(imported.values[community].as_str(), "public private");
    let listed = sources(&imported);
    assert!(
        listed.contains(&("nodes/1/raw/0/token", SecretSource::File)),
        "{listed:?}"
    );
    assert!(
        listed.contains(&("nodes/2/raw/0/community", SecretSource::File)),
        "{listed:?}"
    );
}

#[test]
fn a_raw_secret_without_a_value_goes() {
    let file = exported(&head(), &adopted());
    let mut there = head();
    there.nodes[1].raw[0].options.remove("key");
    let none = BTreeMap::new();
    let at = Head {
        config: &there,
        values: &none,
    };
    let imported = import(file, None, at, &adopted()).unwrap();
    assert!(!imported.site.nodes[1].raw[0].options.contains_key("key"));
    assert_eq!(
        sources(&imported)[4],
        ("nodes/2/raw/0/key", SecretSource::Missing)
    );
}

#[test]
fn a_bad_value_in_the_file_is_an_error() {
    let file = exported(&head(), &adopted());
    let mut bad = values();
    bad.insert(MESH.to_owned(), Zeroizing::new("short".to_owned()));
    let head = head();
    let none = BTreeMap::new();
    let at = Head {
        config: &head,
        values: &none,
    };
    let imported = import(file, Some(bad), at, &adopted()).unwrap();
    assert!(
        imported
            .preview
            .issues
            .iter()
            .any(|i| i.path == MESH && i.severity == Severity::Error)
    );
    assert_eq!(imported.site.mesh.key, None);
}

#[test]
fn the_file_s_references_never_meet_the_vault_s() {
    // A hand-written file whose references are placeholders and the head's, swapped.
    let head = head();
    let mut site = head.clone();
    site.wlans[0].passphrase = head.wlans[1].passphrase.clone();
    site.wlans[1].passphrase = Some(SecretRef::numbered(1));
    site.mesh.key = head.wlans[0].passphrase.clone();
    let none = BTreeMap::new();
    let at = Head {
        config: &head,
        values: &none,
    };
    let imported = import(exported(&site, &adopted()), None, at, &adopted()).unwrap();
    // Each slot keeps what the head holds at its path, whatever the file named.
    assert_eq!(imported.site, head);
}

#[test]
fn files_it_can_t_read_are_refused() {
    let file = serde_json::to_value(exported(&head(), &adopted())).unwrap();
    let with = |edit: fn(&mut Value)| {
        let mut file = file.clone();
        edit(&mut file);
        SiteFile::parse(file)
    };
    assert!(matches!(
        SiteFile::parse(json!({"schema": 11})),
        Err(FileError::NotSiteFile)
    ));
    assert!(matches!(
        with(|f| f["version"] = 2.into()),
        Err(FileError::TooNew(2))
    ));
    assert!(matches!(
        with(|f| f["nodes"] = 1.into()),
        Err(FileError::Invalid(_))
    ));
    let none = BTreeMap::new();
    let head = head();
    let at = Head {
        config: &head,
        values: &none,
    };
    let newer = with(|f| f["config"]["schema"] = 99.into()).unwrap();
    assert!(matches!(
        import(newer, None, at, &adopted()),
        Err(FileError::Schema(_))
    ));
    let mut twice = exported(&head, &adopted());
    twice.nodes.push(FileNode {
        node: NodeId::new(3),
        ..twice.nodes[0].clone()
    });
    assert!(matches!(
        import(twice, None, at, &adopted()),
        Err(FileError::DuplicateMac(_))
    ));
}

#[test]
fn an_older_schema_is_upgraded() {
    let mut file = exported(&head(), &adopted());
    file.config = serde_json::from_str(include_str!("../../../fixtures/site/v1.json")).unwrap();
    file.nodes.clear();
    let head = head();
    let none = BTreeMap::new();
    let at = Head {
        config: &head,
        values: &none,
    };
    let imported = import(file, None, at, &adopted()).unwrap();
    assert_eq!(imported.preview.file.schema, 1);
    assert_eq!(imported.site.schema, crate::site::SCHEMA_VERSION);
}

#[test]
fn missing_vpn_keys_are_made_on_accept() {
    use crate::site::vpn::{Endpoint, Peer, PeerRole, WireGuard};

    let mut site = head();
    let mut server = WireGuard::new(Endpoint::Host {
        host: "vpn.example.com".to_owned(),
    });
    server.private_key = Some(SecretRef::numbered(0xa1));
    server.public_key = Some("HIgo9xNzJMWLKASShiTqIybxZ0U3wGLiUeJ1PKf8ykw=".to_owned());
    server.peers.push(Peer {
        id: "phone".to_owned(),
        name: "Phone".to_owned(),
        enabled: true,
        address: std::net::Ipv4Addr::new(10, 0, 250, 2),
        public_key: "gN65BkIKy1eCE9pP1wdc8ROUtkHLF2PfAqYdyYBz6EA=".to_owned(),
        private_key: Some(SecretRef::numbered(0xa2)),
        preshared_key: Some(SecretRef::numbered(0xa3)),
        role: PeerRole::Client { full_tunnel: true },
    });
    site.vpn.wireguard = Some(server);
    let file = exported(&site, &adopted());
    // Another site without a VPN, and no values: the keys can't be kept.
    let none = BTreeMap::new();
    let at = Head {
        config: &head(),
        values: &none,
    };
    let imported = import(file, None, at, &adopted()).unwrap();
    let vpn: Vec<_> = sources(&imported)
        .into_iter()
        .filter(|(path, _)| path.starts_with("vpn/"))
        .collect();
    assert_eq!(
        vpn,
        [
            ("vpn/wireguard/private_key", SecretSource::Generated),
            (
                "vpn/wireguard/peers/phone/private_key",
                SecretSource::Missing
            ),
            (
                "vpn/wireguard/peers/phone/preshared_key",
                SecretSource::Generated
            ),
        ]
    );
    // Cleared, for the accept to make; a key it makes is no error.
    let server = imported.site.vpn.wireguard.as_ref().unwrap();
    assert_eq!(server.private_key, None);
    assert_eq!(server.peers[0].private_key, None);
    assert_eq!(server.peers[0].preshared_key, None);
    assert!(
        !has_errors(&imported.preview.issues),
        "{:?}",
        imported.preview.issues
    );
}

/// The file of every format version, `FILES[n - 1]` for version n: frozen (D-152). A new format
/// version adds its file here.
const FILES: [&str; VERSION as usize] = [include_str!("../../../fixtures/site-file/v1.json")];

/// Site files from 1.0 on import on every later 1.x (D-152): the file of every format version
/// still imports onto the nodes it names.
#[test]
fn the_file_of_every_format_version_still_imports() {
    let head = head();
    let current = values();
    for (version, text) in (1..).zip(FILES) {
        let file = SiteFile::parse(serde_json::from_str(text).unwrap()).unwrap();
        let at = Head {
            config: &head,
            values: &current,
        };
        let imported = import(file, None, at, &adopted())
            .unwrap_or_else(|err| panic!("v{version} doesn't import: {err}"));
        assert!(
            !has_errors(&imported.preview.issues),
            "v{version}: {:?}",
            imported.preview.issues
        );
        assert_eq!(
            imported.site.nodes.len(),
            head.nodes.len(),
            "v{version}'s nodes"
        );
    }
}
