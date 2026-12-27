//! What travels over `/api/v1/ws`: the client's [`ClientMessage`] and the server's
//! [`ServerMessage`]s, tagged by `type` and naming the topic as the client spelled it.

use std::{
    collections::{BTreeMap, BTreeSet},
    net::IpAddr,
    sync::Arc,
};

use serde::{Deserialize, Serialize};
use ts_rs::TS;
use uniwrt_clients::{Client, ClientKind, ClientSample};
use uniwrt_core::{MacAddr, NodeId, Timestamp};
use uniwrt_model::{
    alerts::AlertRecord,
    apply::AppliedRevision,
    client::{ClientMedium, ClientSession},
    diag::{DiagEnd, DiagLine, DiagRun},
    drift::DriftState,
    event::{NodeEvent, Roam},
    events::EventRecord,
    facts::{
        BatmanFacts, BoardFacts, Capabilities, DeviceFacts, FdbEntry, InterfaceFacts, LeaseFacts,
        NeighborFacts, NodeFacts, PhyFacts, PortMapping, RadioFacts, ServiceFacts, StationFacts,
        SystemFacts,
    },
    job::Job,
    log::LogRecord,
    site::revision::RevisionMeta,
    status::NodeStatus,
};
use uniwrt_node::proto::ops::Set;
use uniwrt_rf::RfView;
use uniwrt_topo::{Topology, TopologyDelta, Traffic};

use crate::{
    ClientDetail,
    nodes::{NodeDetail, NodeSummary},
};

/// Replaces the connection's topics with these: new ones answer with a snapshot, and topics
/// left out stop.
#[derive(Debug, Deserialize, TS)]
#[serde(deny_unknown_fields)]
#[ts(export)]
pub struct ClientMessage {
    pub sub: Vec<String>,
}

#[derive(Debug, Serialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
#[ts(export)]
pub enum ServerMessage {
    /// Every node, when `fleet` is subscribed and after a resync.
    FleetSnapshot {
        topic: String,
        nodes: Vec<NodeSummary>,
    },
    /// Nodes whose summary changed, and nodes no longer adopted.
    FleetDelta {
        topic: String,
        nodes: Vec<NodeSummary>,
        removed: Vec<NodeId>,
    },
    NodeSnapshot {
        topic: String,
        node: NodeDetail,
    },
    /// What changed since the last message: the status, the parts of the facts that changed,
    /// and what happened, oldest first.
    NodeDelta {
        topic: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        status: Option<NodeStatus>,
        #[serde(skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        facts: Option<Box<FactsPatch>>,
        events: Vec<TimedEvent>,
        /// Roams from or to the node.
        roams: Vec<TimedRoam>,
        /// The controller stopped watching the node.
        removed: bool,
    },
    /// The newest entries stored before the subscription, oldest first.
    LogSnapshot {
        topic: String,
        entries: Vec<LogRecord>,
    },
    /// Entries stored since, oldest first; `dropped` counts those the topic could not keep up
    /// with (the client can read them back).
    LogDelta {
        topic: String,
        entries: Vec<LogRecord>,
        dropped: u64,
    },
    /// The newest events recorded before the subscription, oldest first.
    EventsSnapshot {
        topic: String,
        events: Vec<EventRecord>,
    },
    /// Events recorded since, and those that folded repeats (the same id, as they are now),
    /// oldest first.
    EventsDelta {
        topic: String,
        events: Vec<EventRecord>,
    },
    /// The alerts firing, newest first.
    AlertsSnapshot {
        topic: String,
        alerts: Vec<AlertRecord>,
    },
    /// Alerts stored since (opened, changed, resolved or acknowledged), as they are now, by id.
    AlertsDelta {
        topic: String,
        alerts: Vec<AlertRecord>,
    },
    /// The latest jobs, newest first.
    JobsSnapshot {
        topic: String,
        jobs: Vec<Job>,
    },
    /// Jobs that started or changed, each as it is now.
    JobsDelta {
        topic: String,
        jobs: Vec<Job>,
    },
    /// The fleet's topology, when `topology` is subscribed and after a resync.
    TopologySnapshot {
        topic: String,
        topology: Arc<Topology>,
    },
    /// What changed in the topology since the last message.
    TopologyDelta {
        topic: String,
        delta: TopologyDelta,
    },
    /// Every client, when `clients` is subscribed and after a resync.
    ClientsSnapshot {
        topic: String,
        clients: Vec<Arc<Client>>,
    },
    /// Clients whose view changed, as they are now, and clients forgotten.
    ClientsDelta {
        topic: String,
        clients: Vec<Arc<Client>>,
        removed: Vec<MacAddr>,
    },
    /// Lightweight summaries of every client, when `client-summaries` is subscribed and
    /// after a resync.
    ClientSummariesSnapshot {
        topic: String,
        clients: Vec<ClientSummary>,
    },
    /// Summaries of clients whose projected fields changed, and clients forgotten.
    ClientSummariesDelta {
        topic: String,
        clients: Vec<ClientSummary>,
        removed: Vec<MacAddr>,
    },
    /// One client, when `client:<mac>` is subscribed and after a resync.
    ClientSnapshot {
        topic: String,
        client: ClientDetail,
    },
    /// What changed about the client: its view, new samples (oldest first), and sessions
    /// started, ended or changed (replace by `start`).
    ClientDelta {
        topic: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        client: Option<Arc<Client>>,
        samples: Vec<ClientSample>,
        sessions: Vec<ClientSession>,
        /// The client was forgotten.
        removed: bool,
    },
    /// The clients the dashboard's cards add up to, when `dashboard` is subscribed and after a
    /// resync, with the named clients it labels events and alerts with.
    DashboardSnapshot {
        topic: String,
        summary: DashboardSummary,
        names: Vec<DashboardClientName>,
    },
    /// The summary when it changed, and every named client when a name changed (added, renamed
    /// or removed).
    DashboardDelta {
        topic: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        summary: Option<DashboardSummary>,
        #[serde(skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        names: Option<Vec<DashboardClientName>>,
    },
    /// RF insight's view: when `rf` is subscribed, after a resync, and whenever it changes.
    Rf {
        topic: String,
        view: Arc<RfView>,
    },
    /// The site's latest revision (`None` before the first), the revision each node holds and
    /// drift (when drift detection runs): when `config` is subscribed, after a resync, and
    /// whenever any of them changes.
    Config {
        topic: String,
        head: Option<RevisionMeta>,
        applied: Vec<AppliedRevision>,
        #[serde(skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        drift: Option<Arc<DriftState>>,
    },
    /// A diagnostics run with the lines kept (D-141): when `diag:<id>` is subscribed and after
    /// a resync.
    DiagSnapshot {
        topic: String,
        run: DiagRun,
    },
    /// The lines a run added since (append them; drop lines from the start until `dropped`
    /// have gone), and how it ended once it has.
    DiagDelta {
        topic: String,
        lines: Vec<DiagLine>,
        dropped: u32,
        end: Option<DiagEnd>,
    },
    /// A topic was refused (and is not subscribed), or the message was not understood (no
    /// topic).
    Error {
        topic: Option<String>,
        message: String,
    },
}

/// The dashboard's client cards, computed server-side over every client so the page does not
/// subscribe to the full `clients` topic.
#[derive(Debug, Clone, PartialEq, Serialize, TS)]
#[ts(export)]
pub struct DashboardSummary {
    pub clients: DashboardClients,
    /// The five online clients moving the most traffic now, busiest first.
    pub top_clients: Vec<DashboardClient>,
    pub experience: DashboardExperience,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[ts(export)]
pub struct DashboardClients {
    pub online: u32,
    /// Online over Wi-Fi (and how many of those have a weak signal).
    pub wifi: u32,
    pub weak: u32,
    pub wired: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[ts(export)]
pub struct DashboardExperience {
    /// The mean experience score of the online Wi-Fi clients that have one, rounded; `null`
    /// without any.
    pub score: Option<u8>,
    pub spread: DashboardScoreSpread,
    /// The access point with the lowest mean experience among its scored online clients.
    pub worst_node: Option<DashboardNodeScore>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[ts(export)]
pub struct DashboardScoreSpread {
    pub ok: u32,
    pub warn: u32,
    pub crit: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[ts(export)]
pub struct DashboardNodeScore {
    pub node: NodeId,
    pub score: u8,
    pub count: u32,
}

/// One of the busiest clients, with only what its dashboard row shows.
#[derive(Debug, Clone, PartialEq, Serialize, TS)]
#[ts(export)]
pub struct DashboardClient {
    pub mac: MacAddr,
    pub alias: Option<String>,
    pub hostname: Option<String>,
    pub kind: ClientKind,
    pub connection: Option<DashboardClientConnection>,
}

#[derive(Debug, Clone, PartialEq, Serialize, TS)]
#[ts(export)]
pub struct DashboardClientConnection {
    pub node: Option<NodeId>,
    pub upstream_name: Option<String>,
    pub traffic: Option<Traffic>,
}

/// A client's name for the events and alerts that mention its MAC address.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[ts(export)]
pub struct DashboardClientName {
    pub mac: MacAddr,
    pub name: String,
}

/// The lightweight projection of a client that pages like the client list and topology read
/// without subscribing to every full client view.
#[derive(Debug, Clone, PartialEq, Serialize, TS)]
#[ts(export)]
pub struct ClientSummary {
    pub mac: MacAddr,
    pub alias: Option<String>,
    pub hostname: Option<String>,
    pub ips: Vec<IpAddr>,
    pub online: bool,
    pub connection: Option<ClientSummaryConnection>,
}

/// Where a summarized client is connected (or was last connected).
#[derive(Debug, Clone, PartialEq, Serialize, TS)]
#[ts(export)]
pub struct ClientSummaryConnection {
    pub node: Option<NodeId>,
    pub medium: ClientMedium,
    pub upstream_name: Option<String>,
    pub ssid: Option<String>,
}

/// The parts of a node's facts that changed: replace each one present.
#[derive(Debug, Clone, PartialEq, Serialize, TS)]
pub struct FactsPatch {
    pub collected_at: Timestamp,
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

impl FactsPatch {
    /// The parts of `facts` that the collect `sets` fill.
    pub(crate) fn new(facts: &Arc<NodeFacts>, sets: &BTreeSet<Set>) -> Self {
        let has = |set| sets.contains(&set);
        Self {
            collected_at: facts.collected_at,
            board: has(Set::Board).then(|| facts.board.clone()),
            system: has(Set::System).then(|| facts.system.clone()),
            capabilities: has(Set::Capabilities).then(|| facts.capabilities.clone()),
            interfaces: has(Set::Interfaces).then(|| facts.interfaces.clone()),
            devices: has(Set::Devices).then(|| facts.devices.clone()),
            phys: has(Set::Phys).then(|| facts.phys.clone()),
            radios: has(Set::Radios).then(|| facts.radios.clone()),
            stations: has(Set::Stations).then(|| facts.stations.clone()),
            leases: has(Set::Leases).then(|| facts.leases.clone()),
            port_mappings: has(Set::Leases).then(|| facts.port_mappings.clone()),
            neighbors: has(Set::Neighbors).then(|| facts.neighbors.clone()),
            fdb: has(Set::Neighbors).then(|| facts.fdb.clone()),
            batman: has(Set::Batman).then(|| facts.batman.clone()),
            config: has(Set::Config).then(|| facts.config.clone()),
            services: has(Set::Services).then(|| facts.services.clone()),
        }
    }
}

/// Something a node reported, as the engine stamped it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
pub struct TimedEvent {
    /// When it arrived, on the controller's clock.
    pub at: Timestamp,
    /// When it happened, on the node's clock (which may be skewed).
    pub reported_at: Option<Timestamp>,
    pub event: NodeEvent,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
pub struct TimedRoam {
    pub at: Timestamp,
    pub roam: Roam,
}
