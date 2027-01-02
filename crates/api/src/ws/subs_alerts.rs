//! The `alerts` topic of a connection: the alerts firing, then each alert stored since (opened,
//! changed, resolved or acknowledged), by id between flushes so that each is sent as it is now.

use std::collections::BTreeMap;

use tracing::warn;
use uniwrt_core::AlertId;
use uniwrt_engine::Event;
use uniwrt_model::alerts::{AlertFilter, AlertRecord};
use uniwrt_store::AlertRepo as _;

use super::{message::ServerMessage, topic::BadTopic};
use crate::Api;

/// The most active alerts a snapshot carries.
const SNAPSHOT: usize = 500;
/// The most alerts a topic keeps between flushes; older ones are dropped.
const MAX_PENDING: usize = 1_000;

pub(super) struct AlertsPending {
    /// The newest state of each alert already sent or queued, to ignore stale updates.
    seen: BTreeMap<AlertId, AlertRecord>,
    changed: BTreeMap<AlertId, AlertRecord>,
}

impl AlertsPending {
    pub(super) async fn subscribe(
        api: &Api,
        topic: String,
    ) -> Result<(Self, ServerMessage), BadTopic> {
        let filter = AlertFilter {
            active: true,
            ..AlertFilter::default()
        };
        let alerts = api
            .store()
            .alerts(filter, None, SNAPSHOT)
            .await
            .map_err(|err| {
                warn!(%err, "cannot read the alerts for a WS topic");
                BadTopic(
                    "The controller cannot read its alerts; its log has the details".to_owned(),
                )
            })?;
        let pending = Self::from_snapshot(alerts.clone());
        Ok((pending, ServerMessage::AlertsSnapshot { topic, alerts }))
    }

    fn from_snapshot(alerts: Vec<AlertRecord>) -> Self {
        let seen = alerts.into_iter().map(|alert| (alert.id, alert)).collect();
        Self {
            seen,
            changed: BTreeMap::new(),
        }
    }

    pub(super) fn apply(&mut self, event: &Event) {
        let Event::Alerts { alerts } = event else {
            return;
        };
        for alert in alerts.iter() {
            if let Some(known) = self.seen.get(&alert.id)
                && !newer(alert, known)
            {
                continue;
            }
            self.seen.insert(alert.id, alert.clone());
            self.changed.insert(alert.id, alert.clone());
        }
        while self.changed.len() > MAX_PENDING {
            self.changed.pop_first();
        }
        while self.seen.len() > MAX_PENDING + SNAPSHOT {
            self.seen.pop_first();
        }
    }

    pub(super) fn flush(&mut self, topic: &str) -> Option<ServerMessage> {
        (!self.changed.is_empty()).then(|| ServerMessage::AlertsDelta {
            topic: topic.to_owned(),
            alerts: std::mem::take(&mut self.changed).into_values().collect(),
        })
    }
}

/// Whether `candidate` is newer than `known` (or a different acknowledgement update with the
/// same firing).
fn newer(candidate: &AlertRecord, known: &AlertRecord) -> bool {
    let (a, b) = (&candidate.state, &known.state);
    if a.last_at != b.last_at {
        return a.last_at > b.last_at;
    }
    if a.count != b.count {
        return a.count > b.count;
    }
    if a.resolved_at != b.resolved_at {
        return a.resolved_at.is_some();
    }
    match (&candidate.acknowledged, &known.acknowledged) {
        (Some(c), Some(k)) if c.at != k.at => c.at > k.at,
        (Some(_), None) => true,
        (None, Some(_)) => false,
        // Same acknowledgement (or none on both): a silence lift or another state change.
        _ => candidate != known,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use uniwrt_core::{AlertId, EventId, RuleId, Timestamp, UserId};
    use uniwrt_engine::Event;
    use uniwrt_model::{
        alerts::{Acknowledgement, AlertCause, AlertRecord, AlertState},
        events::EventLevel,
    };

    use super::AlertsPending;
    use crate::ws::message::ServerMessage;

    fn alert(last_at_ms: i64, count: u32) -> AlertRecord {
        AlertRecord {
            id: AlertId::new(1),
            rule: RuleId::new(1),
            state: AlertState {
                name: "rule".to_owned(),
                level: EventLevel::Warning,
                subject: "node:1".to_owned(),
                node: None,
                client: None,
                started_at: Timestamp::from_unix_ms(1),
                last_at: Timestamp::from_unix_ms(last_at_ms),
                resolved_at: None,
                resolution: None,
                count,
                silenced: false,
                cause: AlertCause::Event {
                    event: EventId::new(1),
                    kind: "test".to_owned(),
                    matches: count,
                    condition: None,
                },
            },
            acknowledged: None,
        }
    }

    #[test]
    fn stale_alert_updates_before_the_snapshot_are_ignored() {
        let mut pending = AlertsPending::from_snapshot(vec![alert(20, 2)]);
        pending.apply(&Event::Alerts {
            alerts: Arc::new([alert(10, 1)]),
        });
        assert!(pending.flush("alerts").is_none());
        pending.apply(&Event::Alerts {
            alerts: Arc::new([alert(30, 2)]),
        });
        let Some(ServerMessage::AlertsDelta { alerts, .. }) = pending.flush("alerts") else {
            panic!("expected a delta");
        };
        assert_eq!(alerts.len(), 1);
        assert_eq!(alerts[0].state.last_at, Timestamp::from_unix_ms(30));
    }

    #[test]
    fn lifting_silence_on_an_acknowledged_alert_is_sent() {
        let mut silenced = alert(20, 2);
        silenced.state.silenced = true;
        silenced.acknowledged = Some(Acknowledgement {
            by: UserId::new(1),
            username: "admin".to_owned(),
            at: Timestamp::from_unix_ms(25),
        });
        let mut lifted = silenced.clone();
        lifted.state.silenced = false;
        let mut pending = AlertsPending::from_snapshot(vec![silenced.clone()]);
        pending.apply(&Event::Alerts {
            alerts: Arc::new([lifted.clone()]),
        });
        let Some(ServerMessage::AlertsDelta { alerts, .. }) = pending.flush("alerts") else {
            panic!("expected the silence lift as a delta");
        };
        assert_eq!(alerts.len(), 1);
        assert!(!alerts[0].state.silenced);

        // The same state again is stale; a later acknowledgement still orders by its time.
        let mut pending = AlertsPending::from_snapshot(vec![lifted.clone()]);
        pending.apply(&Event::Alerts {
            alerts: Arc::new([lifted.clone()]),
        });
        assert!(pending.flush("alerts").is_none());
        let mut older_ack = lifted.clone();
        older_ack.acknowledged.as_mut().unwrap().at = Timestamp::from_unix_ms(24);
        pending.apply(&Event::Alerts {
            alerts: Arc::new([older_ack]),
        });
        assert!(pending.flush("alerts").is_none());
    }
}
