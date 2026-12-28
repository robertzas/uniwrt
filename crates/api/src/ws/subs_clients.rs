//! The clients' topics of a connection: `clients` keeps each changed client's latest view by
//! MAC address between flushes, and `client:<mac>` one client's view, its new samples (up to a
//! cap) and its changed sessions, with fast telemetry for the node it is at.

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque, btree_map::Entry},
    sync::Arc,
};

use tracing::warn;
use uniwrt_clients::{Client, ClientSample};
use uniwrt_core::{MacAddr, NodeId, Timestamp};
use uniwrt_engine::{Event, Interest};
use uniwrt_model::client::ClientSession;

use super::{
    message::{ClientSummary, ClientSummaryConnection, ServerMessage},
    subs::push_capped,
    topic::BadTopic,
};
use crate::{Api, clients};

/// The most removal tombstones a clients topic keeps, so forgotten ephemeral clients cannot
/// grow its per-client sequence map without bound.
pub(super) const MAX_TOMBSTONES: usize = 1024;

/// Per-client book-sequence ordering for one aggregate topic: a change is applied only when its
/// sequence is newer than the last accepted for that MAC (and newer than the snapshot's
/// generation), so events published out of sequence order still merge correctly. Removal
/// tombstones are bounded.
#[derive(Default)]
struct Watermarks {
    /// The book generation of the snapshot.
    floor: u64,
    /// Each live client's newest accepted sequence.
    live: BTreeMap<MacAddr, u64>,
    /// Removed clients' newest accepted sequence, bounded to [`MAX_TOMBSTONES`].
    tombstones: BTreeMap<MacAddr, u64>,
    /// Removal order, for pruning the oldest tombstone when over the bound.
    order: VecDeque<MacAddr>,
}

impl Watermarks {
    fn new(floor: u64, live: impl IntoIterator<Item = MacAddr>) -> Self {
        Self {
            floor,
            live: live.into_iter().map(|mac| (mac, floor)).collect(),
            tombstones: BTreeMap::new(),
            order: VecDeque::new(),
        }
    }

    /// Whether a sequenced change for `mac` is newer than this topic's state for it.
    fn accepts(&self, mac: MacAddr, seq: u64) -> bool {
        if seq <= self.floor {
            return false;
        }
        self.live
            .get(&mac)
            .or_else(|| self.tombstones.get(&mac))
            .is_none_or(|&at| seq > at)
    }

    fn keep_view(&mut self, mac: MacAddr, seq: u64) {
        self.remove_tombstone(mac);
        self.live.insert(mac, seq);
    }

    fn keep_removal(&mut self, mac: MacAddr, seq: u64) {
        self.live.remove(&mac);
        if let Entry::Occupied(mut entry) = self.tombstones.entry(mac) {
            entry.insert(seq);
            return;
        }
        self.tombstones.insert(mac, seq);
        self.order.push_back(mac);
        while self.order.len() > MAX_TOMBSTONES {
            if let Some(old) = self.order.pop_front() {
                self.tombstones.remove(&old);
            }
        }
    }

    fn remove_tombstone(&mut self, mac: MacAddr) {
        if self.tombstones.remove(&mac).is_some()
            && let Some(pos) = self.order.iter().position(|known| *known == mac)
        {
            self.order.remove(pos);
        }
    }

    #[cfg(test)]
    fn tombstones_len(&self) -> usize {
        self.tombstones.len()
    }
}

/// The `clients` topic's changes since the last flush.
#[derive(Default)]
pub(super) struct ClientsPending {
    /// The views the client has (the snapshot, then each accepted change), for unsequenced
    /// change sets; sequenced ones also keep these per live client.
    known: BTreeMap<MacAddr, Arc<Client>>,
    /// Each client's newest book sequence, with bounded removal tombstones.
    watermarks: Watermarks,
    changed: BTreeMap<MacAddr, Arc<Client>>,
    removed: BTreeSet<MacAddr>,
}

impl ClientsPending {
    pub(super) fn subscribe(api: &Api, topic: String) -> (Self, ServerMessage) {
        let (generation, clients) = api.fleet().clients_snapshot();
        let known = clients
            .iter()
            .map(|client| (client.mac, Arc::clone(client)))
            .collect();
        let watermarks = Watermarks::new(generation, clients.iter().map(|client| client.mac));
        let snapshot = ServerMessage::ClientsSnapshot { topic, clients };
        (
            Self {
                known,
                watermarks,
                changed: BTreeMap::new(),
                removed: BTreeSet::new(),
            },
            snapshot,
        )
    }

    pub(super) fn apply(&mut self, event: &Event) {
        let Event::Clients { changes } = event else {
            return;
        };
        if changes.seq != 0 {
            let seq = changes.seq;
            for client in &changes.clients {
                // A removal in the same change set wins over a view.
                if changes.removed.contains(&client.mac)
                    || !self.watermarks.accepts(client.mac, seq)
                {
                    continue;
                }
                self.watermarks.keep_view(client.mac, seq);
                self.known.insert(client.mac, Arc::clone(client));
                self.removed.remove(&client.mac);
                self.changed.insert(client.mac, Arc::clone(client));
            }
            for mac in &changes.removed {
                if !self.watermarks.accepts(*mac, seq) {
                    continue;
                }
                self.watermarks.keep_removal(*mac, seq);
                self.known.remove(mac);
                self.changed.remove(mac);
                self.removed.insert(*mac);
            }
            return;
        }
        // Unsequenced change sets (tests and other in-process callers): keep the old
        // timestamp guard, while still retaining known removals.
        for client in &changes.clients {
            if self
                .known
                .get(&client.mac)
                .is_some_and(|known| client.last_seen < known.last_seen)
            {
                continue;
            }
            self.known.insert(client.mac, Arc::clone(client));
            self.removed.remove(&client.mac);
            self.changed.insert(client.mac, Arc::clone(client));
        }
        for mac in &changes.removed {
            self.known.remove(mac);
            self.changed.remove(mac);
            self.removed.insert(*mac);
        }
    }

    #[cfg(test)]
    pub(super) fn tombstones_len(&self) -> usize {
        self.watermarks.tombstones_len()
    }

    pub(super) fn flush(&mut self, topic: &str) -> Option<ServerMessage> {
        (!self.changed.is_empty() || !self.removed.is_empty()).then(|| {
            ServerMessage::ClientsDelta {
                topic: topic.to_owned(),
                clients: std::mem::take(&mut self.changed).into_values().collect(),
                removed: std::mem::take(&mut self.removed).into_iter().collect(),
            }
        })
    }
}

/// The `client-summaries` topic's changes since the last flush.
pub(super) struct ClientSummariesPending {
    /// The summaries the client has, so unchanged projections are not sent again.
    sent: BTreeMap<MacAddr, ClientSummary>,
    /// Each client's latest `last_seen`, for unsequenced change sets.
    last_seen: BTreeMap<MacAddr, Timestamp>,
    /// Each client's newest book sequence, with bounded removal tombstones.
    watermarks: Watermarks,
    changed: BTreeMap<MacAddr, ClientSummary>,
    removed: BTreeSet<MacAddr>,
}

impl ClientSummariesPending {
    pub(super) fn subscribe(api: &Api, topic: String) -> (Self, ServerMessage) {
        let (generation, views) = api.fleet().clients_snapshot();
        let last_seen = views
            .iter()
            .map(|client| (client.mac, client.last_seen))
            .collect();
        let watermarks = Watermarks::new(generation, views.iter().map(|client| client.mac));
        let clients: Vec<ClientSummary> = views.iter().map(|client| summarize(client)).collect();
        let sent = clients
            .iter()
            .map(|summary| (summary.mac, summary.clone()))
            .collect();
        let snapshot = ServerMessage::ClientSummariesSnapshot { topic, clients };
        (
            Self {
                sent,
                last_seen,
                watermarks,
                changed: BTreeMap::new(),
                removed: BTreeSet::new(),
            },
            snapshot,
        )
    }

    pub(super) fn apply(&mut self, event: &Event) {
        let Event::Clients { changes } = event else {
            return;
        };
        if changes.seq != 0 {
            let seq = changes.seq;
            for client in &changes.clients {
                if changes.removed.contains(&client.mac)
                    || !self.watermarks.accepts(client.mac, seq)
                {
                    continue;
                }
                self.watermarks.keep_view(client.mac, seq);
                self.last_seen.insert(client.mac, client.last_seen);
                let summary = summarize(client);
                if self.sent.get(&summary.mac) != Some(&summary) {
                    self.removed.remove(&summary.mac);
                    self.sent.insert(summary.mac, summary.clone());
                    self.changed.insert(summary.mac, summary);
                }
            }
            for mac in &changes.removed {
                if !self.watermarks.accepts(*mac, seq) {
                    continue;
                }
                self.watermarks.keep_removal(*mac, seq);
                self.last_seen.remove(mac);
                self.sent.remove(mac);
                self.changed.remove(mac);
                self.removed.insert(*mac);
            }
            return;
        }
        for client in &changes.clients {
            if self
                .last_seen
                .get(&client.mac)
                .is_some_and(|seen| client.last_seen < *seen)
            {
                continue;
            }
            self.last_seen.insert(client.mac, client.last_seen);
            let summary = summarize(client);
            if self.sent.get(&summary.mac) != Some(&summary) {
                self.removed.remove(&summary.mac);
                self.sent.insert(summary.mac, summary.clone());
                self.changed.insert(summary.mac, summary);
            }
        }
        for mac in &changes.removed {
            self.last_seen.remove(mac);
            self.sent.remove(mac);
            self.changed.remove(mac);
            self.removed.insert(*mac);
        }
    }

    #[cfg(test)]
    pub(super) fn tombstones_len(&self) -> usize {
        self.watermarks.tombstones_len()
    }

    pub(super) fn flush(&mut self, topic: &str) -> Option<ServerMessage> {
        (!self.changed.is_empty() || !self.removed.is_empty()).then(|| {
            ServerMessage::ClientSummariesDelta {
                topic: topic.to_owned(),
                clients: std::mem::take(&mut self.changed).into_values().collect(),
                removed: std::mem::take(&mut self.removed).into_iter().collect(),
            }
        })
    }
}

/// The lightweight projection of `client` sent on the `client-summaries` topic.
fn summarize(client: &Client) -> ClientSummary {
    ClientSummary {
        mac: client.mac,
        alias: client.alias.clone(),
        hostname: client.hostname.clone(),
        ips: client.ips.clone(),
        online: client.online,
        connection: client
            .connection
            .as_ref()
            .map(|connection| ClientSummaryConnection {
                node: connection.node,
                medium: connection.medium,
                upstream_name: connection.upstream_name.clone(),
                ssid: connection.ssid.clone(),
            }),
    }
}

/// The newest book sequences accepted for one client's topic, by kind of change, so an event
/// that touches only samples doesn't discard a delayed older view change (and vice versa).
struct ClientWatermarks {
    view: u64,
    samples: u64,
    sessions: u64,
}

impl ClientWatermarks {
    fn new(generation: u64) -> Self {
        Self {
            view: generation,
            samples: generation,
            sessions: generation,
        }
    }
}

/// The `client:<mac>` topic's changes since the last flush.
pub(super) struct ClientPending {
    mac: MacAddr,
    /// The newest view the client has, for unsequenced change sets.
    seen: Option<Arc<Client>>,
    /// The newest book sequences accepted for this client; removals are tombstones too.
    watermark: ClientWatermarks,
    client: Option<Arc<Client>>,
    samples: VecDeque<ClientSample>,
    /// By start.
    sessions: BTreeMap<Timestamp, ClientSession>,
    removed: bool,
    /// Fast telemetry for the node the client is at, which follows it as it roams.
    focus: Option<(NodeId, Interest)>,
}

impl ClientPending {
    pub(super) async fn subscribe(
        api: &Api,
        topic: String,
        mac: MacAddr,
    ) -> Result<(Self, ServerMessage), BadTopic> {
        let (generation, detail) = loop {
            let before = api.fleet().clients_generation();
            let detail = clients::detail(api, mac)
                .await
                .map_err(|err| {
                    warn!(?err, "cannot read a client's sessions for a WS topic");
                    BadTopic(
                        "The controller cannot read the client's sessions; its log has the details"
                            .to_owned(),
                    )
                })?
                .ok_or_else(|| BadTopic(format!("There is no client {mac}")))?;
            if api.fleet().clients_generation() == before {
                break (before, detail);
            }
        };
        let pending = Self {
            mac,
            seen: Some(Arc::clone(&detail.client)),
            watermark: ClientWatermarks::new(generation),
            client: None,
            samples: VecDeque::new(),
            sessions: BTreeMap::new(),
            removed: false,
            focus: focus(api, &detail.client),
        };
        let snapshot = ServerMessage::ClientSnapshot {
            topic,
            client: detail,
        };
        Ok((pending, snapshot))
    }

    pub(super) fn apply(&mut self, api: &Api, event: &Event) {
        let Event::Clients { changes } = event else {
            return;
        };
        let mac = self.mac;
        let has_view = changes.clients.iter().any(|view| view.mac == mac);
        let has_removed = changes.removed.contains(&mac);
        let has_samples = changes.samples.iter().any(|(of, _)| *of == mac);
        let has_sessions = changes.sessions.iter().any(|session| session.mac == mac);
        if !(has_view || has_removed || has_samples || has_sessions) {
            return;
        }
        if changes.seq != 0 {
            let seq = changes.seq;
            if has_removed {
                // A newer view already accepted means this removal is stale; otherwise the
                // removal wins over any other part of the same change set.
                if seq <= self.watermark.view {
                    return;
                }
                self.watermark.view = seq;
                self.watermark.samples = self.watermark.samples.max(seq);
                self.watermark.sessions = self.watermark.sessions.max(seq);
                self.clear_on_removal();
                return;
            }
            if let Some(view) = changes.clients.iter().find(|view| view.mac == mac)
                && seq > self.watermark.view
            {
                self.watermark.view = seq;
                self.seen = Some(Arc::clone(view));
                // A re-added client is present again, not removed.
                self.removed = false;
                if self.focus.as_ref().map(|(node, _)| *node) != node_of(view) {
                    self.focus = focus(api, view);
                }
                self.client = Some(Arc::clone(view));
            }
            if has_samples && seq > self.watermark.samples {
                self.watermark.samples = seq;
                for (_, sample) in changes.samples.iter().filter(|(of, _)| *of == mac) {
                    push_capped(&mut self.samples, *sample);
                }
            }
            if has_sessions && seq > self.watermark.sessions {
                self.watermark.sessions = seq;
                for session in changes.sessions.iter().filter(|session| session.mac == mac) {
                    self.sessions.insert(session.start, session.clone());
                }
            }
            return;
        }
        // Unsequenced change sets: keep the old timestamp guard (views) while still clearing
        // pending client data when a removal is seen.
        if has_removed {
            self.clear_on_removal();
            return;
        }
        if let Some(view) = changes.clients.iter().find(|view| view.mac == mac)
            && self
                .seen
                .as_ref()
                .is_none_or(|seen| view.last_seen >= seen.last_seen)
        {
            self.seen = Some(Arc::clone(view));
            self.removed = false;
            if self.focus.as_ref().map(|(node, _)| *node) != node_of(view) {
                self.focus = focus(api, view);
            }
            self.client = Some(Arc::clone(view));
        }
        for (_, sample) in changes.samples.iter().filter(|(of, _)| *of == mac) {
            push_capped(&mut self.samples, *sample);
        }
        for session in changes.sessions.iter().filter(|session| session.mac == mac) {
            self.sessions.insert(session.start, session.clone());
        }
    }

    /// Forgets pending data for a removed client: it must never be sent alongside `removed`.
    fn clear_on_removal(&mut self) {
        self.client = None;
        self.samples.clear();
        self.sessions.clear();
        self.removed = true;
        self.focus = None;
    }

    pub(super) fn flush(&mut self, topic: &str) -> Option<ServerMessage> {
        if self.client.is_none()
            && self.samples.is_empty()
            && self.sessions.is_empty()
            && !self.removed
        {
            return None;
        }
        Some(ServerMessage::ClientDelta {
            topic: topic.to_owned(),
            client: self.client.take(),
            samples: std::mem::take(&mut self.samples).into(),
            sessions: std::mem::take(&mut self.sessions).into_values().collect(),
            removed: std::mem::take(&mut self.removed),
        })
    }
}

/// The node an online client is at.
fn node_of(client: &Client) -> Option<NodeId> {
    client.connection.as_ref().filter(|_| client.online)?.node
}

/// Fast telemetry for the node an online client is at.
fn focus(api: &Api, client: &Client) -> Option<(NodeId, Interest)> {
    let node = node_of(client)?;
    Some((node, api.fleet().focus(node)?))
}
