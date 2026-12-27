//! One notifier's deliveries, in order: what arrives within [`NotifyConfig::gather`] of the
//! first goes out together (one alert as itself, several as a digest of at most
//! [`MAX_DIGEST`]), and a delivery that fails in a way that may pass is retried later without
//! blocking the queue. A bounded queue coalesces by alert id, keeps critical alerts first and
//! counts what it drops. Each final outcome is recorded on the notifier.

use std::{
    cmp::Reverse,
    collections::VecDeque,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
};

use tokio::{sync::Notify, task::JoinHandle, time::Instant};
use tracing::{debug, warn};
use uniwrt_core::{Clock, NotifierId};
use uniwrt_model::notify::NotifierSpec;
use uniwrt_notify::{Item, Kind, Message, Secrets, Sender};
use uniwrt_store::NotifierRepo;

use super::{NotifyConfig, NotifyStats};

/// The most alerts one message tells of.
pub(super) const MAX_DIGEST: usize = 25;

/// Counters the API and tests can read without touching the store.
#[derive(Debug, Default)]
pub(super) struct Stats {
    dropped: AtomicU64,
    coalesced: AtomicU64,
}

impl Stats {
    pub(super) fn snapshot(&self) -> NotifyStats {
        NotifyStats {
            dropped: self.dropped.load(Ordering::Relaxed),
            coalesced: self.coalesced.load(Ordering::Relaxed),
        }
    }
}

/// A running worker; dropping it stops it.
pub(super) struct Worker {
    queue: Arc<Queue>,
    task: JoinHandle<()>,
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// What every worker shares.
pub(super) struct Shared<R> {
    pub(super) repo: R,
    pub(super) sender: Sender,
    pub(super) clock: Arc<dyn Clock>,
    pub(super) config: NotifyConfig,
    pub(super) stats: Arc<Stats>,
}

/// What waits for one notifier.
struct Queue {
    items: Mutex<VecDeque<Item>>,
    wake: Notify,
    stats: Arc<Stats>,
    capacity: usize,
}

impl Queue {
    fn push(&self, id: NotifierId, item: Item) {
        let mut items = self.items.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(existing) = items
            .iter_mut()
            .find(|queued| queued.alert.id == item.alert.id)
        {
            // One alert queued several times before its turn goes out once, in its latest form.
            *existing = item;
            self.stats.coalesced.fetch_add(1, Ordering::Relaxed);
            self.wake.notify_one();
            return;
        }
        if items.len() >= self.capacity.max(1) {
            let urgency = priority(&item);
            if let Some((index, worst)) = items
                .iter()
                .enumerate()
                .map(|(index, queued)| (index, priority(queued)))
                .min_by_key(|&(_, priority)| priority)
                && urgency > worst
            {
                items.remove(index);
                self.stats.dropped.fetch_add(1, Ordering::Relaxed);
                debug!(%id, "the notifier's queue is full: a lower-priority notification was dropped");
            } else {
                self.stats.dropped.fetch_add(1, Ordering::Relaxed);
                warn!(%id, "the notifier's queue is full: a notification is dropped");
                return;
            }
        }
        items.push_back(item);
        self.wake.notify_one();
    }

    fn pop(&self) -> Option<Item> {
        self.items
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop_front()
    }
}

/// Higher is more urgent: the level first, then a new alert over a reminder or resolution.
fn priority(item: &Item) -> (u8, u8) {
    let level = 3 - item.alert.state.level.code().min(3);
    let kind = match item.kind {
        Kind::Opened | Kind::Reopened => 3,
        Kind::Reminder => 2,
        Kind::Resolved => 1,
        Kind::Test | Kind::Digest => 0,
    };
    (level, kind)
}

fn sort_items(items: &mut [Item]) {
    items.sort_by_key(|item| Reverse(priority(item)));
}

struct Retry {
    items: Vec<Item>,
    due: Instant,
    next: usize,
}

impl Worker {
    pub(super) fn start<R: NotifierRepo + 'static>(
        id: NotifierId,
        spec: NotifierSpec,
        secrets: Secrets,
        link_url: Option<String>,
        shared: Arc<Shared<R>>,
    ) -> Self {
        let queue = Arc::new(Queue {
            items: Mutex::new(VecDeque::new()),
            wake: Notify::new(),
            stats: Arc::clone(&shared.stats),
            capacity: shared.config.queue,
        });
        let task = tokio::spawn(run(id, spec, secrets, link_url, shared, Arc::clone(&queue)));
        Self { queue, task }
    }

    /// Queues an alert; a full queue coalesces or drops the least urgent one and counts it.
    pub(super) fn push(&self, id: NotifierId, item: Item) {
        self.queue.push(id, item);
    }
}

async fn run<R: NotifierRepo>(
    id: NotifierId,
    spec: NotifierSpec,
    secrets: Secrets,
    link_url: Option<String>,
    shared: Arc<Shared<R>>,
    queue: Arc<Queue>,
) {
    let mut retries: Vec<Retry> = Vec::new();
    loop {
        let now = Instant::now();
        if let Some(index) = retries.iter().position(|retry| retry.due <= now) {
            let retry = retries.remove(index);
            let retry = attempt(
                id,
                &spec,
                &secrets,
                link_url.as_deref(),
                &shared,
                retry.items,
                retry.next,
            )
            .await;
            if let Some(retry) = retry {
                retries.push(retry);
            }
            continue;
        }
        if let Some(first) = queue.pop() {
            let mut items = vec![first];
            let deadline = Instant::now() + shared.config.gather;
            while items.len() < MAX_DIGEST {
                if let Some(item) = queue.pop() {
                    items.push(item);
                    continue;
                }
                let sleep = tokio::time::sleep_until(deadline);
                tokio::pin!(sleep);
                tokio::select! {
                    () = queue.wake.notified() => {}
                    () = &mut sleep => break,
                }
            }
            sort_items(&mut items);
            if let Some(retry) =
                attempt(id, &spec, &secrets, link_url.as_deref(), &shared, items, 0).await
            {
                retries.push(retry);
            }
            continue;
        }
        match retries.iter().map(|retry| retry.due).min() {
            Some(due) => {
                tokio::select! {
                    () = queue.wake.notified() => {}
                    () = tokio::time::sleep_until(due) => {}
                }
            }
            None => queue.wake.notified().await,
        }
    }
}

/// One try at delivering `items`; a retryable failure returns the retry to wait for.
async fn attempt<R: NotifierRepo>(
    id: NotifierId,
    spec: &NotifierSpec,
    secrets: &Secrets,
    link_url: Option<&str>,
    shared: &Arc<Shared<R>>,
    items: Vec<Item>,
    retry_index: usize,
) -> Option<Retry> {
    let message = Message::new(items, link_url, shared.clock.now());
    match shared.sender.send(spec, secrets, &message).await {
        Ok(()) => {
            debug!(kind = spec.kind(), title = %message.title, "notified");
            record(id, shared, None).await;
            None
        }
        Err(err) => {
            if err.retryable()
                && let Some(&wait) = shared.config.retries.get(retry_index)
            {
                warn!(kind = spec.kind(), %err, ?wait, "a notification failed: trying again later");
                Some(Retry {
                    items: message.items,
                    due: Instant::now() + wait,
                    next: retry_index + 1,
                })
            } else {
                warn!(kind = spec.kind(), %err, "a notification failed");
                record(id, shared, Some(err.recorded())).await;
                None
            }
        }
    }
}

async fn record<R: NotifierRepo>(id: NotifierId, shared: &Shared<R>, error: Option<String>) {
    if let Err(err) = shared
        .repo
        .record_delivery(id, shared.clock.now(), error)
        .await
    {
        warn!(%id, %err, "cannot record how a notification went");
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use uniwrt_core::{AlertId, EventId, NodeId, NotifierId, RuleId, Timestamp};
    use uniwrt_model::{
        alerts::{AlertCause, AlertRecord, AlertState},
        events::EventLevel,
    };
    use uniwrt_notify::{Item, Kind, Names};

    use super::{Queue, Stats, priority};

    fn item(id: i64, level: EventLevel, kind: Kind) -> Item {
        let at = Timestamp::from_unix_secs(1_800_000_000);
        let alert = AlertRecord {
            id: AlertId::new(id),
            rule: RuleId::new(1),
            state: AlertState {
                name: "Device offline".to_owned(),
                level,
                subject: format!("node:{id}/offline"),
                node: Some(NodeId::new(id)),
                client: None,
                started_at: at,
                last_at: at,
                resolved_at: None,
                resolution: None,
                count: 1,
                silenced: false,
                cause: AlertCause::Event {
                    event: EventId::new(1),
                    kind: "node_offline".to_owned(),
                    matches: 1,
                    condition: None,
                },
            },
            acknowledged: None,
        };
        Item::new(kind, alert, &Names::default(), None)
    }

    fn queue(capacity: usize) -> Queue {
        Queue {
            items: std::sync::Mutex::new(std::collections::VecDeque::new()),
            wake: tokio::sync::Notify::new(),
            stats: Arc::new(Stats::default()),
            capacity,
        }
    }

    #[test]
    fn the_queue_coalesces_by_alert_and_keeps_critical_first() {
        let queue = queue(2);
        let id = NotifierId::new(1);
        queue.push(id, item(1, EventLevel::Info, Kind::Opened));
        queue.push(id, item(2, EventLevel::Warning, Kind::Opened));
        // Same alert again: replaced, not added.
        queue.push(id, item(1, EventLevel::Info, Kind::Resolved));
        assert_eq!(
            queue
                .stats
                .coalesced
                .load(std::sync::atomic::Ordering::Relaxed),
            1
        );
        // A critical alert displaces the least urgent (the info one).
        queue.push(id, item(3, EventLevel::Critical, Kind::Opened));
        let dropped = queue
            .stats
            .dropped
            .load(std::sync::atomic::Ordering::Relaxed);
        assert_eq!(dropped, 1);
        let ids: Vec<_> = std::iter::from_fn(|| queue.pop())
            .map(|item| item.alert.id.get())
            .collect();
        assert_eq!(ids, [2, 3]);
    }

    #[test]
    fn a_lower_priority_item_is_dropped_when_the_queue_is_full() {
        let queue = queue(1);
        let id = NotifierId::new(1);
        queue.push(id, item(1, EventLevel::Critical, Kind::Resolved));
        queue.push(id, item(2, EventLevel::Info, Kind::Opened));
        let popped = queue.pop().unwrap();
        assert_eq!(popped.alert.id.get(), 1);
        assert_eq!(
            queue
                .stats
                .dropped
                .load(std::sync::atomic::Ordering::Relaxed),
            1
        );
        assert!(
            priority(&item(1, EventLevel::Critical, Kind::Opened))
                > priority(&item(1, EventLevel::Info, Kind::Opened))
        );
    }
}
