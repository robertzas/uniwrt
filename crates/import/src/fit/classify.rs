//! Each section's fate, the raw sections that keep what the model doesn't hold, and the
//! confidence: the share of options the model holds.

use std::collections::BTreeMap;

use uniwrt_model::site::node::{ManagedPackage, RawSection};
use uniwrt_render::Rendered;
use uniwrt_uci::Package;

use super::{
    merge,
    pairing::{Pairing, pair},
    residual::{consumed, same_meaning},
};
use crate::{Fate, SectionImport, Source, dumb, read::Renames};

pub(super) fn classify(
    original: &mut BTreeMap<ManagedPackage, Package>,
    names: &BTreeMap<ManagedPackage, Vec<Option<String>>>,
    rendered: &Rendered,
    renames: &Renames,
    source: &Source<'_>,
    ap_firewall: bool,
) -> (Vec<SectionImport>, Vec<RawSection>, u8) {
    let role = source.role;
    let wan = source.facts.board.layout.wan.as_deref();
    let mut sections = Vec::new();
    let mut raws = Vec::new();
    let (mut total, mut modeled) = (0_usize, 0_usize);
    // The interfaces kept whole, which the zones that hold them keep holding.
    let mut kept_interfaces: Vec<String> = Vec::new();
    for (package, before) in original {
        let Some(after) = rendered.packages.get(package) else {
            continue;
        };
        let pairs = pair(
            before,
            after,
            renames,
            ap_firewall && *package == ManagedPackage::Firewall,
        );
        // Merges in the rendered order (where they land doesn't matter, so a re-import finds
        // them alike), then the whole sections in the node's order.
        let mut merges = Vec::new();
        let mut joins = Vec::new();
        for (index, (section, paired)) in before.sections.iter_mut().zip(pairs).enumerate() {
            let weight = section.options.len().max(1);
            total += weight;
            let fate = match paired {
                Pairing::With(at) => {
                    let target = &after.sections[at];
                    same_meaning(section, target);
                    let mut kept: Vec<uniwrt_uci::Entry> = section
                        .options
                        .iter()
                        .filter(|e| {
                            target.get(&e.name).is_none()
                                && !consumed(&before.name, &section.kind, &e.name)
                                && !dumb::option_dropped(role, &before.name, &section.kind, &e.name)
                                && merge::keepable(e)
                        })
                        .cloned()
                        .collect();
                    if *package == ManagedPackage::Firewall && section.kind == "zone" {
                        kept.extend(merge::zone_members(section, target, &kept_interfaces));
                    }
                    modeled += weight
                        .saturating_sub(kept.len())
                        .max(usize::from(kept.is_empty()));
                    if !kept.is_empty() {
                        merges.push((at, merge::merge(&after.name, target, &kept)));
                    }
                    Fate::Mapped {
                        kept: kept.iter().map(|e| e.name.clone()).collect(),
                    }
                }
                Pairing::Alone if dumb::dropped(role, &before.name, section, wan) => {
                    modeled += weight;
                    Fate::Dropped
                }
                Pairing::Alone => {
                    if *package == ManagedPackage::Network
                        && section.kind == "interface"
                        && let Some(name) = &section.name
                    {
                        kept_interfaces.push(name.clone());
                    }
                    joins.push(merge::whole(&before.name, section));
                    Fate::Raw
                }
                Pairing::Dropped => {
                    modeled += weight;
                    Fate::Dropped
                }
            };
            let name = names[package].get(index).cloned().flatten();
            sections.push(SectionImport {
                package: before.name.clone(),
                kind: section.kind.clone(),
                renamed: (section.name != name)
                    .then(|| section.name.clone())
                    .flatten(),
                name,
                fate,
            });
        }
        merges.sort_by_key(|(at, _)| *at);
        raws.extend(merges.into_iter().map(|(_, raw)| raw));
        raws.append(&mut joins);
    }
    let confidence = (modeled * 100)
        .checked_div(total)
        .map_or(100, |c| u8::try_from(c).unwrap_or(100));
    (sections, raws, confidence)
}
