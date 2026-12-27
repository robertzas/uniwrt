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

macro_rules! fact_sets {
    ($($variant:ident => $name:literal),+ $(,)?) => {
        /// One part of [`NodeFacts`] a caller may name in `?sets=`.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
        enum FactSet {
            $($variant),+
        }

        impl FactSet {
            /// Every set; generated with the enum so no variant can be left out.
            const ALL: &'static [Self] = &[$(Self::$variant),+];

            const fn name(self) -> &'static str {
                match self {
                    $(Self::$variant => $name),+
                }
            }
        }
    };
}

fact_sets!(
    Board => "board",
    System => "system",
    Capabilities => "capabilities",
    Interfaces => "interfaces",
    Devices => "devices",
    Phys => "phys",
    Radios => "radios",
    Stations => "stations",
    Leases => "leases",
    PortMappings => "port_mappings",
    Neighbors => "neighbors",
    Fdb => "fdb",
    Batman => "batman",
    Config => "config",
    Services => "services",
);

impl FactSet {
    fn parse_list(text: &str) -> ApiResult<BTreeSet<Self>> {
        let mut sets = BTreeSet::new();
        for name in text.split(',') {
            let name = name.trim();
            let set = Self::ALL
                .iter()
                .copied()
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
        // Destructured without `..`: a new NodeFacts field fails this compile until the slice,
        // FactSet and TypeScript contract include it too.
        let NodeFacts {
            collected_at,
            board,
            system,
            capabilities,
            interfaces,
            devices,
            phys,
            radios,
            stations,
            leases,
            port_mappings,
            neighbors,
            fdb,
            batman,
            config,
            services,
        } = facts;
        Ok(Self {
            collected_at: Some(*collected_at),
            board: has(FactSet::Board).then(|| board.clone()),
            system: has(FactSet::System).then(|| system.clone()),
            capabilities: has(FactSet::Capabilities).then(|| capabilities.clone()),
            interfaces: has(FactSet::Interfaces).then(|| interfaces.clone()),
            devices: has(FactSet::Devices).then(|| devices.clone()),
            phys: has(FactSet::Phys).then(|| phys.clone()),
            radios: has(FactSet::Radios).then(|| radios.clone()),
            stations: has(FactSet::Stations).then(|| stations.clone()),
            leases: has(FactSet::Leases).then(|| leases.clone()),
            port_mappings: has(FactSet::PortMappings).then(|| port_mappings.clone()),
            neighbors: has(FactSet::Neighbors).then(|| neighbors.clone()),
            fdb: has(FactSet::Fdb).then(|| fdb.clone()),
            batman: has(FactSet::Batman).then(|| batman.clone()),
            config: has(FactSet::Config).then(|| config.clone()),
            services: has(FactSet::Services).then(|| services.clone()),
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

    #[test]
    fn every_fact_set_matches_the_slice_and_typescript_contract() {
        // Destructuring without `..` also guards the slice mapping: adding a NodeFacts field
        // breaks the compile until this test and `parse` cover it.
        fn check_field_coverage(facts: &NodeFacts) {
            let NodeFacts {
                collected_at: _,
                board: _,
                system: _,
                capabilities: _,
                interfaces: _,
                devices: _,
                phys: _,
                radios: _,
                stations: _,
                leases: _,
                port_mappings: _,
                neighbors: _,
                fdb: _,
                batman: _,
                config: _,
                services: _,
            } = facts;
        }
        let facts = NodeFacts::default();
        check_field_coverage(&facts);
        let names: Vec<&str> = FactSet::ALL.iter().map(|set| set.name()).collect();
        let slice = NodeFactsSlice::parse(Some(&facts), &names.join(",")).unwrap();
        let value = serde_json::to_value(&slice).unwrap();
        let mut keys: Vec<String> = value.as_object().unwrap().keys().cloned().collect();
        keys.sort();
        let mut expected: Vec<String> = std::iter::once("collected_at".to_owned())
            .chain(names.iter().map(|name| (*name).to_owned()))
            .collect();
        expected.sort();
        assert_eq!(keys, expected);

        // The hand-written `NodeFactsSet` union in web/src/lib/api.ts and the generated slice
        // type carry every set name and field.
        let api_ts = include_str!("../../../web/src/lib/api.ts");
        let union = api_ts
            .split_once("export type NodeFactsSet =")
            .and_then(|(_, rest)| rest.split_once(';'))
            .map(|(union, _)| union)
            .expect("NodeFactsSet union");
        let mut ts_names: Vec<String> = union
            .split('"')
            .skip(1)
            .step_by(2)
            .map(str::to_owned)
            .collect();
        ts_names.sort();
        let mut expected_ts: Vec<String> = names.iter().map(|name| (*name).to_owned()).collect();
        expected_ts.sort();
        assert_eq!(ts_names, expected_ts);
        let slice_ts = include_str!("../../../web/src/api/gen/NodeFactsSlice.ts");
        assert!(slice_ts.contains("collected_at: Timestamp | null"));
        for set in FactSet::ALL {
            assert!(
                slice_ts.contains(&format!("{}?:", set.name())),
                "NodeFactsSlice.ts lacks {}",
                set.name()
            );
        }
    }
}
