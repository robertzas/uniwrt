//! Renaming a node's sections as render names them, before pairing: the gateway's LAN
//! interfaces and firewall zones, its SQM queues, and each WLAN's access points and mesh point.

use std::collections::BTreeMap;

use uniwrt_model::site::node::ManagedPackage;
use uniwrt_render::{MESH_IFACE, Rendered};
use uniwrt_uci::{Package, Section, Value};

/// Renames the gateway's LAN interfaces to their networks' ids, wherever they are named.
pub(super) fn interfaces(
    packages: &mut BTreeMap<ManagedPackage, Package>,
    map: &BTreeMap<String, String>,
) {
    if map.is_empty() {
        return;
    }
    let rename = |name: &mut Option<String>| {
        if let Some(new) = name.as_deref().and_then(|n| map.get(n)) {
            *name = Some(new.clone());
        }
    };
    // A reference to an interface, named directly or as its `@interface` device alias.
    let reference = |value: &str| match value.strip_prefix('@') {
        Some(name) => map.get(name).map(|new| format!("@{new}")),
        None => map.get(value).cloned(),
    };
    for (package, content) in packages.iter_mut() {
        for section in &mut content.sections {
            match (package, section.kind.as_str()) {
                (ManagedPackage::Network, "interface") => {
                    rename(&mut section.name);
                    replace_items(section, "device", reference);
                }
                (ManagedPackage::Network, "route" | "route6") => {
                    replace_items(section, "interface", reference);
                }
                (ManagedPackage::Network, "rule" | "rule6") => {
                    for option in ["in", "out"] {
                        replace_items(section, option, reference);
                    }
                }
                (ManagedPackage::Dhcp, "dhcp") => {
                    rename(&mut section.name);
                    replace_items(section, "interface", reference);
                }
                (ManagedPackage::Dhcp, "boot") => {
                    replace_items(section, "networkid", reference);
                }
                (ManagedPackage::Wireless, "wifi-iface") | (ManagedPackage::Firewall, "zone") => {
                    replace_items(section, "network", reference);
                }
                (ManagedPackage::Upnpd, "upnpd") => {
                    replace_items(section, "internal_iface", reference);
                }
                _ => {}
            }
        }
    }
}

/// Renames the gateway's SQM queues to `wan`, as render names them.
pub(super) fn queues(
    packages: &mut BTreeMap<ManagedPackage, Package>,
    map: &BTreeMap<String, String>,
) {
    if map.is_empty() {
        return;
    }
    if let Some(sqm) = packages.get_mut(&ManagedPackage::Sqm) {
        for section in &mut sqm.sections {
            if let Some(new) = section.name.as_deref().and_then(|n| map.get(n)) {
                section.name = Some(new.clone());
            }
        }
    }
}

/// Renames the gateway's zones as render names them, wherever they are named.
pub(super) fn zones(firewall: &mut Package, map: &BTreeMap<String, String>) {
    for section in &mut firewall.sections {
        let options: &[&str] = match section.kind.as_str() {
            "zone" => &["name"],
            "forwarding" | "rule" | "redirect" | "nat" => &["src", "dest"],
            _ => &[],
        };
        for option in options {
            replace_items(section, option, |z| map.get(z).cloned());
        }
    }
}

/// Replaces the items of an option or list that `new` maps.
fn replace_items(section: &mut Section, option: &str, new: impl Fn(&str) -> Option<String>) {
    let Some(value) = section.get(option).cloned() else {
        return;
    };
    let value = match value {
        Value::Single(v) => {
            let items: Vec<String> = v
                .split_whitespace()
                .map(|i| new(i).unwrap_or_else(|| i.to_owned()))
                .collect();
            Value::Single(items.join(" "))
        }
        Value::List(items) => Value::List(
            items
                .iter()
                .map(|i| new(i).unwrap_or_else(|| i.clone()))
                .collect(),
        ),
    };
    section.set(option, value);
}

/// Names the node's access points and mesh point as render does (`uw_<wlan>_<band>`,
/// `uw_mesh`), pairing them by radio and SSID, and the mesh point's batman-adv hard interface
/// `uw_mesh` too.
pub(super) fn wifi(original: &mut BTreeMap<ManagedPackage, Package>, rendered: &Rendered) {
    let Some(after) = rendered.packages.get(&ManagedPackage::Wireless) else {
        return;
    };
    let Some(wireless) = original.get_mut(&ManagedPackage::Wireless) else {
        return;
    };
    let mut used = vec![false; after.sections.len()];
    let mut hardif = None;
    for section in wireless
        .sections
        .iter_mut()
        .filter(|s| s.kind == "wifi-iface")
    {
        let mode = section.option("mode").unwrap_or("ap").to_owned();
        let found = after.sections.iter().enumerate().position(|(i, s)| {
            !used[i]
                && s.kind == "wifi-iface"
                && s.option("mode") == Some(mode.as_str())
                && match mode.as_str() {
                    "mesh" => true,
                    _ => {
                        s.option("device") == section.option("device")
                            && s.option("ssid") == section.option("ssid")
                    }
                }
        });
        let Some(index) = found else { continue };
        used[index] = true;
        section.name.clone_from(&after.sections[index].name);
        if mode == "mesh" {
            hardif = read_first(section, "network");
            section.set("network", MESH_IFACE);
        }
    }
    if let (Some(hardif), Some(network)) = (hardif, original.get_mut(&ManagedPackage::Network))
        && hardif != MESH_IFACE
        && let Some(section) = network.section_mut(&hardif)
    {
        section.name = Some(MESH_IFACE.to_owned());
    }
}

fn read_first(section: &Section, option: &str) -> Option<String> {
    crate::read::items(section, option)
        .first()
        .map(|s| (*s).to_owned())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use uniwrt_model::site::node::ManagedPackage;
    use uniwrt_uci::{Package, Section, Value};

    use super::interfaces;

    #[test]
    fn routes_rules_aliases_and_v6_follow_renamed_interfaces() {
        let original = Package {
            name: "network".to_owned(),
            sections: vec![
                Section::named("interface", "old"),
                Section::named("interface", "lan").with("device", "@old"),
                Section::anonymous("route")
                    .with("interface", "old")
                    .with("target", "10.0.0.0/8"),
                Section::anonymous("route6")
                    .with("interface", "old")
                    .with("target", "fd00::/8"),
                Section::anonymous("rule")
                    .with("in", "old")
                    .with("out", "@old")
                    .with("lookup", "main"),
                Section::anonymous("rule").with("in", ["old", "other"]),
                Section::anonymous("rule6")
                    .with("in", "@old")
                    .with("out", "old")
                    .with("lookup", "main"),
            ],
        };
        let mut packages = BTreeMap::from([(ManagedPackage::Network, original.clone())]);
        let forward = BTreeMap::from([("old".to_owned(), "newid".to_owned())]);
        interfaces(&mut packages, &forward);
        let network = &packages[&ManagedPackage::Network];
        assert_eq!(
            network.section("newid").unwrap().name.as_deref(),
            Some("newid")
        );
        assert_eq!(
            network.section("lan").unwrap().option("device"),
            Some("@newid")
        );
        let route = &network.sections[2];
        assert_eq!(route.option("interface"), Some("newid"));
        assert_eq!(network.sections[3].option("interface"), Some("newid"));
        let rule = &network.sections[4];
        assert_eq!(rule.option("in"), Some("newid"));
        assert_eq!(rule.option("out"), Some("@newid"));
        assert_eq!(
            network.sections[5].get("in"),
            Some(&Value::List(vec!["newid".to_owned(), "other".to_owned()]))
        );
        let rule6 = &network.sections[6];
        assert_eq!(rule6.option("in"), Some("@newid"));
        assert_eq!(rule6.option("out"), Some("newid"));

        // Renaming back restores the original package.
        let back = BTreeMap::from([("newid".to_owned(), "old".to_owned())]);
        interfaces(&mut packages, &back);
        assert_eq!(packages[&ManagedPackage::Network], original);
    }
}
