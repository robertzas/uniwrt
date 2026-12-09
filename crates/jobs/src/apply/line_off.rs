//! A backup line that comes off its access point (features/wan.md, Lines at access points;
//! D-169): the gateway's WAN round takes it out of mwan3 first, and the AP's whole change
//! follows in the Lines round ([`Round::Lines`]), so the gateway never routes over a line its AP
//! has dropped. An AP that takes part in the first round anyway (it moves address, its mesh
//! changes, it installs packages, a later round of its own follows) drops its line there.

use std::collections::BTreeMap;

use uniwrt_model::{node::NodeRole, site::node::ManagedPackage};
use uniwrt_uci::Package;

use super::{
    mesh_change::MeshChange,
    plan::{Part, Report},
    round::Round,
};

/// What the AP's first round leaves to the Lines round.
#[derive(Debug, Clone)]
pub(crate) struct LineOff {
    files: Vec<(String, String)>,
    services: Vec<(String, bool)>,
    held: BTreeMap<String, String>,
}

/// Whether the AP holds a line's transit that the rendering drops.
fn drops_line(
    current: &BTreeMap<String, Package>,
    rendered: &BTreeMap<ManagedPackage, Package>,
) -> bool {
    let transit = |network: &Package| network.section(uniwrt_render::LINE_TRANSIT).is_some();
    current.get("network").is_some_and(transit)
        && rendered
            .get(&ManagedPackage::Network)
            .is_some_and(|network| !transit(network))
}

/// Leaves the AP's change to the Lines round where it drops its line and nothing else needs
/// the first round: that round finds it as it was.
pub(super) fn defer(
    current: &BTreeMap<String, Package>,
    rendered: &BTreeMap<ManagedPackage, Package>,
    report: &Report<'_>,
    part: &mut Part,
) {
    let first_needed = part.address.is_some()
        || part.renew.is_some()
        || part.mesh != MeshChange::Same
        || part.installs.is_some()
        || part.air.is_some()
        || !part.next.is_empty();
    if report.node.role != NodeRole::Ap
        || first_needed
        || (part.files.is_empty() && part.services.is_empty())
        || !drops_line(current, rendered)
    {
        return;
    }
    // Until the Lines round it holds what it holds now.
    let now: BTreeMap<String, String> = rendered
        .keys()
        .filter_map(|package| {
            let text = report.files.get(package.name())?.clone()?;
            Some((package.name().to_owned(), text))
        })
        .collect();
    part.line_off = Some(LineOff {
        files: std::mem::take(&mut part.files),
        services: std::mem::take(&mut part.services),
        held: std::mem::replace(&mut part.held, now),
    });
    part.next.push(Round::Lines);
}

/// Gives the Lines round back what the first round left to it.
pub(super) fn restore(part: &mut Part) {
    if let Some(off) = part.line_off.take() {
        part.files = off.files;
        part.services = off.services;
        part.held = off.held;
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use uniwrt_model::site::node::ManagedPackage;
    use uniwrt_uci::parse;

    use super::drops_line;

    #[test]
    fn a_line_drops_where_the_rendering_loses_its_transit() {
        let with = parse(
            "network",
            "config interface 'uw_tr'\n\toption device 'br-lan.4093'\n",
        )
        .unwrap();
        let without = parse("network", "config interface 'lan'\n").unwrap();
        let current = |p: &uniwrt_uci::Package| BTreeMap::from([("network".to_owned(), p.clone())]);
        let rendered =
            |p: &uniwrt_uci::Package| BTreeMap::from([(ManagedPackage::Network, p.clone())]);
        assert!(drops_line(&current(&with), &rendered(&without)));
        assert!(!drops_line(&current(&with), &rendered(&with)));
        assert!(!drops_line(&current(&without), &rendered(&with)));
        // A node whose network isn't rendered keeps what it holds.
        assert!(!drops_line(&current(&with), &BTreeMap::new()));
    }
}
