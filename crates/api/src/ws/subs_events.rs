//! The `events` topic of a connection: the newest events recorded, then each one recorded or
//! folded since that passes its filter (one node's, at a least level), by id between flushes so
//! that a fold sends the record as it is now.

use std::collections::BTreeMap;

use tracing::warn;
use uniwrt_core::{EventId, NodeId};
use uniwrt_engine::Event;
use uniwrt_model::events::{EventFilter, EventLevel, EventRecord};
use uniwrt_store::EventRepo as _;

use super::{message::ServerMessage, topic::BadTopic};
use crate::Api;

/// The events a topic's snapshot carries, the newest.
const SNAPSHOT: usize = 100;
/// The most events a topic keeps between flushes; older ones are dropped (the client can read
/// them back).
const MAX_PENDING: usize = 1_000;

pub(super) struct EventsPending {
    filter: EventFilter,
    /// The newest state of each event already sent or queued, to ignore stale updates.
    seen: BTreeMap<EventId, (uniwrt_core::Timestamp, u32)>,
    /// The newest event id the snapshot carried.
    snapshot_max: Option<EventId>,
    changed: BTreeMap<EventId, EventRecord>,
}

impl EventsPending {
    pub(super) async fn subscribe(
        api: &Api,
        topic: String,
        node: Option<NodeId>,
        min: EventLevel,
    ) -> Result<(Self, ServerMessage), BadTopic> {
        let filter = EventFilter {
            nodes: node.into_iter().collect(),
            min: (min != EventLevel::Info).then_some(min),
            ..EventFilter::default()
        };
        let mut events = api
            .store()
            .events(filter.clone(), None, SNAPSHOT)
            .await
            .map_err(|err| {
                warn!(%err, "cannot read the events for a WS topic");
                BadTopic(
                    "The controller cannot read its events; its log has the details".to_owned(),
                )
            })?;
        events.reverse();
        let snapshot_max = events.iter().map(|record| record.id).max();
        let seen = events
            .iter()
            .map(|record| (record.id, (record.last_at, record.count)))
            .collect();
        let pending = Self {
            filter,
            seen,
            snapshot_max,
            changed: BTreeMap::new(),
        };
        Ok((pending, ServerMessage::EventsSnapshot { topic, events }))
    }

    pub(super) fn apply(&mut self, event: &Event) {
        let Event::Recorded { events } = event else {
            return;
        };
        for record in events.iter().filter(|record| self.filter.admits(record)) {
            let known = self.seen.get(&record.id).copied().or_else(|| {
                self.changed
                    .get(&record.id)
                    .map(|known| (known.last_at, known.count))
            });
            if let Some((last_at, count)) = known {
                if record.last_at < last_at || (record.last_at == last_at && record.count <= count)
                {
                    continue;
                }
            } else if self.snapshot_max.is_some_and(|max| {
                record.id <= max && record.count <= 1 && record.last_at <= record.at
            }) {
                // An older record from before the snapshot's window.
                continue;
            }
            self.seen.insert(record.id, (record.last_at, record.count));
            self.changed.insert(record.id, record.clone());
        }
        while self.changed.len() > MAX_PENDING {
            self.changed.pop_first();
        }
        while self.seen.len() > MAX_PENDING {
            self.seen.pop_first();
        }
    }

    pub(super) fn flush(&mut self, topic: &str) -> Option<ServerMessage> {
        (!self.changed.is_empty()).then(|| ServerMessage::EventsDelta {
            topic: topic.to_owned(),
            events: std::mem::take(&mut self.changed).into_values().collect(),
        })
    }
}
