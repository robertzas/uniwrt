//! The clients' topics of a connection: `clients` keeps each changed client's latest view by
//! MAC address between flushes, and `client:<mac>` one client's view, its new samples (up to a
//! cap) and its changed sessions, with fast telemetry for the node it is at.

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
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

/// The `clients` topic's changes since the last flush.
#[derive(Default)]
pub(super) struct ClientsPending {
    /// The views the client has (the snapshot, then each accepted change), to ignore stale ones.
    known: BTreeMap<MacAddr, Arc<Client>>,
    changed: BTreeMap<MacAddr, Arc<Client>>,
    removed: BTreeSet<MacAddr>,
}

impl ClientsPending {
    pub(super) fn subscribe(api: &Api, topic: String) -> (Self, ServerMessage) {
        let clients = api.fleet().clients();
        let known = clients
            .iter()
            .map(|client| (client.mac, Arc::clone(client)))
            .collect();
        let snapshot = ServerMessage::ClientsSnapshot { topic, clients };
        (
            Self {
                known,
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
    /// Each client's latest `last_seen`, to ignore stale views.
    last_seen: BTreeMap<MacAddr, Timestamp>,
    changed: BTreeMap<MacAddr, ClientSummary>,
    removed: BTreeSet<MacAddr>,
}

impl ClientSummariesPending {
    pub(super) fn subscribe(api: &Api, topic: String) -> (Self, ServerMessage) {
        let views = api.fleet().clients();
        let last_seen = views
            .iter()
            .map(|client| (client.mac, client.last_seen))
            .collect();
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

/// The `client:<mac>` topic's changes since the last flush.
pub(super) struct ClientPending {
    mac: MacAddr,
    /// The newest view the client has, to ignore stale changes.
    seen: Option<Arc<Client>>,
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
        let pending = Self {
            mac,
            seen: Some(Arc::clone(&detail.client)),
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
        if let Some(view) = changes.clients.iter().find(|view| view.mac == mac)
            && self
                .seen
                .as_ref()
                .is_none_or(|seen| view.last_seen >= seen.last_seen)
        {
            self.seen = Some(Arc::clone(view));
            // A re-added client is present again, not removed.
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
        if changes.removed.contains(&mac) {
            self.removed = true;
            // A forgotten client is at no node: release fast telemetry.
            self.focus = None;
        }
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
