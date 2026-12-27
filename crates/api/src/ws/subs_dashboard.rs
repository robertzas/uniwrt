//! The `dashboard` WebSocket topic (ARCHITECTURE.md, WebSocket; D-171): the dashboard's summary
//! (online, wired, Wi-Fi and weak-signal client counts, experience score and spread, the worst
//! node and the top five busy clients) and the names events and alerts show. Subscribers share
//! one projection per book generation and compare it with what they last sent, so a flush sends
//! only the changed summary and names.

use std::{collections::BTreeMap, sync::Arc};

use uniwrt_clients::{Changes, Client, WEAK_SIGNAL_DBM};
use uniwrt_core::{MacAddr, NodeId};
use uniwrt_engine::Event;
use uniwrt_model::client::ClientMedium;

use super::message::{
    DashboardClient, DashboardClientConnection, DashboardClientName, DashboardClients,
    DashboardExperience, DashboardNodeScore, DashboardScoreSpread, DashboardSummary, ServerMessage,
};
use crate::Api;

/// The busiest clients the summary carries.
const TOP_CLIENTS: usize = 5;

/// The shared projection of the client book for the `dashboard` topic. Subscribers share one
/// computed value per book generation and compare against what they last sent.
pub(crate) struct DashboardProjection {
    pub(crate) summary: DashboardSummary,
    pub(crate) names: BTreeMap<MacAddr, String>,
}

/// The `dashboard` topic's changes since the last flush.
pub(super) struct DashboardPending {
    /// The projection the client has, so only what changed is sent.
    sent: Arc<DashboardProjection>,
    /// The newest book generation applied but not yet flushed.
    changed: Option<Arc<Changes>>,
}

impl DashboardPending {
    pub(super) fn subscribe(api: &Api, topic: String) -> (Self, ServerMessage) {
        let projection = Arc::new(build(&api.fleet().clients()));
        let snapshot = ServerMessage::DashboardSnapshot {
            topic,
            summary: projection.summary.clone(),
            names: name_list(&projection.names),
        };
        (
            Self {
                sent: projection,
                changed: None,
            },
            snapshot,
        )
    }

    pub(super) fn apply(&mut self, event: &Event) {
        if let Event::Clients { changes } = event {
            self.changed = Some(Arc::clone(changes));
        }
    }

    pub(super) fn flush(&mut self, api: &Api, topic: &str) -> Option<ServerMessage> {
        let changes = self.changed.take()?;
        let projection = api.dashboard_projection(&changes, || build(&api.fleet().clients()));
        let summary_changed = projection.summary != self.sent.summary;
        let names_changed = projection.names != self.sent.names;
        if !summary_changed && !names_changed {
            self.sent = projection;
            return None;
        }
        // Clone only the parts that actually go on the wire; the shared projection stays kept.
        let summary = summary_changed.then(|| projection.summary.clone());
        let names = names_changed.then(|| name_list(&projection.names));
        self.sent = projection;
        Some(ServerMessage::DashboardDelta {
            topic: topic.to_owned(),
            summary,
            names,
        })
    }
}

fn name_list(names: &BTreeMap<MacAddr, String>) -> Vec<DashboardClientName> {
    names
        .iter()
        .map(|(&mac, name)| DashboardClientName {
            mac,
            name: name.clone(),
        })
        .collect()
}

/// The summary and named clients of `clients`.
fn build(clients: &[Arc<Client>]) -> DashboardProjection {
    let mut online = 0u32;
    let mut wifi = 0u32;
    let mut weak = 0u32;
    let mut score_sum = 0u64;
    let mut score_count = 0u32;
    let mut spread = Spread::default();
    let mut nodes: BTreeMap<NodeId, (u64, u32)> = BTreeMap::new();
    let mut names = BTreeMap::new();
    let mut busy: Vec<(u64, &Client)> = Vec::with_capacity(TOP_CLIENTS + 1);
    for client in clients {
        let client = client.as_ref();
        if let Some(name) = client.alias.as_ref().or(client.hostname.as_ref()) {
            names.insert(client.mac, name.clone());
        }
        if !client.online {
            continue;
        }
        online += 1;
        let connection = client.connection.as_ref();
        if connection.is_some_and(|connection| connection.medium == ClientMedium::Wifi) {
            wifi += 1;
            if connection
                .and_then(|connection| connection.signal_dbm)
                .is_some_and(|signal| signal < WEAK_SIGNAL_DBM)
            {
                weak += 1;
            }
            if let Some(score) = client
                .experience
                .as_ref()
                .map(|experience| experience.score)
            {
                score_sum += u64::from(score);
                score_count += 1;
                spread.add(score);
            }
        }
        if let Some(node) = connection.and_then(|connection| connection.node)
            && let Some(score) = client
                .experience
                .as_ref()
                .map(|experience| experience.score)
        {
            let entry = nodes.entry(node).or_default();
            entry.0 += u64::from(score);
            entry.1 += 1;
        }
        let client_rate = rate(client);
        if client_rate > 0 {
            // Keep only the best five as we scan: no full sort of every busy client.
            let at = busy
                .iter()
                .position(|&(other_rate, other)| {
                    client_rate > other_rate
                        || (client_rate == other_rate && client.mac < other.mac)
                })
                .unwrap_or(busy.len());
            if at < TOP_CLIENTS {
                busy.insert(at, (client_rate, client));
                busy.truncate(TOP_CLIENTS);
            }
        }
    }
    let worst_node = nodes
        .into_iter()
        .map(|(node, (sum, count))| DashboardNodeScore {
            node,
            score: rounded(sum, count),
            count,
        })
        .min_by_key(|entry| (entry.score, entry.node));
    let summary = DashboardSummary {
        clients: DashboardClients {
            online,
            wifi,
            weak,
            wired: online.saturating_sub(wifi),
        },
        top_clients: busy
            .into_iter()
            .map(|(_, client)| top_client(client))
            .collect(),
        experience: DashboardExperience {
            score: (score_count > 0).then(|| rounded(score_sum, score_count)),
            spread: DashboardScoreSpread {
                ok: spread.ok,
                warn: spread.warn,
                crit: spread.crit,
            },
            worst_node,
        },
    };
    DashboardProjection { summary, names }
}

fn rate(client: &Client) -> u64 {
    client
        .connection
        .as_ref()
        .and_then(|connection| connection.traffic)
        .map_or(0, |traffic| {
            traffic
                .down_bps
                .unwrap_or(0)
                .saturating_add(traffic.up_bps.unwrap_or(0))
        })
}

/// The rounded mean of `sum` over `count` (half up, as JavaScript's `Math.round`).
fn rounded(sum: u64, count: u32) -> u8 {
    let count = u64::from(count);
    u8::try_from((sum * 2 + count) / (count * 2)).unwrap_or(u8::MAX)
}

#[derive(Default)]
struct Spread {
    ok: u32,
    warn: u32,
    crit: u32,
}

impl Spread {
    fn add(&mut self, score: u8) {
        if score >= 80 {
            self.ok += 1;
        } else if score >= 50 {
            self.warn += 1;
        } else {
            self.crit += 1;
        }
    }
}

fn top_client(client: &Client) -> DashboardClient {
    DashboardClient {
        mac: client.mac,
        alias: client.alias.clone(),
        hostname: client.hostname.clone(),
        kind: client.kind,
        connection: client
            .connection
            .as_ref()
            .map(|connection| DashboardClientConnection {
                node: connection.node,
                upstream_name: connection.upstream_name.clone(),
                traffic: connection.traffic,
            }),
    }
}

#[cfg(test)]
mod tests {
    use std::{net::IpAddr, sync::Arc};

    use uniwrt_clients::{ClientKind, Connection, Experience};
    use uniwrt_core::{NodeId, Timestamp};
    use uniwrt_model::{
        client::{ClientMedium, ClientWifi},
        wifi::{Band, WifiStandard},
    };
    use uniwrt_topo::Traffic;

    use super::*;

    #[allow(clippy::too_many_arguments)]
    fn client(
        mac: &str,
        node: i64,
        medium: ClientMedium,
        online: bool,
        score: Option<u8>,
        signal: Option<i16>,
        down: Option<u64>,
        up: Option<u64>,
    ) -> Arc<Client> {
        Arc::new(Client {
            mac: mac.parse().unwrap(),
            alias: None,
            hostname: None,
            vendor: Some("Apple".into()),
            kind: ClientKind::Phone,
            randomized: false,
            group: None,
            ips: vec!["192.168.1.40".parse::<IpAddr>().unwrap()],
            online,
            connection: Some(Connection {
                node: Some(NodeId::new(node)),
                upstream: format!("node:{node}"),
                upstream_name: Some(format!("ap{node}")),
                port: Some("phy1-ap0".into()),
                medium,
                since: Timestamp::UNIX_EPOCH,
                band: Some(Band::G5),
                ssid: Some("Home".into()),
                channel: Some(36),
                signal_dbm: signal,
                noise_dbm: Some(-95),
                rx_rate: None,
                tx_rate: None,
                standard: Some(WifiStandard::He),
                capabilities: Vec::new(),
                capacity_mbps: None,
                traffic: (down.is_some() || up.is_some()).then_some(Traffic {
                    at: Timestamp::UNIX_EPOCH,
                    down_bytes: 0,
                    up_bytes: 0,
                    down_bps: down,
                    up_bps: up,
                }),
            }),
            first_seen: Timestamp::UNIX_EPOCH,
            last_seen: Timestamp::UNIX_EPOCH,
            blocked: None,
            experience: score.map(|score| Experience {
                score,
                parts: Vec::new(),
            }),
            wifi: ClientWifi::default(),
        })
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "one test builds and checks all four client projections"
    )]
    fn sums_clients_and_ranks_the_busiest() {
        let with_name = |hostname: &str, extra: Arc<Client>| {
            let mut client = (*extra).clone();
            client.hostname = Some(hostname.to_owned());
            Arc::new(client)
        };
        let anna = with_name(
            "Annas-iPhone",
            client(
                "aa:00:00:00:00:01",
                2,
                ClientMedium::Wifi,
                true,
                Some(92),
                Some(-58),
                Some(30_000_000),
                Some(1_000_000),
            ),
        );
        let laptop = with_name(
            "Laptop",
            client(
                "aa:00:00:00:00:02",
                1,
                ClientMedium::Wifi,
                true,
                Some(45),
                Some(-80),
                Some(2_400_000),
                Some(120_000),
            ),
        );
        let wired = client(
            "aa:00:00:00:00:03",
            1,
            ClientMedium::Wired,
            true,
            None,
            None,
            Some(10),
            Some(0),
        );
        let offline = with_name(
            "Old-TV",
            client(
                "aa:00:00:00:00:04",
                2,
                ClientMedium::Wifi,
                false,
                Some(10),
                Some(-90),
                Some(99_000_000),
                None,
            ),
        );
        let projection = build(&[anna, laptop, wired, offline]);
        let (dashboard, names) = (projection.summary, projection.names);
        assert_eq!(
            dashboard.clients,
            DashboardClients {
                online: 3,
                wifi: 2,
                weak: 1,
                wired: 1,
            }
        );
        assert_eq!(dashboard.experience.score, Some(69));
        assert_eq!(
            dashboard.experience.spread,
            DashboardScoreSpread {
                ok: 1,
                warn: 0,
                crit: 1
            }
        );
        assert_eq!(
            dashboard.experience.worst_node,
            Some(DashboardNodeScore {
                node: NodeId::new(1),
                score: 45,
                count: 1
            })
        );
        let macs: Vec<String> = dashboard
            .top_clients
            .iter()
            .map(|client| client.mac.to_string())
            .collect();
        assert_eq!(
            macs,
            [
                "aa:00:00:00:00:01",
                "aa:00:00:00:00:02",
                "aa:00:00:00:00:03"
            ]
        );
        assert_eq!(names.len(), 3);
        assert_eq!(
            names.get(&"aa:00:00:00:00:01".parse().unwrap()).unwrap(),
            "Annas-iPhone"
        );
        assert!(!names.contains_key(&"aa:00:00:00:00:03".parse().unwrap()));
    }
}
