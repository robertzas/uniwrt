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

    pub(super) async fn apply(&mut self, api: &Api, event: &Event) {
        let Event::Alerts { alerts } = event else {
            return;
        };
        for alert in alerts.iter() {
            let mut update = alert.clone();
            if let Some(known) = self.seen.get(&alert.id) {
                match ordering(&update, known) {
                    Ordering::Stale => continue,
                    Ordering::Newer => {}
                    Ordering::Ambiguous => {
                        // The ordering fields can't tell (for example a silence lift with the
                        // same last_at and count): ask the store, which is written before the
                        // event is published, which state is current.
                        match api.store().alert(alert.id).await {
                            Ok(Some(stored)) => match ordering(&stored, known) {
                                Ordering::Stale => continue,
                                Ordering::Newer | Ordering::Ambiguous => {
                                    if stored == *known {
                                        continue;
                                    }
                                    update = stored;
                                }
                            },
                            Ok(None) => continue,
                            Err(err) => {
                                warn!(%err, "cannot read an alert for a WS topic's ordering");
                                continue;
                            }
                        }
                    }
                }
            }
            self.seen.insert(update.id, update.clone());
            self.changed.insert(update.id, update);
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ordering {
    Stale,
    Newer,
    Ambiguous,
}

/// How `candidate` orders against `known` by firing and acknowledgement; states equal in those
/// fields but otherwise different are [`Ordering::Ambiguous`] and must be checked against the
/// store.
fn ordering(candidate: &AlertRecord, known: &AlertRecord) -> Ordering {
    let (a, b) = (&candidate.state, &known.state);
    if a.last_at != b.last_at {
        return if a.last_at > b.last_at {
            Ordering::Newer
        } else {
            Ordering::Stale
        };
    }
    if a.count != b.count {
        return if a.count > b.count {
            Ordering::Newer
        } else {
            Ordering::Stale
        };
    }
    if a.resolved_at != b.resolved_at {
        return if a.resolved_at.is_some() {
            Ordering::Newer
        } else {
            Ordering::Stale
        };
    }
    match (&candidate.acknowledged, &known.acknowledged) {
        (Some(c), Some(k)) if c.at != k.at => {
            if c.at > k.at {
                Ordering::Newer
            } else {
                Ordering::Stale
            }
        }
        (Some(_), None) => Ordering::Newer,
        (None, Some(_)) => Ordering::Stale,
        _ if candidate == known => Ordering::Stale,
        // Same acknowledgement (or none on both): a silence lift or another state change
        // without an ordering field.
        _ => Ordering::Ambiguous,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use uniwrt_core::{AlertId, EventId, RuleId, SystemClock, Timestamp, UserId};
    use uniwrt_engine::{Engine, EngineConfig, Event};
    use uniwrt_model::{
        alerts::{Acknowledgement, AlertCause, AlertRecord, AlertState, AlertWrite},
        events::EventLevel,
    };
    use uniwrt_sim::SimLink;
    use uniwrt_store::{AlertRepo as _, Store};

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

    async fn harness() -> (tempfile::TempDir, crate::Api) {
        let dir = tempfile::tempdir().unwrap();
        let clock: Arc<dyn uniwrt_core::Clock> = Arc::new(SystemClock);
        let store = Store::open(dir.path().join("test.db"), Arc::clone(&clock))
            .await
            .unwrap();
        let fleet = Engine::<SimLink>::new(EngineConfig::default(), Arc::clone(&clock));
        let api = crate::testing::api(store, Arc::new(fleet), clock).await;
        (dir, api)
    }

    async fn open_in_store(api: &crate::Api, state: AlertState) -> AlertRecord {
        api.store()
            .record_alerts(vec![AlertWrite::Open {
                rule: RuleId::new(1),
                state,
            }])
            .await
            .unwrap()
            .remove(0)
    }

    async fn update_in_store(api: &crate::Api, state: AlertState) -> AlertRecord {
        api.store()
            .record_alerts(vec![AlertWrite::Update {
                rule: RuleId::new(1),
                state,
            }])
            .await
            .unwrap()
            .remove(0)
    }

    #[tokio::test]
    async fn stale_alert_updates_before_the_snapshot_are_ignored() {
        let (_dir, api) = harness().await;
        let mut pending = AlertsPending::from_snapshot(vec![alert(20, 2)]);
        pending
            .apply(
                &api,
                &Event::Alerts {
                    alerts: Arc::new([alert(10, 1)]),
                },
            )
            .await;
        assert!(pending.flush("alerts").is_none());
        pending
            .apply(
                &api,
                &Event::Alerts {
                    alerts: Arc::new([alert(30, 2)]),
                },
            )
            .await;
        let Some(ServerMessage::AlertsDelta { alerts, .. }) = pending.flush("alerts") else {
            panic!("expected a delta");
        };
        assert_eq!(alerts.len(), 1);
        assert_eq!(alerts[0].state.last_at, Timestamp::from_unix_ms(30));
    }

    #[tokio::test]
    async fn silence_changes_are_ordered_by_the_store() {
        let (_dir, api) = harness().await;
        let mut silenced = alert(20, 2);
        silenced.state.silenced = true;
        let _ = open_in_store(&api, silenced.state.clone()).await;
        let mut lifted = silenced.clone();
        lifted.state.silenced = false;
        update_in_store(&api, lifted.state.clone()).await;

        // The snapshot saw the lifted state; a pre-snapshot silenced=true event is ignored.
        let mut pending = AlertsPending::from_snapshot(vec![lifted.clone()]);
        pending
            .apply(
                &api,
                &Event::Alerts {
                    alerts: Arc::new([silenced.clone()]),
                },
            )
            .await;
        assert!(pending.flush("alerts").is_none());

        // A silence change stored after the snapshot is accepted.
        update_in_store(&api, silenced.state.clone()).await;
        pending
            .apply(
                &api,
                &Event::Alerts {
                    alerts: Arc::new([silenced.clone()]),
                },
            )
            .await;
        let Some(ServerMessage::AlertsDelta { alerts, .. }) = pending.flush("alerts") else {
            panic!("expected the silence change as a delta");
        };
        assert_eq!(alerts.len(), 1);
        assert!(alerts[0].state.silenced);
    }

    #[tokio::test]
    async fn lifting_silence_on_an_acknowledged_alert_is_sent() {
        let (_dir, api) = harness().await;
        let mut silenced = alert(20, 2);
        silenced.state.silenced = true;
        silenced.acknowledged = Some(Acknowledgement {
            by: UserId::new(1),
            username: "admin".to_owned(),
            at: Timestamp::from_unix_ms(25),
        });
        let mut lifted = silenced.clone();
        lifted.state.silenced = false;
        let opened = open_in_store(&api, silenced.state.clone()).await;
        api.store()
            .acknowledge_alert(opened.id, silenced.acknowledged.clone().unwrap())
            .await
            .unwrap();
        update_in_store(&api, lifted.state.clone()).await;

        let mut pending = AlertsPending::from_snapshot(vec![silenced.clone()]);
        pending
            .apply(
                &api,
                &Event::Alerts {
                    alerts: Arc::new([lifted.clone()]),
                },
            )
            .await;
        let Some(ServerMessage::AlertsDelta { alerts, .. }) = pending.flush("alerts") else {
            panic!("expected the silence lift as a delta");
        };
        assert_eq!(alerts.len(), 1);
        assert!(!alerts[0].state.silenced);
        assert_eq!(alerts[0].acknowledged, lifted.acknowledged);

        // The same state again is stale; an older acknowledgement is too.
        pending
            .apply(
                &api,
                &Event::Alerts {
                    alerts: Arc::new([lifted.clone()]),
                },
            )
            .await;
        assert!(pending.flush("alerts").is_none());
        let mut older_ack = lifted.clone();
        older_ack.acknowledged.as_mut().unwrap().at = Timestamp::from_unix_ms(24);
        pending
            .apply(
                &api,
                &Event::Alerts {
                    alerts: Arc::new([older_ack]),
                },
            )
            .await;
        assert!(pending.flush("alerts").is_none());
    }
}
