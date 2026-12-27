//! The named parts of a node's latest facts, for `GET /api/v1/nodes/{id}/facts?sets=<names>`:
//! pages that poll a few fields (the WAN's interfaces, the gateway's leases or mappings) read a
//! small slice instead of the whole [`NodeFacts`](uniwrt_model::facts::NodeFacts).

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use ts_rs::TS;
use uniwrt_core::Timestamp;
use uniwrt_model::facts::{
    BatmanFacts, BoardFacts, Capabilities, DeviceFacts, FdbEntry, InterfaceFacts, LeaseFacts,
    NeighborFacts, NodeFacts, PhyFacts, PortMapping, RadioFacts, ServiceFacts, StationFacts,
    SystemFacts,
};

use crate::{ApiError, ApiResult};

/// Only the parts of a node's latest facts the caller asked for: every other part is omitted.
/// `collected_at` is `null` until any facts have arrived.
#[derive(Debug, Clone, Default, PartialEq, Serialize, TS)]
#[ts(export)]
pub struct NodeFactsSlice {
    pub collected_at: Option<Timestamp>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub board: Option<BoardFacts>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub system: Option<SystemFacts>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub capabilities: Option<Capabilities>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub interfaces: Option<Vec<InterfaceFacts>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub devices: Option<Vec<DeviceFacts>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub phys: Option<Vec<PhyFacts>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub radios: Option<Vec<RadioFacts>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub stations: Option<Vec<StationFacts>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub leases: Option<Vec<LeaseFacts>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub port_mappings: Option<Vec<PortMapping>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub neighbors: Option<Vec<NeighborFacts>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub fdb: Option<Vec<FdbEntry>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub batman: Option<Vec<BatmanFacts>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub config: Option<BTreeMap<String, String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub services: Option<ServiceFacts>,
}

/// One part of [`NodeFacts`] a caller may name in `?sets=`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum FactSet {
    Board,
    System,
    Capabilities,
    Interfaces,
    Devices,
    Phys,
    Radios,
    Stations,
    Leases,
    PortMappings,
    Neighbors,
    Fdb,
    Batman,
    Config,
    Services,
}

impl FactSet {
    const ALL: [Self; 15] = [
        Self::Board,
        Self::System,
        Self::Capabilities,
        Self::Interfaces,
        Self::Devices,
        Self::Phys,
        Self::Radios,
        Self::Stations,
        Self::Leases,
        Self::PortMappings,
        Self::Neighbors,
        Self::Fdb,
        Self::Batman,
        Self::Config,
        Self::Services,
    ];

    const fn name(self) -> &'static str {
        match self {
            Self::Board => "board",
            Self::System => "system",
            Self::Capabilities => "capabilities",
            Self::Interfaces => "interfaces",
            Self::Devices => "devices",
            Self::Phys => "phys",
            Self::Radios => "radios",
            Self::Stations => "stations",
            Self::Leases => "leases",
            Self::PortMappings => "port_mappings",
            Self::Neighbors => "neighbors",
            Self::Fdb => "fdb",
            Self::Batman => "batman",
            Self::Config => "config",
            Self::Services => "services",
        }
    }

    fn parse_list(text: &str) -> ApiResult<BTreeSet<Self>> {
        let mut sets = BTreeSet::new();
        for name in text.split(',') {
            let name = name.trim();
            let set = Self::ALL
                .into_iter()
                .find(|set| set.name() == name)
                .ok_or_else(|| {
                    let names: Vec<String> =
                        Self::ALL.iter().map(|set| set.name().to_owned()).collect();
                    ApiError::BadRequest(format!(
                        "Unknown facts set {name:?}: use {}",
                        names.join(", ")
                    ))
                })?;
            sets.insert(set);
        }
        Ok(sets)
    }
}

/// The query of the facts slice route: comma-separated [`FactSet`] names.
#[derive(Debug, Deserialize)]
pub(crate) struct FactsQuery {
    pub(crate) sets: String,
}

impl NodeFactsSlice {
    /// `facts` with only the parts named in `sets` (comma-separated) filled; every part is left
    /// out when no facts have arrived.
    pub(crate) fn parse(facts: Option<&NodeFacts>, sets: &str) -> ApiResult<Self> {
        let sets = FactSet::parse_list(sets)?;
        let Some(facts) = facts else {
            return Ok(Self::default());
        };
        let has = |set| sets.contains(&set);
        Ok(Self {
            collected_at: Some(facts.collected_at),
            board: has(FactSet::Board).then(|| facts.board.clone()),
            system: has(FactSet::System).then(|| facts.system.clone()),
            capabilities: has(FactSet::Capabilities).then(|| facts.capabilities.clone()),
            interfaces: has(FactSet::Interfaces).then(|| facts.interfaces.clone()),
            devices: has(FactSet::Devices).then(|| facts.devices.clone()),
            phys: has(FactSet::Phys).then(|| facts.phys.clone()),
            radios: has(FactSet::Radios).then(|| facts.radios.clone()),
            stations: has(FactSet::Stations).then(|| facts.stations.clone()),
            leases: has(FactSet::Leases).then(|| facts.leases.clone()),
            port_mappings: has(FactSet::PortMappings).then(|| facts.port_mappings.clone()),
            neighbors: has(FactSet::Neighbors).then(|| facts.neighbors.clone()),
            fdb: has(FactSet::Fdb).then(|| facts.fdb.clone()),
            batman: has(FactSet::Batman).then(|| facts.batman.clone()),
            config: has(FactSet::Config).then(|| facts.config.clone()),
            services: has(FactSet::Services).then(|| facts.services.clone()),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_facts_sets_and_refuses_unknown_names() {
        let facts = NodeFacts::default();
        let slice = NodeFactsSlice::parse(Some(&facts), "interfaces, leases").unwrap();
        assert_eq!(slice.collected_at, Some(facts.collected_at));
        assert!(slice.interfaces.is_some());
        assert!(slice.leases.is_some());
        assert!(slice.radios.is_none());
        assert!(
            NodeFactsSlice::parse(None, "interfaces")
                .unwrap()
                .interfaces
                .is_none()
        );
        assert!(NodeFactsSlice::parse(Some(&facts), "interfaces,nope").is_err());
        assert!(NodeFactsSlice::parse(Some(&facts), "").is_err());
        assert!(NodeFactsSlice::parse(Some(&facts), "interfaces,").is_err());
    }
}
