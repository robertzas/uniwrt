//! Pairing a node's sections with render's: by name and type, by the type's key options
//! ([`raw::key`]; MAC addresses in either case), or for an anonymous type without keys (a
//! line's routing rule and route) by the same options.

use uniwrt_render::raw;
use uniwrt_uci::Package;

use crate::read::Renames;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Pairing {
    /// The rendered section at this index stands for it.
    With(usize),
    Alone,
    Dropped,
}

/// Pairs each section with an unpaired rendered one, leaving sections the model can't hold
/// (named in `renames.whole`) whole and dropping a role's firewall sections when `drop` is set.
pub(super) fn pair(
    before: &Package,
    after: &Package,
    renames: &Renames,
    drop: bool,
) -> Vec<Pairing> {
    let mut used = vec![false; after.sections.len()];
    let mut pairs = Vec::new();
    for section in &before.sections {
        let name = section.name.as_deref();
        if name.is_some_and(|n| renames.whole.contains(&(before.name.clone(), n.to_owned()))) {
            pairs.push(Pairing::Alone);
            continue;
        }
        if drop && section.kind != "defaults" {
            pairs.push(Pairing::Dropped);
            continue;
        }
        let candidates = || {
            after
                .sections
                .iter()
                .enumerate()
                .filter(|(i, s)| !used[*i] && s.kind == section.kind)
        };
        let by_name = name.and_then(|n| {
            candidates()
                .find(|(_, s)| s.name.as_deref() == Some(n))
                .map(|(i, _)| i)
        });
        let by_key = || {
            if before.name == "dropbear" && section.kind == "dropbear" && name.is_none() {
                return None;
            }
            let key = raw::key(&before.name, &section.kind)?;
            candidates()
                .find(|(_, s)| {
                    key.iter().all(|k| match (section.option(k), s.option(k)) {
                        (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
                        _ => false,
                    })
                })
                .map(|(i, _)| i)
        };
        // An anonymous dropbear server pairs with the rendered anonymous server on its port,
        // else in order: render keeps the node's own sections in place, so unknown options
        // merge onto it rather than adding a second server.
        let by_dropbear = || {
            if before.name != "dropbear" || section.kind != "dropbear" || name.is_some() {
                return None;
            }
            candidates()
                .filter(|(_, s)| s.name.is_none())
                .find(|(_, s)| {
                    section.option("Port").is_some() && section.option("Port") == s.option("Port")
                })
                .or_else(|| candidates().find(|(_, s)| s.name.is_none()))
                .map(|(i, _)| i)
        };
        let by_options = || {
            if name.is_some() || raw::key(&before.name, &section.kind).is_some() {
                return None;
            }
            candidates()
                .find(|(_, s)| {
                    s.name.is_none()
                        && s.options.len() == section.options.len()
                        && section
                            .options
                            .iter()
                            .all(|e| s.get(&e.name) == Some(&e.value))
                })
                .map(|(i, _)| i)
        };
        match by_name
            .or_else(by_dropbear)
            .or_else(by_key)
            .or_else(by_options)
        {
            Some(index) => {
                used[index] = true;
                pairs.push(Pairing::With(index));
            }
            None => pairs.push(Pairing::Alone),
        }
    }
    pairs
}

#[cfg(test)]
mod tests {
    use uniwrt_uci::{Package, Section};

    use super::{Pairing, pair};
    use crate::read::Renames;

    fn package(name: &str, sections: Vec<Section>) -> Package {
        Package {
            name: name.to_owned(),
            sections,
        }
    }

    #[test]
    fn named_sections_pair_by_name_and_keyless_anonymous_ones_by_their_options() {
        let before = package(
            "network",
            vec![
                Section::named("interface", "lan"),
                Section::anonymous("rule")
                    .with("src", "lan")
                    .with("lookup", "main"),
            ],
        );
        let after = package(
            "network",
            vec![
                Section::named("interface", "other"),
                Section::named("interface", "lan"),
                // The same options in another order still pair.
                Section::anonymous("rule")
                    .with("lookup", "main")
                    .with("src", "lan"),
            ],
        );
        assert_eq!(
            pair(&before, &after, &Renames::default(), false),
            [Pairing::With(1), Pairing::With(2)]
        );
    }

    #[test]
    fn key_options_pair_anonymous_sections_with_macs_in_either_case() {
        let before = package(
            "dhcp",
            vec![
                Section::anonymous("host")
                    .with("mac", "AA:BB:CC:DD:EE:FF")
                    .with("name", "desktop"),
            ],
        );
        let after = package(
            "dhcp",
            vec![
                Section::named("dnsmasq", "main"),
                Section::anonymous("host")
                    .with("mac", "aa:bb:cc:dd:ee:ff")
                    .with("ip", "10.0.0.5"),
            ],
        );
        assert_eq!(
            pair(&before, &after, &Renames::default(), false),
            [Pairing::With(1)]
        );
        // Different key values don't pair, and an anonymous keyless section with different
        // options is kept whole.
        let changed = package(
            "dhcp",
            vec![
                Section::anonymous("host").with("mac", "aa:bb:cc:dd:ee:00"),
                Section::anonymous("rule")
                    .with("src", "lan")
                    .with("lookup", "other"),
            ],
        );
        let before = package(
            "dhcp",
            vec![
                Section::anonymous("host").with("mac", "aa:bb:cc:dd:ee:ff"),
                Section::anonymous("rule")
                    .with("src", "lan")
                    .with("lookup", "main"),
            ],
        );
        assert_eq!(
            pair(&before, &changed, &Renames::default(), false),
            [Pairing::Alone, Pairing::Alone]
        );
    }

    #[test]
    fn a_rendered_section_pairs_once_and_whole_sections_stay_alone() {
        let before = package(
            "dhcp",
            vec![
                Section::anonymous("host").with("mac", "00:11:22:33:44:55"),
                Section::anonymous("host").with("mac", "00:11:22:33:44:55"),
            ],
        );
        let after = package(
            "dhcp",
            vec![Section::anonymous("host").with("mac", "00:11:22:33:44:55")],
        );
        assert_eq!(
            pair(&before, &after, &Renames::default(), false),
            [Pairing::With(0), Pairing::Alone]
        );

        let mut renames = Renames::default();
        renames
            .whole
            .insert(("network".to_owned(), "wan".to_owned()));
        let before = package("network", vec![Section::named("interface", "wan")]);
        let after = package("network", vec![Section::named("interface", "wan")]);
        assert_eq!(pair(&before, &after, &renames, false), [Pairing::Alone]);
    }

    #[test]
    fn anonymous_dropbear_and_singleton_sections_pair_when_options_differ() {
        let before = package(
            "dropbear",
            vec![
                Section::anonymous("dropbear")
                    .with("enable", "1")
                    .with("Port", "22"),
                Section::anonymous("dropbear")
                    .with("enable", "1")
                    .with("Port", "2222"),
            ],
        );
        let after = package(
            "dropbear",
            vec![
                Section::anonymous("dropbear")
                    .with("enable", "1")
                    .with("Port", "2222")
                    .with("PasswordAuth", "on"),
                Section::anonymous("dropbear")
                    .with("enable", "1")
                    .with("Port", "22")
                    .with("PasswordAuth", "on"),
            ],
        );
        assert_eq!(
            pair(&before, &after, &Renames::default(), false),
            [Pairing::With(1), Pairing::With(0)],
            "anonymous servers pair by Port, not exact options"
        );
        let before = package(
            "usteer",
            vec![Section::anonymous("usteer").with("network", "lan")],
        );
        let after = package(
            "usteer",
            vec![
                Section::anonymous("usteer")
                    .with("network", "lan")
                    .with("ssid_list", vec!["home".to_owned()]),
            ],
        );
        assert_eq!(
            pair(&before, &after, &Renames::default(), false),
            [Pairing::With(0)]
        );
    }

    #[test]
    fn an_access_points_firewall_drops_everything_but_defaults() {
        let before = package(
            "firewall",
            vec![
                Section::named("defaults", "defaults"),
                Section::named("zone", "lan"),
                Section::anonymous("rule").with("name", "allow"),
            ],
        );
        let after = package(
            "firewall",
            vec![
                Section::named("defaults", "defaults"),
                Section::named("zone", "lan"),
            ],
        );
        assert_eq!(
            pair(&before, &after, &Renames::default(), true),
            [Pairing::With(0), Pairing::Dropped, Pairing::Dropped]
        );
    }
}
