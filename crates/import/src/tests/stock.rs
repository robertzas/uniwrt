//! OpenWrt's stock configs (`crates/uci/fixtures/openwrt/`): 24.10's and 25.12's on a PC
//! router, and the hwsim lab's gateway with its radios.

use insta::assert_snapshot;

use crate::Fate;
use uniwrt_model::{
    node::NodeRole,
    site::{SiteConfig, node::RawValue},
};

use super::{
    Found, assert_lossless, parse, rendered, run, summary,
    support::{GATEWAY, gateway_facts, x86_facts},
};

#[macro_export]
macro_rules! release {
    ($release:literal) => {
        parse(&[
            (
                "system",
                include_str!(concat!(
                    "../../../uci/fixtures/openwrt/",
                    $release,
                    "/system"
                )),
            ),
            (
                "network",
                include_str!(concat!(
                    "../../../uci/fixtures/openwrt/",
                    $release,
                    "/network"
                )),
            ),
            (
                "dhcp",
                include_str!(concat!("../../../uci/fixtures/openwrt/", $release, "/dhcp")),
            ),
            (
                "firewall",
                include_str!(concat!(
                    "../../../uci/fixtures/openwrt/",
                    $release,
                    "/firewall"
                )),
            ),
        ])
    };
}

fn stock_gateway(packages: std::collections::BTreeMap<String, uniwrt_uci::Package>) -> String {
    let found = [Found {
        node: GATEWAY,
        role: NodeRole::Gateway,
        facts: x86_facts(),
        packages,
    }];
    let import = run(&SiteConfig::defaults(None), &found);
    assert_lossless(&import);
    let lan = &import.site.networks[0];
    assert_eq!(
        lan.ipv4.as_ref().unwrap().address.to_string(),
        "192.168.1.1/24"
    );
    summary(&import)
}

#[test]
fn openwrt_24_10_imports() {
    assert_snapshot!("stock_24_10", stock_gateway(release!("24.10")));
}

#[test]
fn openwrt_25_12_imports() {
    assert_snapshot!("stock_25_12", stock_gateway(release!("25.12")));
}

#[test]
fn the_hwsim_gateway_imports() {
    let found = [hwsim_gateway(NodeRole::Gateway)];
    let import = run(&SiteConfig::defaults(None), &found);
    assert_lossless(&import);
    assert_snapshot!("hwsim_gateway", summary(&import));
}

#[test]
fn anonymous_rendered_singletons_import_without_duplicates() {
    let mut packages = release!("25.12");
    let system = include_str!("../../../uci/fixtures/openwrt/25.12/system")
        .replace("config timeserver 'ntp'", "config timeserver")
        .replacen(
            "option enabled '1'",
            "option enabled '1'\n\toption kept_note 'yes'",
            1,
        );
    packages.extend(parse(&[("system", &system)]));
    packages.extend(parse(&[
        (
            "usteer",
            "config usteer\n\toption network 'lan'\n\toption vendor_knob '1'\n",
        ),
        (
            "mdns_repeater",
            "config mdns_repeater\n\toption note 'kept'\n",
        ),
        (
            "dropbear",
            "config dropbear\n\toption enable '1'\n\toption Port '22'\n\
             \toption BannerFile '/etc/banner'\n",
        ),
    ]));
    let found = [Found {
        node: GATEWAY,
        role: NodeRole::Gateway,
        facts: x86_facts(),
        packages,
    }];
    let import = run(&SiteConfig::defaults(None), &found);
    let node = &import.nodes[0];
    assert!(node.issues.is_empty(), "{:?}", node.issues);
    let raw = &import.site.nodes[0].raw;
    assert!(
        raw.iter().all(|raw| {
            raw.merge
                || !matches!(
                    raw.kind.as_str(),
                    "usteer" | "dropbear" | "mdns_repeater" | "timeserver"
                )
        }),
        "anonymous singletons are merged, not kept whole: {raw:#?}"
    );
    let rendered = rendered(&import, &found[0]);
    let count = |package: &str, kind: &str| rendered[package].sections_of(kind).count();
    assert_eq!(count("usteer", "usteer"), 1);
    assert_eq!(count("mdns_repeater", "mdns_repeater"), 1);
    assert_eq!(count("dropbear", "dropbear"), 1);
    assert_eq!(count("system", "timeserver"), 1);
    assert_eq!(
        rendered["usteer"]
            .sections_of("usteer")
            .next()
            .unwrap()
            .option("vendor_knob"),
        Some("1")
    );
    assert_eq!(
        rendered["dropbear"]
            .sections_of("dropbear")
            .next()
            .unwrap()
            .option("BannerFile"),
        Some("/etc/banner")
    );
    assert_eq!(
        rendered["system"]
            .sections_of("timeserver")
            .next()
            .unwrap()
            .option("kept_note"),
        Some("yes")
    );
}

#[test]
fn secret_named_options_are_sealed_and_render_back() {
    let mut packages = release!("25.12");
    let network = format!(
        "{}config route 'leak'\n\toption target '10.9.0.0/16'\n\toption token 'tok-123'\n\toption passphrase 'phrase-123'\n",
        include_str!("../../../uci/fixtures/openwrt/25.12/network")
    );
    packages.extend(parse(&[("network", &network)]));
    let found = [Found {
        node: GATEWAY,
        role: NodeRole::Gateway,
        facts: x86_facts(),
        packages,
    }];
    let import = run(&SiteConfig::defaults(None), &found);
    assert_lossless(&import);
    let raw = &import.site.nodes[0].raw;
    let sealed: Vec<_> = raw
        .iter()
        .flat_map(|r| &r.options)
        .filter_map(|(name, value)| match value {
            RawValue::Secret { secret } => Some((name.as_str(), import.secrets[secret].as_str())),
            _ => None,
        })
        .collect();
    assert_eq!(sealed, [("passphrase", "phrase-123"), ("token", "tok-123")]);
    assert!(
        raw.iter()
            .flat_map(|r| r.options.values())
            .all(|v| !matches!(v, RawValue::Option(v) if v.contains("tok-123") || v.contains("phrase-123"))),
        "no secret-named option stays in plain text"
    );
    let network = &rendered(&import, &found[0])["network"];
    let route = network
        .sections
        .iter()
        .find(|s| s.name.as_deref() == Some("leak"))
        .unwrap();
    assert_eq!(route.option("token"), Some("tok-123"));
    assert_eq!(route.option("passphrase"), Some("phrase-123"));
}

#[test]
fn secret_named_list_options_are_refused_by_import() {
    let mut packages = release!("25.12");
    let network = format!(
        "{}config route 'leak'\n\toption target '10.9.0.0/16'\n\tlist token 'tok-1'\n\tlist token 'tok-2'\n",
        include_str!("../../../uci/fixtures/openwrt/25.12/network")
    );
    packages.extend(parse(&[("network", &network)]));
    let found = [Found {
        node: GATEWAY,
        role: NodeRole::Gateway,
        facts: x86_facts(),
        packages,
    }];
    let import = run(&SiteConfig::defaults(None), &found);
    let issues = &import.nodes[0].issues;
    assert!(
        issues
            .iter()
            .any(|issue| issue.path.contains("token") && issue.message.contains("list")),
        "{issues:?}"
    );
    assert!(
        import
            .site
            .nodes
            .iter()
            .flat_map(|node| &node.raw)
            .flat_map(|raw| &raw.options)
            .all(|(name, _)| name != "token"),
        "the secret list is not kept in plain text"
    );
}

#[test]
fn a_posix_only_system_timezone_maps_back_to_its_iana_zone() {
    let mut packages = release!("25.12");
    let system = include_str!("../../../uci/fixtures/openwrt/25.12/system")
        .replace(
            "option timezone 'GMT0'",
            "option timezone 'CET-1CEST,M3.5.0,M10.5.0/3'",
        )
        .replace("\toption zonename 'UTC'\n", "");
    packages.extend(parse(&[("system", &system)]));
    let found = [Found {
        node: GATEWAY,
        role: NodeRole::Gateway,
        facts: x86_facts(),
        packages,
    }];
    let import = run(&SiteConfig::defaults(None), &found);
    assert_lossless(&import);
    assert_eq!(import.site.site.timezone, "Europe/Berlin");
}

#[test]
fn reserved_import_interfaces_stay_raw_instead_of_becoming_networks() {
    let mut packages = release!("25.12");
    let network = format!(
        "{}config interface 'wanl9'\n\toption device 'br-lan'\n\toption proto 'static'\n\tlist ipaddr '192.168.50.1/24'\n\nconfig interface 'uw_custom'\n\toption device 'br-lan'\n\toption proto 'static'\n\tlist ipaddr '192.168.60.1/24'\n",
        include_str!("../../../uci/fixtures/openwrt/25.12/network")
    );
    packages.extend(parse(&[("network", &network)]));
    let found = [Found {
        node: GATEWAY,
        role: NodeRole::Gateway,
        facts: x86_facts(),
        packages,
    }];
    let import = run(&SiteConfig::defaults(None), &found);
    assert_lossless(&import);
    let ids: Vec<_> = import.site.networks.iter().map(|n| n.id.as_str()).collect();
    assert_eq!(ids, ["lan"]);
    for name in ["wanl9", "uw_custom"] {
        assert!(
            import.nodes[0].sections.iter().any(|section| {
                section.package == "network"
                    && section.kind == "interface"
                    && section.name.as_deref() == Some(name)
                    && section.fate == Fate::Raw
            }),
            "{name} stays raw"
        );
    }
}

#[test]
fn raw_secrets_are_sealed_and_render_back() {
    let mut packages = release!("25.12");
    let wireguard = "
config interface 'wg0'
\toption proto 'wireguard'
\toption private_key 'cHJpdmF0ZQ=='
\tlist addresses '10.9.0.1/24'

config wireguard_wg0
\toption public_key 'cHVibGlj'
\toption preshared_key 'cHJlc2hhcmVk'
\tlist allowed_ips '10.9.0.2/32'
";
    let network = format!(
        "{}{wireguard}",
        include_str!("../../../uci/fixtures/openwrt/25.12/network")
    );
    packages.extend(parse(&[("network", &network)]));
    let found = [Found {
        node: GATEWAY,
        role: NodeRole::Gateway,
        facts: x86_facts(),
        packages,
    }];
    let import = run(&SiteConfig::defaults(None), &found);
    assert_lossless(&import);
    let raw = &import.site.nodes[0].raw;
    let sealed: Vec<_> = raw
        .iter()
        .flat_map(|r| &r.options)
        .filter_map(|(name, value)| match value {
            RawValue::Secret { secret } => Some((name.as_str(), import.secrets[secret].as_str())),
            _ => None,
        })
        .collect();
    assert_eq!(
        sealed,
        [
            ("private_key", "cHJpdmF0ZQ=="),
            ("preshared_key", "cHJlc2hhcmVk")
        ]
    );
    assert!(
        raw.iter()
            .flat_map(|r| r.options.values())
            .all(|v| !matches!(v, RawValue::Option(v) if v.contains("cHJ"))),
        "no secret stays in plain text"
    );
    let network = &rendered(&import, &found[0])["network"];
    let wg0 = network
        .sections
        .iter()
        .find(|s| s.name.as_deref() == Some("wg0"));
    assert_eq!(wg0.unwrap().option("private_key"), Some("cHJpdmF0ZQ=="));
    let paths: Vec<_> = import
        .site
        .secrets()
        .into_iter()
        .filter(|slot| slot.path.starts_with("nodes/"))
        .map(|slot| slot.path)
        .collect();
    assert_eq!(paths.len(), 2, "{paths:?}");
}

#[test]
fn a_failed_node_keeps_its_existing_overrides() {
    use uniwrt_model::site::node::{NodeConfig, RawSection};

    let mut base = SiteConfig::defaults(None);
    let mut kept = NodeConfig::new(GATEWAY);
    kept.hostname = Some("before".to_owned());
    let mut old = RawSection::new("network", "route", Some("old".to_owned()));
    old.options.insert(
        "target".to_owned(),
        RawValue::Option("10.8.0.0/24".to_owned()),
    );
    kept.raw.push(old);
    base.nodes.push(kept.clone());
    // A secret-named list can't be sealed as one reference, so the node fails.
    let network = format!(
        "{}\nconfig route 'bad'\n\toption interface 'lan'\n\toption target '10.9.0.0/24'\n\
         \tlist community 'public'\n\tlist community 'private'\n",
        include_str!("../../../uci/fixtures/openwrt/25.12/network")
    );
    let mut packages = release!("25.12");
    packages.extend(parse(&[("network", &network)]));
    let found = [Found {
        node: GATEWAY,
        role: NodeRole::Gateway,
        facts: x86_facts(),
        packages,
    }];
    let import = run(&base, &found);
    assert!(
        !import.nodes[0].issues.is_empty(),
        "{:?}",
        import.nodes[0].issues
    );
    assert_eq!(
        import.site.nodes.iter().find(|node| node.node == GATEWAY),
        Some(&kept),
        "the failed node keeps its settings and raw overrides"
    );
}

/// The hwsim lab's gateway: 25.12's stock config with its own network, Wi-Fi, DHCP and
/// firewall, and facts whose WAN port is `wan` (DSA).
fn hwsim_gateway(role: NodeRole) -> Found {
    let mut packages = release!("25.12");
    packages.extend(parse(&[
        (
            "network",
            include_str!("../../../uci/fixtures/openwrt/gateway/network"),
        ),
        (
            "wireless",
            include_str!("../../../uci/fixtures/openwrt/gateway/wireless"),
        ),
        (
            "dhcp",
            include_str!("../../../uci/fixtures/openwrt/gateway/dhcp"),
        ),
        (
            "firewall",
            include_str!("../../../uci/fixtures/openwrt/gateway/firewall"),
        ),
    ]));
    let mut facts = gateway_facts();
    facts.board.layout.wan = Some("wan".to_owned());
    Found {
        node: GATEWAY,
        role,
        facts,
        packages,
    }
}

/// D-100's dumb AP: a router adopted as an access point keeps none of its router parts (WAN,
/// DHCP server, static LAN address, firewall) raw; the residual shows them going. Its networks
/// are the site's (the site as its import as the gateway made it).
#[test]
fn a_router_imports_as_a_dumb_access_point() {
    let site = run(
        &SiteConfig::defaults(None),
        &[hwsim_gateway(NodeRole::Gateway)],
    )
    .site;
    let found = [hwsim_gateway(NodeRole::Ap)];
    let import = run(&site, &found);
    assert_lossless(&import);
    let node = &import.nodes[0];
    let fate = |package: &str, name: &str| {
        node.sections
            .iter()
            // A section render doesn't write has no rendered name: its own is `renamed`.
            .find(|s| {
                s.package == package && s.renamed.as_deref().or(s.name.as_deref()) == Some(name)
            })
            .map(|s| s.fate.clone())
    };
    assert_eq!(fate("network", "wan"), Some(Fate::Dropped));
    assert_eq!(fate("network", "wan6rd"), Some(Fate::Dropped));
    assert_eq!(fate("dhcp", "wan"), Some(Fate::Dropped));
    assert_eq!(fate("dhcp", "lan"), Some(Fate::Mapped { kept: Vec::new() }));
    assert!(
        matches!(fate("network", "lan"), Some(Fate::Mapped { kept }) if !kept.iter().any(|k| k == "ipaddr")),
        "{:?}",
        fate("network", "lan")
    );
    let raw: Vec<_> = node
        .sections
        .iter()
        .filter(|s| s.fate == Fate::Raw)
        .map(|s| format!("{}.{:?}", s.package, s.name))
        .collect();
    assert!(raw.is_empty(), "nothing is kept raw: {raw:?}");
    let packages = rendered(&import, &found[0]);
    let lan = packages["network"]
        .sections
        .iter()
        .find(|s| s.name.as_deref() == Some("lan"))
        .unwrap();
    assert_eq!(lan.option("proto"), Some("dhcp"));
    assert_eq!(lan.option("ipaddr"), None);
    let pool = packages["dhcp"]
        .sections
        .iter()
        .find(|s| s.name.as_deref() == Some("lan"))
        .unwrap();
    assert_eq!(pool.option("ignore"), Some("1"));
    assert_eq!(pool.option("limit"), None);
}
