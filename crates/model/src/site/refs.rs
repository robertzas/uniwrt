//! Node references across a site document (features/lifecycle.md; D-130, D-131): node overrides,
//! backup lines, WLAN scopes and RF plan entries all name nodes. Remapping them in one place keeps
//! import, export, removal and replacement from leaving a reference to a node that isn't there.

use uniwrt_core::NodeId;

use super::{SiteConfig, wireless::NodeScope};

/// Remaps every node reference of `config` through `map`: a mapped node takes its new id, an
/// unmapped one is dropped (its override, line, scope entry or RF plan entry goes). True when
/// anything changed.
pub fn remap_node_refs(config: &mut SiteConfig, map: impl Fn(NodeId) -> Option<NodeId>) -> bool {
    let mut changed = false;
    config.nodes.retain_mut(|entry| {
        let Some(node) = map(entry.node) else {
            changed = true;
            return false;
        };
        if node != entry.node {
            entry.node = node;
            changed = true;
        }
        true
    });
    for wlan in &mut config.wlans {
        if let NodeScope::Only(nodes) | NodeScope::Except(nodes) = &mut wlan.nodes {
            nodes.retain_mut(|listed| {
                let Some(node) = map(*listed) else {
                    changed = true;
                    return false;
                };
                if node != *listed {
                    *listed = node;
                    changed = true;
                }
                true
            });
        }
    }
    config.wan.lines.retain_mut(|line| {
        let Some(node) = map(line.node) else {
            changed = true;
            return false;
        };
        if node != line.node {
            line.node = node;
            changed = true;
        }
        true
    });
    config.radio.plan.radios.retain_mut(|radio| {
        let Some(node) = map(radio.node) else {
            changed = true;
            return false;
        };
        if node != radio.node {
            radio.node = node;
            changed = true;
        }
        true
    });
    changed
}
