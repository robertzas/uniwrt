//! What an apply would still change: the residual diff between what a node holds and what the
//! import renders, options that only differ in form, and options the model folds into others.

use std::collections::BTreeMap;

use uniwrt_model::site::node::ManagedPackage;
use uniwrt_render::Rendered;
use uniwrt_uci::{Package, Section};

/// The residual: every managed package whose rendered form differs from the node's, with
/// secrets masked as review screens show them.
pub(super) fn residual(
    original: &BTreeMap<ManagedPackage, Package>,
    rendered: &Rendered,
) -> Vec<uniwrt_uci::Diff> {
    original
        .iter()
        .filter_map(|(package, before)| {
            let mut diff = uniwrt_uci::diff(before, rendered.packages.get(package)?);
            // As review screens show secrets: the 802.11r keys are a stand-in anyway.
            uniwrt_model::apply::mask(&mut diff);
            (!diff.is_empty()).then_some(diff)
        })
        .collect()
}

/// Writes the options that mean what render writes as render writes them (an address or prefix
/// in another form, a boolean as `on`), so that only real changes are the residual.
pub(super) fn same_meaning(section: &mut Section, target: &Section) {
    for entry in &mut section.options {
        let Some(rendered) = target.get(&entry.name) else {
            continue;
        };
        let (a, b) = (entry.value.items(), rendered.items());
        if entry.value != *rendered
            && a.len() == b.len()
            && a.iter().zip(b).all(|(a, b)| equivalent(a, b))
        {
            entry.value = rendered.clone();
        }
    }
}

fn equivalent(a: &str, b: &str) -> bool {
    use std::net::IpAddr;

    use uniwrt_core::IpNet;
    let flag = |v: &str| match v {
        "1" | "on" | "true" | "yes" | "enabled" => Some(true),
        "0" | "off" | "false" | "no" | "disabled" => Some(false),
        _ => None,
    };
    a == b
        || matches!((a.parse::<IpNet>(), b.parse::<IpNet>()), (Ok(x), Ok(y)) if x == y)
        || matches!((a.parse::<IpAddr>(), b.parse::<IpAddr>()), (Ok(x), Ok(y)) if x == y)
        || matches!((flag(a), flag(b)), (Some(x), Some(y)) if x == y)
}

/// Whether the model holds an option that render writes in another form (`netmask`, which
/// render folds into `ipaddr`): it is neither kept nor lost.
pub(crate) fn consumed(package: &str, kind: &str, option: &str) -> bool {
    matches!((package, kind, option), ("network", "interface", "netmask"))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use uniwrt_model::site::node::ManagedPackage;
    use uniwrt_render::Rendered;
    use uniwrt_uci::{Package, Section, Value};

    use super::{consumed, residual, same_meaning};

    fn rendered(packages: impl IntoIterator<Item = (ManagedPackage, Package)>) -> Rendered {
        Rendered {
            packages: packages.into_iter().collect(),
            patched: BTreeMap::new(),
            services: BTreeMap::new(),
            requires: Vec::new(),
            warnings: Vec::new(),
        }
    }

    #[test]
    fn equivalent_forms_are_not_a_residual() {
        let mut before = Section::named("interface", "lan")
            .with("ipaddr", "fd00::/8")
            .with("proto", "static");
        let after = Section::named("interface", "lan")
            .with("ipaddr", "fd00:0:0:0:0:0:0:0/8")
            .with("proto", "static");
        same_meaning(&mut before, &after);
        assert_eq!(before.option("ipaddr"), Some("fd00:0:0:0:0:0:0:0/8"));

        let mut before = Section::named("interface", "lan").with("proto", "on");
        let after = Section::named("interface", "lan").with("proto", "1");
        same_meaning(&mut before, &after);
        assert_eq!(before.option("proto"), Some("1"));

        let mut before = Section::named("interface", "lan").with("ipaddr", "10.0.0.1/24");
        let after = Section::named("interface", "lan").with("ipaddr", "10.0.0.2/24");
        same_meaning(&mut before, &after);
        assert_eq!(before.option("ipaddr"), Some("10.0.0.1/24"));
    }

    #[test]
    fn only_real_differences_remain_in_the_residual_with_secrets_masked() {
        let before = Package {
            name: "network".to_owned(),
            sections: vec![Section::named("lan", "lan").with("proto", "dhcp")],
        };
        let after = Package {
            name: "network".to_owned(),
            sections: vec![
                Section::named("lan", "lan")
                    .with("proto", "static")
                    .with("password", "secret"),
            ],
        };
        let original = {
            let mut map = BTreeMap::new();
            map.insert(ManagedPackage::Network, before);
            map
        };
        let output = rendered([(ManagedPackage::Network, after)]);
        let diff = residual(&original, &output);
        assert_eq!(diff.len(), 1);
        let option = diff[0].sections[0]
            .options
            .iter()
            .find(|o| o.name == "password")
            .unwrap();
        assert_eq!(
            option.after,
            Some(Value::Single(uniwrt_model::apply::MASKED.to_owned()))
        );
        assert_eq!(
            diff[0].sections[0]
                .options
                .iter()
                .find(|o| o.name == "proto")
                .and_then(|o| o.after.as_ref()),
            Some(&Value::Single("static".to_owned()))
        );

        // Identical packages leave no residual.
        let same = rendered([(
            ManagedPackage::Network,
            Package {
                name: "network".to_owned(),
                sections: vec![Section::named("lan", "lan").with("proto", "dhcp")],
            },
        )]);
        assert_eq!(residual(&original, &same), Vec::new());
    }

    #[test]
    fn netmask_is_consumed_by_render() {
        assert!(consumed("network", "interface", "netmask"));
        assert!(!consumed("network", "interface", "mtu"));
        assert!(!consumed("network", "zone", "netmask"));
    }
}
