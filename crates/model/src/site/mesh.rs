//! Which radio of a node carries the 802.11s mesh (features/mesh.md): render and the RF planner
//! share this choice so they agree on a node with several radios of the mesh's band.

use crate::{
    facts::{NodeFacts, RadioFacts},
    site::{SiteConfig, node::NodeConfig},
    wifi::Band,
};

/// The band the mesh runs on: the site's, else 5 GHz.
pub fn band(site: &SiteConfig) -> Band {
    site.mesh.band.unwrap_or(Band::G5)
}

/// The radios of `facts` on the mesh's band that are not turned off by a node override or by the
/// facts (`RadioFacts::disabled`).
pub fn radios<'a>(
    site: &SiteConfig,
    config: Option<&NodeConfig>,
    facts: &'a NodeFacts,
) -> Vec<&'a RadioFacts> {
    let band = band(site);
    let off = |name: &str| {
        config.is_some_and(|config| {
            config
                .radios
                .iter()
                .any(|radio| radio.radio == name && radio.disabled)
        })
    };
    facts
        .radios
        .iter()
        .filter(|radio| radio.band == band && !radio.disabled && !off(&radio.name))
        .collect()
}

/// The radio render puts the mesh on: with the mesh enabled, the candidate whose phy reaches
/// the highest channel, ties by the lexicographically smallest radio name. `None` when the mesh
/// is off or no candidate is enabled.
pub fn radio<'a>(
    site: &SiteConfig,
    config: Option<&NodeConfig>,
    facts: &'a NodeFacts,
) -> Option<&'a RadioFacts> {
    if !site.mesh.enabled {
        return None;
    }
    let band = band(site);
    let top = |radio: &RadioFacts| {
        facts
            .phys
            .iter()
            .find(|phy| Some(&phy.name) == radio.phy.as_ref())
            .and_then(|phy| phy.bands.iter().find(|b| b.band == band))
            .and_then(|b| b.channels.iter().map(|channel| channel.number).max())
            .unwrap_or(0)
    };
    radios(site, config, facts)
        .into_iter()
        .max_by_key(|radio| (top(radio), std::cmp::Reverse(&radio.name)))
}
