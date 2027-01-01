//! Raw sections' removals, unset options and matched anonymous sections (D-143): their
//! validation and the v19 migration.

use std::collections::BTreeSet;

use serde_json::Value;
use uniwrt_core::NodeId;

use super::{
    SecretRef, SiteConfig,
    migrate::upgrade,
    node::{RawSection, RawValue},
    validate::{Severity, validate},
};

fn fixture(version: u32) -> SiteConfig {
    let text = match version {
        18 => include_str!("../../fixtures/site/v18.json"),
        _ => include_str!("../../fixtures/site/v19.json"),
    };
    upgrade(serde_json::from_str::<Value>(text).unwrap()).unwrap()
}

/// The raw sections' errors after the first node's are `raw`, by path.
fn errors_with(raw: Vec<RawSection>) -> Vec<String> {
    let mut config = fixture(19);
    config.nodes[0].raw = raw;
    let nodes: BTreeSet<NodeId> = [NodeId::new(1), NodeId::new(2)].into();
    validate(&config, &nodes)
        .into_iter()
        .filter(|issue| issue.path.contains("/raw/"))
        .inspect(|issue| assert_eq!(issue.severity, Severity::Error, "{issue:?}"))
        .map(|issue| issue.path)
        .collect()
}

fn one(value: &str) -> RawValue {
    RawValue::Option(value.to_owned())
}

#[test]
fn v19_adds_nothing_to_remove_unset_or_match() {
    let config = fixture(18);
    assert!(
        config
            .nodes
            .iter()
            .flat_map(|n| &n.raw)
            .all(|raw| { raw.unset.is_empty() && !raw.remove && raw.matching.is_empty() })
    );
}

#[test]
fn any_package_may_be_patched_without_a_warning() {
    let mut luci = RawSection::new("luci", "core", Some("main".to_owned()));
    luci.options.insert("lang".to_owned(), one("en"));
    assert_eq!(errors_with(vec![luci]), Vec::<String>::new());
}

#[test]
fn secret_named_options_must_be_sealed() {
    let mut plain = RawSection::new("network", "interface", None);
    plain.options.insert("token".to_owned(), one("tok-123"));
    plain
        .options
        .insert("pre_shared_key".to_owned(), one("shared"));
    plain.options.insert("community".to_owned(), one("public"));
    plain.options.insert(
        "passphrase".to_owned(),
        RawValue::List(vec!["one".to_owned(), "two".to_owned()]),
    );
    assert_eq!(
        errors_with(vec![plain]),
        [
            "nodes/1/raw/0/options/community",
            "nodes/1/raw/0/options/passphrase",
            "nodes/1/raw/0/options/pre_shared_key",
            "nodes/1/raw/0/options/token"
        ]
    );

    let secret = SecretRef::numbered(0xabc);
    let mut sealed = RawSection::new("network", "interface", None);
    sealed.options.insert(
        "token".to_owned(),
        RawValue::Secret {
            secret: secret.clone(),
        },
    );
    sealed.options.insert(
        "passphrase".to_owned(),
        RawValue::Secret {
            secret: secret.clone(),
        },
    );
    sealed
        .options
        .insert("community".to_owned(), RawValue::Secret { secret });
    assert_eq!(errors_with(vec![sealed.clone()]), Vec::<String>::new());
    // The sealed section saves and imports back unchanged; an invalid reference doesn't read.
    let json = serde_json::to_value(&sealed).unwrap();
    assert_eq!(
        serde_json::from_value::<RawSection>(json.clone()).unwrap(),
        sealed
    );
    let mut bad = json;
    bad["options"]["token"]["secret"] = serde_json::json!("config/short");
    assert!(serde_json::from_value::<RawSection>(bad).is_err());
}

#[test]
fn empty_raw_options_and_lists_are_rejected() {
    let mut empty = RawSection::new("network", "route", None);
    empty.options.insert("target".to_owned(), one(""));
    empty
        .options
        .insert("gateway".to_owned(), RawValue::List(Vec::new()));
    assert_eq!(
        errors_with(vec![empty]),
        [
            "nodes/1/raw/0/options/gateway",
            "nodes/1/raw/0/options/target"
        ]
    );
}

#[test]
fn removals_unsets_and_matches_are_checked() {
    let mut both = RawSection::new("network", "route", None);
    (both.merge, both.remove) = (true, true);
    let mut named = RawSection::new("network", "interface", Some("guest".to_owned()));
    named.remove = true;
    named.options.insert("proto".to_owned(), one("static"));
    let mut unmerged = RawSection::new("network", "interface", Some("lan".to_owned()));
    unmerged.unset.insert("mtu".to_owned());
    let mut twice = RawSection::new("network", "interface", Some("lan".to_owned()));
    twice.merge = true;
    twice.options.insert("mtu".to_owned(), one("1400"));
    twice
        .unset
        .extend(["mtu".to_owned(), "bad-name".to_owned()]);
    let mut added = RawSection::new("network", "route", None);
    added
        .matching
        .insert("target".to_owned(), one("10.0.0.0/8"));
    let mut secret = RawSection::new("wireless", "wifi-iface", None);
    secret.merge = true;
    secret.matching.insert("key".to_owned(), one("hunter22"));
    secret.matching.insert("ssid".to_owned(), one("a\nb"));
    secret.matching.insert("token".to_owned(), one("tok"));
    secret
        .matching
        .insert("passphrase".to_owned(), one("phrase"));
    let mut fine = RawSection::new("firewall", "rule", None);
    fine.remove = true;
    fine.matching.insert("src".to_owned(), one("wan"));
    assert_eq!(
        errors_with(vec![both, named, unmerged, twice, added, secret, fine]),
        [
            "nodes/1/raw/0",
            "nodes/1/raw/1/options",
            "nodes/1/raw/2/unset/mtu",
            "nodes/1/raw/3/unset/bad-name",
            "nodes/1/raw/3/unset/mtu",
            "nodes/1/raw/4/matching",
            "nodes/1/raw/5/matching/key",
            "nodes/1/raw/5/matching/passphrase",
            "nodes/1/raw/5/matching/ssid",
            "nodes/1/raw/5/matching/token",
        ]
    );
}
