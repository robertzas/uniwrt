//! What the model doesn't hold: options kept as a merge onto a rendered section, whole raw
//! sections, and a zone's extra interfaces, plus what can safely be stored in a raw section.

use std::collections::BTreeMap;

use uniwrt_model::site::node::{RawSection, RawValue};
use uniwrt_render::raw;
use uniwrt_uci::{Section, Value};

pub(super) fn raw_value(value: &Value) -> RawValue {
    match value {
        Value::Single(value) => RawValue::Option(value.clone()),
        Value::List(items) => RawValue::List(items.clone()),
    }
}

/// Whether a raw section can hold the option (its name and value pass validation).
pub(super) fn keepable(entry: &uniwrt_uci::Entry) -> bool {
    uniwrt_uci::is_name(&entry.name)
        && entry
            .value
            .items()
            .iter()
            .all(|v| !v.contains(['\0', '\n', '\r']))
}

/// The options of a mapped section render doesn't write, as a merge onto `target`.
pub(super) fn merge(package: &str, target: &Section, kept: &[uniwrt_uci::Entry]) -> RawSection {
    let mut options: BTreeMap<String, RawValue> = kept
        .iter()
        .map(|e| (e.name.clone(), raw_value(&e.value)))
        .collect();
    if target.name.is_none() {
        for k in raw::key(package, &target.kind).unwrap_or_default() {
            if let Some(value) = target.get(k) {
                options.insert((*k).to_owned(), raw_value(value));
            }
        }
    }
    RawSection {
        package: package.to_owned(),
        kind: target.kind.clone(),
        name: target.name.clone(),
        options,
        merge: true,
        unset: std::collections::BTreeSet::new(),
        remove: false,
        matching: std::collections::BTreeMap::new(),
    }
}

/// A section the model doesn't hold, kept whole.
pub(super) fn whole(package: &str, section: &Section) -> RawSection {
    RawSection {
        package: package.to_owned(),
        kind: section.kind.clone(),
        name: section.name.clone(),
        options: section
            .options
            .iter()
            .filter(|e| keepable(e))
            .map(|e| (e.name.clone(), raw_value(&e.value)))
            .collect(),
        merge: false,
        unset: std::collections::BTreeSet::new(),
        remove: false,
        matching: std::collections::BTreeMap::new(),
    }
}

/// A zone's `network` as render writes it plus the node's interfaces that were kept whole (a
/// 6rd tunnel in the WAN's zone), so they stay in their zone.
pub(super) fn zone_members(
    section: &Section,
    target: &Section,
    kept: &[String],
) -> Option<uniwrt_uci::Entry> {
    let rendered = crate::read::items(target, "network");
    let extra: Vec<&str> = crate::read::items(section, "network")
        .into_iter()
        .filter(|i| !rendered.contains(i) && kept.iter().any(|k| k == i))
        .collect();
    if extra.is_empty() {
        return None;
    }
    let items = rendered
        .iter()
        .chain(&extra)
        .map(|i| (*i).to_owned())
        .collect();
    Some(uniwrt_uci::Entry {
        name: "network".to_owned(),
        value: Value::List(items),
    })
}

#[cfg(test)]
mod tests {
    use uniwrt_model::site::node::RawValue;
    use uniwrt_uci::{Entry, Section, Value};

    use super::{keepable, merge, whole, zone_members};

    fn entry(name: &str, value: &str) -> Entry {
        Entry {
            name: name.to_owned(),
            value: Value::Single(value.to_owned()),
        }
    }

    #[test]
    fn a_named_section_merges_only_the_kept_options() {
        let target = Section::named("interface", "lan").with("proto", "static");
        let kept = [
            entry("mtu", "1500"),
            Entry {
                name: "dns".to_owned(),
                value: Value::List(vec!["1.1.1.1".to_owned(), "9.9.9.9".to_owned()]),
            },
        ];
        let merged = merge("network", &target, &kept);
        assert_eq!(
            (
                merged.package.as_str(),
                merged.kind.as_str(),
                merged.name.as_deref()
            ),
            ("network", "interface", Some("lan"))
        );
        assert!(merged.merge && !merged.remove);
        assert!(merged.unset.is_empty() && merged.matching.is_empty());
        assert_eq!(merged.options["mtu"], RawValue::Option("1500".to_owned()));
        assert_eq!(
            merged.options["dns"],
            RawValue::List(vec!["1.1.1.1".to_owned(), "9.9.9.9".to_owned()])
        );
        assert!(!merged.options.contains_key("proto"));
    }

    #[test]
    fn an_anonymous_section_keeps_its_key_options_in_the_merge() {
        let target = Section::anonymous("host").with("mac", "aa:bb:cc:dd:ee:ff");
        let merged = merge("dhcp", &target, &[entry("name", "desktop")]);
        assert_eq!(merged.name, None);
        assert_eq!(
            merged.options["mac"],
            RawValue::Option("aa:bb:cc:dd:ee:ff".to_owned())
        );
        assert_eq!(
            merged.options["name"],
            RawValue::Option("desktop".to_owned())
        );
        // A named section carries its identity in `name`, not in copied key options.
        let named = Section::named("host", "desktop").with("mac", "aa:bb:cc:dd:ee:ff");
        let merged = merge("dhcp", &named, &[entry("name", "desktop")]);
        assert!(!merged.options.contains_key("mac"));
        assert!(merged.options.contains_key("name"));
    }

    #[test]
    fn a_whole_section_keeps_every_keepable_option_and_drops_the_rest() {
        let section = Section::anonymous("rule")
            .with("src", "lan")
            .with("dest", "wan")
            .with("note", "two\nlines")
            .with("bad name", "x");
        assert!(keepable(&entry("src", "lan")));
        assert!(!keepable(&entry("bad name", "x")));
        assert!(!keepable(&entry("note", "two\nlines")));
        let raw = whole("network", &section);
        assert!(!raw.merge);
        assert_eq!(raw.kind, "rule");
        assert_eq!(raw.name, None);
        let names: Vec<&str> = raw.options.keys().map(String::as_str).collect();
        assert_eq!(names, ["dest", "src"]);
    }

    #[test]
    fn a_zone_keeps_the_whole_interfaces_it_used_to_hold() {
        let target = Section::named("zone", "wan").with("network", vec!["wan".to_owned()]);
        let before = Section::named("zone", "wan").with(
            "network",
            vec!["wan".to_owned(), "wan6".to_owned(), "uplink".to_owned()],
        );
        let kept = ["wan6".to_owned(), "other".to_owned()];
        let members = zone_members(&before, &target, &kept).unwrap();
        assert_eq!(members.name, "network");
        assert_eq!(
            members.value,
            Value::List(vec!["wan".to_owned(), "wan6".to_owned()])
        );
        // Nothing kept was in the zone: no merge is written.
        assert_eq!(zone_members(&before, &target, &[]), None);
        assert_eq!(zone_members(&before, &target, &["other".to_owned()]), None);
    }
}
