//! A connection's subscriptions. Each topic answers with a snapshot when subscribed, then
//! gathers what the bus announces about it until the next [`flush`](Subscriptions::flush),
//! which turns it into at most one delta per topic: changes merge (a node's latest status, the
//! union of the facts' changed parts, the topology against the one the client has, each
//! client's latest view), while events, roams, samples and log entries queue up to a cap.

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::Arc,
};

use tracing::warn;
use uniwrt_core::{JobId, LogId, NodeId};
use uniwrt_engine::{Event, Interest};
use uniwrt_model::{
    job::{Job, JobKind},
    log::{LogFilter, LogRecord, Severity},
    node::Node,
};
use uniwrt_node::proto::ops::Set;
use uniwrt_rf::RfView;
use uniwrt_store::{LogRepo as _, NodeRepo as _};
use uniwrt_topo::Topology;

use super::{
    message::{FactsPatch, ServerMessage, TimedEvent, TimedRoam},
    subs_alerts::AlertsPending,
    subs_clients::{ClientPending, ClientSummariesPending, ClientsPending},
    subs_config,
    subs_dashboard::DashboardPending,
    subs_diag::DiagPending,
    subs_events::EventsPending,
    topic::{BadTopic, Topic},
};
use crate::{
    Api,
    jobs::DEFAULT_LIMIT,
    nodes::{NodeDetail, NodeSummary},
};

/// The most topics one connection may hold.
pub(crate) const MAX_TOPICS: usize = 32;
/// The most events (and roams) a node's topic keeps between flushes; older ones are dropped.
const MAX_EVENTS: usize = 256;
/// The most log entries a logs topic keeps between flushes; older ones are dropped and counted.
const MAX_LOG_ENTRIES: usize = 1_000;
/// The stored entries a logs topic's snapshot carries, the newest.
const LOG_SNAPSHOT: usize = 200;

#[derive(Default)]
pub(crate) struct Subscriptions {
    /// By the name the client gave, which every message about the topic carries.
    topics: BTreeMap<String, Sub>,
}

struct Sub {
    pending: Pending,
    /// Fast telemetry for a viewed node.
    _interest: Option<Interest>,
}

enum Pending {
    Fleet {
        /// The adopted nodes, read with the snapshot and as unknown ones show up.
        records: BTreeMap<NodeId, Node>,
        /// The summaries the client has, so that unchanged ones are not sent again.
        sent: BTreeMap<NodeId, NodeSummary>,
        dirty: BTreeSet<NodeId>,
        removed: BTreeSet<NodeId>,
    },
    Node {
        node: NodeId,
        status: bool,
        sets: BTreeSet<Set>,
        events: VecDeque<TimedEvent>,
        roams: VecDeque<TimedRoam>,
        removed: bool,
    },
    Logs {
        filter: LogFilter,
        /// The newest entry the snapshot had: entries stored before it are not sent again.
        after: Option<LogId>,
        entries: VecDeque<LogRecord>,
        dropped: u64,
    },
    Jobs {
        /// The latest state of each job changed since the last flush.
        changed: BTreeMap<JobId, Arc<Job>>,
    },
    Topology {
        /// The topology the client has, and the newest one announced since.
        sent: Arc<Topology>,
        latest: Option<Arc<Topology>>,
    },
    Clients(ClientsPending),
    ClientSummaries(ClientSummariesPending),
    Client(Box<ClientPending>),
    Dashboard(DashboardPending),
    Events(EventsPending),
    Alerts(AlertsPending),
    /// The newest view announced since the last flush.
    Rf {
        sent: Arc<RfView>,
        latest: Option<Arc<RfView>>,
    },
    /// Read fresh on each change ([`Subscriptions::config`]).
    Config,
    Diag(Box<DiagPending>),
}

impl Subscriptions {
    /// Notes events buffered by the connection's bus before a snapshot is read, applying them to
    /// the topics already held; topics about to subscribe then snapshot the state that already
    /// includes them, so they never replay a pre-snapshot delta over a newer snapshot.
    pub(crate) async fn set_after(
        &mut self,
        api: &Api,
        names: Vec<String>,
        buffered: impl IntoIterator<Item = Event>,
    ) -> Vec<ServerMessage> {
        let mut out = self.apply_events(api, buffered).await;
        out.extend(self.set(api, names).await);
        out
    }

    /// Makes `names` the subscribed topics; returns the new topics' snapshots and the errors.
    pub(crate) async fn set(&mut self, api: &Api, names: Vec<String>) -> Vec<ServerMessage> {
        let names: BTreeSet<String> = names.into_iter().collect();
        if names.len() > MAX_TOPICS {
            return vec![ServerMessage::Error {
                topic: None,
                message: format!("A connection subscribes to at most {MAX_TOPICS} topics"),
            }];
        }
        self.topics.retain(|name, _| names.contains(name));
        let mut out = Vec::new();
        for name in names {
            if self.topics.contains_key(&name) {
                continue;
            }
            match subscribe(api, &name).await {
                Ok((sub, snapshot)) => {
                    self.topics.insert(name, sub);
                    out.push(snapshot);
                }
                Err(BadTopic(message)) => out.push(ServerMessage::Error {
                    topic: Some(name),
                    message,
                }),
            }
        }
        out
    }

    /// Snapshots every topic again, as after missing events, after applying any events buffered
    /// before the resync to the old topics (their snapshots replace them).
    #[cfg(test)]
    pub(crate) async fn resync_after(
        &mut self,
        api: &Api,
        buffered: impl IntoIterator<Item = Event>,
    ) -> Vec<ServerMessage> {
        let mut out = self.apply_events(api, buffered).await;
        out.extend(self.resync(api).await);
        out
    }

    /// Snapshots every topic again, as after missing events. A topic that fails (its node
    /// went) is dropped with an error.
    pub(crate) async fn resync(&mut self, api: &Api) -> Vec<ServerMessage> {
        let mut out = Vec::new();
        for name in self.topics.keys().cloned().collect::<Vec<_>>() {
            self.renew(api, name, false, &mut out).await;
        }
        out
    }

    /// Applies bus events that were buffered before a snapshot, including drift's fresh config.
    pub(crate) async fn apply_events(
        &mut self,
        api: &Api,
        buffered: impl IntoIterator<Item = Event>,
    ) -> Vec<ServerMessage> {
        let mut out = Vec::new();
        for event in buffered {
            if matches!(event, Event::Drift { .. }) {
                out.extend(self.config(api).await);
            } else {
                self.apply(api, &event).await;
            }
        }
        out
    }

    /// Snapshots the topic `name` again into `out`, or drops it with an error. With
    /// `keep_node_deltas`, a node topic's buffered events, roams and removal are carried over.
    async fn renew(
        &mut self,
        api: &Api,
        name: String,
        keep_node_deltas: bool,
        out: &mut Vec<ServerMessage>,
    ) {
        // Buffered events, roams and removals are deltas the snapshot doesn't carry: keep them
        // when the record changed under a live topic (a job ended, a role changed).
        let carried = match self.topics.get(&name).map(|sub| &sub.pending) {
            Some(Pending::Node {
                events,
                roams,
                removed,
                ..
            }) if keep_node_deltas => Some((events.clone(), roams.clone(), *removed)),
            _ => None,
        };
        // The new interest is taken before the old one goes, so telemetry stays fast.
        match subscribe(api, &name).await {
            Ok((mut sub, snapshot)) => {
                if let Some((events, roams, removed)) = carried
                    && let Pending::Node {
                        events: next_events,
                        roams: next_roams,
                        removed: next_removed,
                        ..
                    } = &mut sub.pending
                {
                    *next_events = events;
                    *next_roams = roams;
                    *next_removed = removed;
                }
                self.topics.insert(name, sub);
                out.push(snapshot);
            }
            Err(BadTopic(message)) => {
                self.topics.remove(&name);
                out.push(ServerMessage::Error {
                    topic: Some(name),
                    message,
                });
            }
        }
    }

    /// After a job on nodes ended ([`job_ended`]): their records, which it may have changed (a
    /// manage job's mode, an apply's addresses), read again for the `fleet` topics (sent with
    /// the next flush) and the `node:<id>` topics (snapshotted again), and the `config` topics
    /// after an apply.
    pub(crate) async fn job_ended(&mut self, api: &Api, job: &Job) -> Vec<ServerMessage> {
        let nodes: BTreeSet<NodeId> = job
            .node
            .into_iter()
            .chain(job.nodes.iter().map(|node| node.node))
            .collect();
        let mut out = self.records_changed(api, &nodes).await;
        if subs_config::changes_config(job) {
            out.extend(self.config(api).await);
        }
        out
    }

    /// The records of `nodes` read again for the `fleet` topics (sent with the next flush) and
    /// their `node:<id>` topics snapshotted again: after a job, or a role change.
    pub(crate) async fn records_changed(
        &mut self,
        api: &Api,
        nodes: &BTreeSet<NodeId>,
    ) -> Vec<ServerMessage> {
        let mut renew = Vec::new();
        for (name, sub) in &mut self.topics {
            match &mut sub.pending {
                Pending::Fleet {
                    records,
                    sent,
                    dirty,
                    removed,
                } => {
                    for &node in nodes {
                        match api.store().node(node).await {
                            Ok(Some(record)) => {
                                records.insert(node, record);
                                dirty.insert(node);
                            }
                            Ok(None) => {
                                records.remove(&node);
                                dirty.remove(&node);
                                if sent.remove(&node).is_some() {
                                    removed.insert(node);
                                }
                            }
                            Err(err) => {
                                warn!(%err, node_id = %node, "cannot read a node for the fleet topic");
                            }
                        }
                    }
                }
                Pending::Node { node, .. } if nodes.contains(node) => renew.push(name.clone()),
                _ => {}
            }
        }
        let mut out = Vec::new();
        for name in renew {
            self.renew(api, name, true, &mut out).await;
        }
        out
    }

    /// Notes what `event` changes for each topic.
    pub(crate) async fn apply(&mut self, api: &Api, event: &Event) {
        for sub in self.topics.values_mut() {
            sub.pending.apply(api, event).await;
        }
    }

    /// Notes a job's change for the `jobs` topic.
    pub(crate) fn job(&mut self, job: &Arc<Job>) {
        for sub in self.topics.values_mut() {
            if let Pending::Jobs { changed } = &mut sub.pending {
                changed.insert(job.id, Arc::clone(job));
            }
        }
    }

    /// The `config` topics read again, after a save, a restore or an apply that ended. A topic
    /// that cannot be read is dropped with an error.
    pub(crate) async fn config(&mut self, api: &Api) -> Vec<ServerMessage> {
        let names: Vec<String> = self
            .topics
            .iter()
            .filter(|(_, sub)| matches!(sub.pending, Pending::Config))
            .map(|(name, _)| name.clone())
            .collect();
        let mut out = Vec::new();
        for name in names {
            match subs_config::read(api, name.clone()).await {
                Ok(message) => out.push(message),
                Err(BadTopic(message)) => {
                    self.topics.remove(&name);
                    out.push(ServerMessage::Error {
                        topic: Some(name),
                        message,
                    });
                }
            }
        }
        out
    }

    /// Notes what a diagnostics run added for its `diag` topics, sent with the next flush
    /// (so nothing to send now).
    pub(crate) fn diag(&mut self, update: &uniwrt_engine::DiagUpdate) -> Vec<ServerMessage> {
        for sub in self.topics.values_mut() {
            if let Pending::Diag(pending) = &mut sub.pending {
                pending.apply(update);
            }
        }
        Vec::new()
    }

    /// One delta per topic with something to tell.
    pub(crate) fn flush(&mut self, api: &Api) -> Vec<ServerMessage> {
        self.topics
            .iter_mut()
            .filter_map(|(name, sub)| sub.pending.flush(api, name))
            .collect()
    }
}

/// A logs topic: the newest entries stored, then those stored after them.
async fn logs(
    api: &Api,
    topic: String,
    filter: LogFilter,
) -> Result<(Sub, ServerMessage), BadTopic> {
    let mut entries = api
        .store()
        .logs(filter.clone(), None, LOG_SNAPSHOT)
        .await
        .map_err(|err| {
            warn!(%err, "cannot read the logs for a WS topic");
            BadTopic("The controller cannot read its logs; its log has the details".to_owned())
        })?;
    entries.reverse();
    let pending = Pending::Logs {
        filter,
        after: entries.iter().map(|record| record.id).max(),
        entries: VecDeque::new(),
        dropped: 0,
    };
    Ok((
        sub(pending, None),
        ServerMessage::LogSnapshot { topic, entries },
    ))
}

/// The fleet topic's state and snapshot: every adopted node's summary.
async fn fleet(api: &Api, topic: String) -> Result<(Sub, ServerMessage), BadTopic> {
    let records: BTreeMap<_, _> = api
        .store()
        .nodes()
        .await
        .map_err(|err| unavailable(&err))?
        .into_iter()
        .map(|node| (node.id, node))
        .collect();
    let views: BTreeMap<_, _> = api.fleet().all().into_iter().collect();
    let sent: BTreeMap<_, _> = records
        .values()
        .map(|node| (node.id, NodeSummary::new(node, views.get(&node.id))))
        .collect();
    let snapshot = ServerMessage::FleetSnapshot {
        topic,
        nodes: sent.values().cloned().collect(),
    };
    let pending = Pending::Fleet {
        records,
        sent,
        dirty: BTreeSet::new(),
        removed: BTreeSet::new(),
    };
    Ok((sub(pending, None), snapshot))
}

/// Whether `job` ended a lifecycle job that may have changed node records, a node's topic, or
/// what the site's nodes hold (`config`). Other finished jobs (speed tests, firmware upgrades,
/// backups, package changes) don't change those records, so their end needs no resync here.
pub(crate) fn job_ended(job: &Job) -> bool {
    job.finished_at.is_some()
        && matches!(
            job.kind,
            JobKind::Adopt
                | JobKind::Manage
                | JobKind::Unmanage
                | JobKind::Apply
                | JobKind::Restore
                | JobKind::Decommission
                | JobKind::Forget
                | JobKind::Replace
                | JobKind::Reset
                | JobKind::Retrust
        )
}

/// Subscribes to the topic named `name`: its state and snapshot.
#[allow(clippy::too_many_lines)]
async fn subscribe(api: &Api, name: &str) -> Result<(Sub, ServerMessage), BadTopic> {
    let topic = name.to_owned();
    Ok(match Topic::parse(name)? {
        Topic::Fleet => fleet(api, topic).await?,
        Topic::Node(node) => {
            let record = read_node(api, node).await?;
            let interest = api.fleet().focus(node);
            let snapshot = ServerMessage::NodeSnapshot {
                topic,
                node: NodeDetail::new(record, api.fleet().node(node)),
            };
            let pending = Pending::Node {
                node,
                status: false,
                sets: BTreeSet::new(),
                events: VecDeque::new(),
                roams: VecDeque::new(),
                removed: false,
            };
            (sub(pending, interest), snapshot)
        }
        Topic::Logs { node, host, min } => {
            let filter = LogFilter {
                nodes: node.into_iter().collect(),
                hosts: host.into_iter().collect(),
                min: (min != Severity::Debug).then_some(min),
                ..LogFilter::default()
            };
            logs(api, topic, filter).await?
        }
        Topic::Jobs => {
            let jobs = api.jobs().jobs(DEFAULT_LIMIT).await.map_err(|err| {
                warn!(%err, "cannot read the jobs for a WS topic");
                BadTopic("The controller cannot read its jobs; its log has the details".to_owned())
            })?;
            let snapshot = ServerMessage::JobsSnapshot { topic, jobs };
            let pending = Pending::Jobs {
                changed: BTreeMap::new(),
            };
            (sub(pending, None), snapshot)
        }
        Topic::Topology => {
            let sent = api.fleet().topology();
            let snapshot = ServerMessage::TopologySnapshot {
                topic,
                topology: Arc::clone(&sent),
            };
            let pending = Pending::Topology { sent, latest: None };
            (sub(pending, None), snapshot)
        }
        Topic::Clients => {
            let (pending, snapshot) = ClientsPending::subscribe(api, topic);
            (sub(Pending::Clients(pending), None), snapshot)
        }
        Topic::ClientSummaries => {
            let (pending, snapshot) = ClientSummariesPending::subscribe(api, topic);
            (sub(Pending::ClientSummaries(pending), None), snapshot)
        }
        Topic::Client(mac) => {
            let (pending, snapshot) = ClientPending::subscribe(api, topic, mac).await?;
            (sub(Pending::Client(Box::new(pending)), None), snapshot)
        }
        Topic::Dashboard => {
            let (pending, snapshot) = DashboardPending::subscribe(api, topic);
            (sub(Pending::Dashboard(pending), None), snapshot)
        }
        Topic::Events { node, min } => {
            let (pending, snapshot) = EventsPending::subscribe(api, topic, node, min).await?;
            (sub(Pending::Events(pending), None), snapshot)
        }
        Topic::Alerts => {
            let (pending, snapshot) = AlertsPending::subscribe(api, topic).await?;
            (sub(Pending::Alerts(pending), None), snapshot)
        }
        Topic::Rf => {
            let rf = api
                .rf()
                .map_err(|_| BadTopic("RF insight is not running".to_owned()))?;
            let view = rf.view();
            let sent = Arc::clone(&view);
            (
                sub(Pending::Rf { sent, latest: None }, None),
                ServerMessage::Rf { topic, view },
            )
        }
        Topic::Config => (
            sub(Pending::Config, None),
            subs_config::read(api, topic).await?,
        ),
        Topic::Diag(id) => {
            let (run, watch) = api.diag().watch(id).ok_or_else(|| {
                BadTopic(format!(
                    "There is no run {id}: runs are kept for 15 minutes after they end, and not \
                     across restarts"
                ))
            })?;
            let pending = DiagPending::new(&run, watch);
            (
                sub(Pending::Diag(Box::new(pending)), None),
                ServerMessage::DiagSnapshot { topic, run },
            )
        }
    })
}

const fn sub(pending: Pending, interest: Option<Interest>) -> Sub {
    Sub {
        pending,
        _interest: interest,
    }
}

async fn read_node(api: &Api, node: NodeId) -> Result<Node, BadTopic> {
    api.store()
        .node(node)
        .await
        .map_err(|err| unavailable(&err))?
        .ok_or_else(|| BadTopic(format!("There is no node {node}")))
}

fn unavailable(err: &uniwrt_store::Error) -> BadTopic {
    warn!(%err, "cannot read the nodes for a WS topic");
    BadTopic("The controller cannot read its nodes; its log has the details".to_owned())
}

impl Pending {
    async fn apply(&mut self, api: &Api, event: &Event) {
        match self {
            Self::Fleet {
                records,
                sent,
                dirty,
                removed,
            } => fleet_news(api, event, records, sent, dirty, removed).await,
            Self::Node {
                node,
                status,
                sets,
                events,
                roams,
                removed,
            } => match event {
                Event::Status { node: of, .. } if of == node => *status = true,
                Event::Facts {
                    node: of, changed, ..
                } if of == node => sets.extend(changed.iter().copied()),
                Event::Node {
                    node: of,
                    at,
                    reported_at,
                    event,
                } if of == node => push_capped(
                    events,
                    TimedEvent {
                        at: *at,
                        reported_at: *reported_at,
                        event: event.clone(),
                    },
                ),
                Event::Roam { at, roam } if roam.from.node == *node || roam.to.node == *node => {
                    push_capped(
                        roams,
                        TimedRoam {
                            at: *at,
                            roam: roam.clone(),
                        },
                    );
                }
                Event::Removed { node: of } if of == node => *removed = true,
                _ => {}
            },
            Self::Logs {
                filter,
                after,
                entries,
                dropped,
            } => {
                if let Event::Logged { records } = event {
                    entries.extend(
                        records
                            .iter()
                            .filter(|record| after.is_none_or(|after| record.id > after))
                            .filter(|record| filter.admits(record))
                            .cloned(),
                    );
                    let excess = entries.len().saturating_sub(MAX_LOG_ENTRIES);
                    entries.drain(..excess);
                    *dropped += excess as u64;
                }
            }
            Self::Topology { sent, latest } => {
                if let Event::Topology { topology } = event {
                    // Never let an older build roll the client back over a newer snapshot/delta.
                    let newest = latest.as_deref().unwrap_or(sent.as_ref());
                    if topology.at >= newest.at {
                        *latest = Some(Arc::clone(topology));
                    }
                }
            }
            Self::Clients(pending) => pending.apply(event),
            Self::ClientSummaries(pending) => pending.apply(event),
            Self::Client(pending) => pending.apply(api, event),
            Self::Dashboard(pending) => pending.apply(event),
            Self::Events(pending) => pending.apply(event),
            Self::Alerts(pending) => pending.apply(api, event).await,
            Self::Rf { sent, latest } => {
                if let Event::Rf { view } = event {
                    // When RF insight is running, its watch holds the newest view: reject an
                    // event that is already older than the live view (a pre-snapshot race).
                    if let Ok(rf) = api.rf() {
                        let current = rf.view();
                        if view.as_ref() != current.as_ref() {
                            return;
                        }
                    }
                    apply_rf(sent, latest, view);
                }
            }
            Self::Jobs { .. } | Self::Config | Self::Diag(_) => {}
        }
    }

    fn flush(&mut self, api: &Api, topic: &str) -> Option<ServerMessage> {
        match self {
            Self::Fleet {
                records,
                sent,
                dirty,
                removed,
            } => {
                let mut nodes = Vec::new();
                for node in std::mem::take(dirty) {
                    let Some(record) = records.get(&node) else {
                        continue;
                    };
                    let summary = NodeSummary::new(record, api.fleet().node(node).as_ref());
                    if sent.get(&node) != Some(&summary) {
                        sent.insert(node, summary.clone());
                        nodes.push(summary);
                    }
                }
                let removed: Vec<_> = std::mem::take(removed).into_iter().collect();
                (!nodes.is_empty() || !removed.is_empty()).then(|| ServerMessage::FleetDelta {
                    topic: topic.to_owned(),
                    nodes,
                    removed,
                })
            }
            Self::Node {
                node,
                status,
                sets,
                events,
                roams,
                removed,
            } => {
                if !*status && sets.is_empty() && events.is_empty() && roams.is_empty() && !*removed
                {
                    return None;
                }
                let view = api.fleet().node(*node);
                let status = std::mem::take(status)
                    .then(|| view.as_ref().map(|view| view.status.clone()))
                    .flatten();
                let sets = std::mem::take(sets);
                let facts = view
                    .as_ref()
                    .and_then(|view| view.facts.as_ref())
                    .filter(|_| !sets.is_empty())
                    .map(|facts| Box::new(FactsPatch::new(facts, &sets)));
                Some(ServerMessage::NodeDelta {
                    topic: topic.to_owned(),
                    status,
                    facts,
                    events: std::mem::take(events).into(),
                    roams: std::mem::take(roams).into(),
                    removed: std::mem::take(removed),
                })
            }
            Self::Logs {
                entries, dropped, ..
            } => (!entries.is_empty() || *dropped > 0).then(|| ServerMessage::LogDelta {
                topic: topic.to_owned(),
                entries: std::mem::take(entries).into(),
                dropped: std::mem::take(dropped),
            }),
            Self::Jobs { changed } => (!changed.is_empty()).then(|| ServerMessage::JobsDelta {
                topic: topic.to_owned(),
                jobs: std::mem::take(changed)
                    .into_values()
                    .map(|job| (*job).clone())
                    .collect(),
            }),
            Self::Topology { sent, latest } => {
                let latest = latest.take()?;
                let delta = sent.diff(&latest);
                *sent = latest;
                (!delta.is_empty()).then(|| ServerMessage::TopologyDelta {
                    topic: topic.to_owned(),
                    delta,
                })
            }
            Self::Clients(pending) => pending.flush(topic),
            Self::ClientSummaries(pending) => pending.flush(topic),
            Self::Client(pending) => pending.flush(topic),
            Self::Dashboard(pending) => pending.flush(api, topic),
            Self::Events(pending) => pending.flush(topic),
            Self::Alerts(pending) => pending.flush(topic),
            Self::Rf { sent, latest } => latest.take().map(|view| {
                *sent = Arc::clone(&view);
                ServerMessage::Rf {
                    topic: topic.to_owned(),
                    view,
                }
            }),
            Self::Config => None,
            Self::Diag(pending) => {
                let run = api.diag().get(pending.id());
                pending.flush(topic, run.as_ref())
            }
        }
    }
}

/// Applies an RF event to a topic's pending state, ignoring views no newer than what the client
/// already has or has queued, so a pre-snapshot event can never roll the client back.
fn apply_rf(sent: &Arc<RfView>, latest: &mut Option<Arc<RfView>>, view: &Arc<RfView>) {
    if sent.version != 0 || view.version != 0 {
        if view.version <= sent.version {
            return;
        }
        if let Some(latest) = latest.as_ref()
            && view.version <= latest.version
        {
            return;
        }
    }
    if **view == **sent {
        // The client already has this content; cancelling any pending change that returned to
        // it avoids replaying a stale duplicate.
        *latest = None;
    } else {
        *latest = Some(Arc::clone(view));
    }
}

/// Notes what `event` changes for the `fleet` topic: a node that changed, or one adopted or
/// let go of since the snapshot.
async fn fleet_news(
    api: &Api,
    event: &Event,
    records: &mut BTreeMap<NodeId, Node>,
    sent: &mut BTreeMap<NodeId, NodeSummary>,
    dirty: &mut BTreeSet<NodeId>,
    removed: &mut BTreeSet<NodeId>,
) {
    let Some(node) = event.node() else { return };
    let known = records.contains_key(&node);
    if !known || matches!(event, Event::Removed { .. }) {
        // A node adopted since the snapshot, or one the engine let go of, which
        // may still be adopted (it is then shown as stopped).
        match api.store().node(node).await {
            Ok(Some(record)) => {
                records.insert(node, record);
            }
            Ok(None) => {
                records.remove(&node);
                dirty.remove(&node);
                if sent.remove(&node).is_some() {
                    removed.insert(node);
                }
                return;
            }
            Err(err) => {
                warn!(%err, node_id = %node, "cannot read a node for the fleet topic");
                return;
            }
        }
    }
    if matches!(
        event,
        Event::Status { .. } | Event::Facts { .. } | Event::Removed { .. }
    ) {
        removed.remove(&node);
        dirty.insert(node);
    }
}

pub(super) fn push_capped<T>(queue: &mut VecDeque<T>, item: T) {
    if queue.len() == MAX_EVENTS {
        queue.pop_front();
    }
    queue.push_back(item);
}

#[cfg(test)]
impl Subscriptions {
    /// The removal tombstones kept by the `clients` and `client-summaries` topics.
    pub(crate) fn client_tombstone_counts(&self) -> (usize, usize) {
        let count = |name: &str| match self.topics.get(name).map(|sub| &sub.pending) {
            Some(Pending::Clients(pending)) => pending.tombstones_len(),
            Some(Pending::ClientSummaries(pending)) => pending.tombstones_len(),
            _ => 0,
        };
        (count("clients"), count("client-summaries"))
    }
}

#[cfg(test)]
mod rf_apply_tests {
    use std::sync::Arc;

    use uniwrt_rf::RfView;

    use super::apply_rf;

    fn view(version: u64, scanning: bool) -> Arc<RfView> {
        Arc::new(RfView {
            version,
            settings: uniwrt_model::rf::RfSettings {
                scanning,
                ..uniwrt_model::rf::RfSettings::default()
            },
            ..RfView::default()
        })
    }

    #[test]
    fn rf_events_never_roll_back_a_snapshot_or_a_newer_pending_view() {
        let sent = view(5, true);
        let mut latest = None;
        // A pre-snapshot event is ignored even though its content differs from the snapshot.
        apply_rf(&sent, &mut latest, &view(4, false));
        assert!(latest.is_none());
        // The same version as the snapshot is already applied.
        apply_rf(&sent, &mut latest, &view(5, false));
        assert!(latest.is_none());
        // A newer event queues, and an older pending event cannot replace it.
        apply_rf(&sent, &mut latest, &view(7, false));
        apply_rf(&sent, &mut latest, &view(6, true));
        assert_eq!(latest.as_ref().unwrap().version, 7);
        // A view returning to the snapshot content cancels the duplicate.
        let mut latest = Some(view(7, false));
        apply_rf(&sent, &mut latest, &view(8, true));
        assert!(latest.is_none());
    }
}
