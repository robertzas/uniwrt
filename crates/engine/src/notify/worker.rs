//! One notifier's deliveries, in order: what arrives within [`NotifyConfig::gather`] of the
//! first goes out together (one alert as itself, several as a digest of at most
//! [`MAX_DIGEST`]), and a delivery that fails in a way that may pass is retried later. Later
//! items wait behind a pending retry so notifications keep their order; a bounded queue
//! coalesces by alert id only when safe (never replacing an active notification with a
//! resolution), keeps critical alerts first and counts what it drops. Everything not delivered
//! yet stays in the shared queue state, so stopping a worker can migrate or persist it. Each
//! final outcome is recorded on the notifier.

use std::{
    cmp::Reverse,
    collections::VecDeque,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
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
    task: Option<JoinHandle<()>>,
}

impl Drop for Worker {
    fn drop(&mut self) {
        if let Some(task) = &self.task {
            task.abort();
        }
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
    state: Mutex<State>,
    wake: Notify,
    stats: Arc<Stats>,
    capacity: usize,
}

#[derive(Default)]
struct State {
    /// Items waiting for their turn, in arrival order.
    items: VecDeque<Item>,
    /// A batch waiting for its next try after a retryable failure. Later items wait behind it.
    retry: Option<Retry>,
    /// The batch being gathered or delivered now; kept here too so stopping the worker can
    /// migrate or persist it instead of losing it.
    inflight: Option<Vec<Item>>,
}

struct Retry {
    items: Vec<Item>,
    due: Instant,
    next: usize,
}

enum Gathered {
    Added,
    Full,
    Empty,
}

impl Queue {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn push(&self, id: NotifierId, item: Item) {
        let mut state = self.lock();
        // One alert queued several times before its turn goes out once, in its latest form,
        // unless replacing it would hide a more urgent notification (an opening before its
        // resolution, say).
        if let Some(index) = state
            .items
            .iter()
            .position(|queued| queued.alert.id == item.alert.id && can_coalesce(queued, &item))
        {
            state.items[index] = item;
            self.stats.coalesced.fetch_add(1, Ordering::Relaxed);
            self.wake.notify_one();
            return;
        }
        if state.items.len() >= self.capacity.max(1) {
            let urgency = priority(&item);
            if let Some((index, worst)) = state
                .items
                .iter()
                .enumerate()
                .map(|(index, queued)| (index, priority(queued)))
                .min_by_key(|&(_, priority)| priority)
                && urgency > worst
            {
                state.items.remove(index);
                self.stats.dropped.fetch_add(1, Ordering::Relaxed);
                debug!(%id, "the notifier's queue is full: a lower-priority notification was dropped");
            } else {
                self.stats.dropped.fetch_add(1, Ordering::Relaxed);
                warn!(%id, "the notifier's queue is full: a notification is dropped");
                return;
            }
        }
        state.items.push_back(item);
        self.wake.notify_one();
    }

    fn has_items(&self) -> bool {
        !self.lock().items.is_empty()
    }

    fn retry_due(&self) -> Option<Instant> {
        self.lock().retry.as_ref().map(|retry| retry.due)
    }

    fn begin_retry(&self, now: Instant) -> Option<(Vec<Item>, usize)> {
        let mut state = self.lock();
        if state.retry.as_ref()?.due > now {
            return None;
        }
        let retry = state.retry.take()?;
        state.inflight = Some(retry.items.clone());
        Some((retry.items, retry.next))
    }

    fn begin_gather(&self) -> bool {
        let mut state = self.lock();
        let Some(first) = state.items.pop_front() else {
            return false;
        };
        state.inflight = Some(vec![first]);
        true
    }

    fn gather_more(&self, max: usize) -> Gathered {
        let mut state = self.lock();
        if state.inflight.is_none() {
            return Gathered::Full;
        }
        if state
            .inflight
            .as_ref()
            .is_some_and(|inflight| inflight.len() >= max)
        {
            return Gathered::Full;
        }
        let Some(item) = state.items.pop_front() else {
            return Gathered::Empty;
        };
        if let Some(inflight) = state.inflight.as_mut() {
            inflight.push(item);
        }
        Gathered::Added
    }

    fn inflight_clone(&self) -> Option<Vec<Item>> {
        self.lock().inflight.clone()
    }

    fn finish_inflight(&self) {
        self.lock().inflight = None;
    }

    fn put_retry(&self, retry: Retry) {
        let mut state = self.lock();
        state.inflight = None;
        state.retry = Some(retry);
    }

    /// Everything not delivered yet, oldest first: the batch in flight, a pending retry, then
    /// the items still queued.
    fn drain(&self) -> Vec<Item> {
        let mut state = self.lock();
        let mut pending = Vec::new();
        if let Some(inflight) = state.inflight.take() {
            pending.extend(inflight);
        }
        if let Some(retry) = state.retry.take() {
            pending.extend(retry.items);
        }
        pending.extend(state.items.drain(..));
        pending
    }
}

/// Whether `incoming` may replace a queued `existing` item for the same alert: a resolution
/// never replaces a still-active notification, and a lower-priority form never replaces a
/// higher one.
fn can_coalesce(existing: &Item, incoming: &Item) -> bool {
    let active = matches!(
        existing.kind,
        Kind::Opened | Kind::Reopened | Kind::Reminder
    );
    !(active && incoming.kind == Kind::Resolved) && priority(incoming) >= priority(existing)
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

impl Worker {
    pub(super) fn start<R: NotifierRepo + 'static>(
        id: NotifierId,
        spec: NotifierSpec,
        secrets: Secrets,
        link_url: Option<String>,
        shared: Arc<Shared<R>>,
    ) -> Self {
        let queue = Arc::new(Queue {
            state: Mutex::new(State::default()),
            wake: Notify::new(),
            stats: Arc::clone(&shared.stats),
            capacity: shared.config.queue,
        });
        let task = tokio::spawn(run(id, spec, secrets, link_url, shared, Arc::clone(&queue)));
        Self {
            queue,
            task: Some(task),
        }
    }

    /// Queues an alert; a full queue coalesces or drops the least urgent one and counts it.
    pub(super) fn push(&self, id: NotifierId, item: Item) {
        self.queue.push(id, item);
    }

    /// Stops the worker and takes everything it has not delivered yet, oldest first.
    pub(super) async fn stop_and_take(mut self) -> Vec<Item> {
        if let Some(task) = self.task.take() {
            task.abort();
            let _ = task.await;
        }
        self.queue.drain()
    }
}

/// One notifier's delivery setup: what an attempt needs besides its items.
struct Delivery<'a, R> {
    id: NotifierId,
    spec: &'a NotifierSpec,
    secrets: &'a Secrets,
    link_url: Option<&'a str>,
    shared: &'a Arc<Shared<R>>,
    queue: &'a Queue,
}

impl<R: NotifierRepo> Delivery<'_, R> {
    /// One try at delivering `items`; a retryable failure leaves it waiting for its next try.
    async fn attempt(&self, mut items: Vec<Item>, retry_index: usize) {
        sort_items(&mut items);
        let message = Message::new(items, self.link_url, self.shared.clock.now());
        match self
            .shared
            .sender
            .send(self.spec, self.secrets, &message)
            .await
        {
            Ok(()) => {
                self.queue.finish_inflight();
                debug!(kind = self.spec.kind(), title = %message.title, "notified");
                record(self.id, self.shared, None).await;
            }
            Err(err) => {
                if err.retryable()
                    && let Some(&wait) = self.shared.config.retries.get(retry_index)
                {
                    warn!(kind = self.spec.kind(), %err, ?wait, "a notification failed: trying again later");
                    self.queue.put_retry(Retry {
                        items: message.items,
                        due: Instant::now() + wait,
                        next: retry_index + 1,
                    });
                } else {
                    warn!(kind = self.spec.kind(), %err, "a notification failed");
                    self.queue.finish_inflight();
                    record(self.id, self.shared, Some(err.recorded())).await;
                }
            }
        }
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
    let delivery = Delivery {
        id,
        spec: &spec,
        secrets: &secrets,
        link_url: link_url.as_deref(),
        shared: &shared,
        queue: &queue,
    };
    loop {
        let now = Instant::now();
        // A pending retry is a head-of-line barrier: later items wait behind it so the user
        // hears of earlier alerts before later ones.
        if let Some(due) = queue.retry_due() {
            if due <= now {
                if let Some((items, next)) = queue.begin_retry(now) {
                    delivery.attempt(items, next).await;
                }
            } else {
                tokio::time::sleep_until(due).await;
            }
            continue;
        }
        if queue.has_items() {
            if !queue.begin_gather() {
                continue;
            }
            let deadline = Instant::now() + shared.config.gather;
            loop {
                match queue.gather_more(MAX_DIGEST) {
                    Gathered::Added => {}
                    Gathered::Full => break,
                    Gathered::Empty => {
                        let sleep = tokio::time::sleep_until(deadline);
                        tokio::pin!(sleep);
                        tokio::select! {
                            () = queue.wake.notified() => {}
                            () = &mut sleep => break,
                        }
                    }
                }
            }
            if let Some(items) = queue.inflight_clone() {
                delivery.attempt(items, 0).await;
            }
            continue;
        }
        queue.wake.notified().await;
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

    use super::{Queue, State, Stats, priority};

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
            state: std::sync::Mutex::new(State::default()),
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
        // Same alert, a more urgent update: replaced, not added.
        queue.push(id, item(1, EventLevel::Critical, Kind::Reopened));
        assert_eq!(
            queue
                .stats
                .coalesced
                .load(std::sync::atomic::Ordering::Relaxed),
            1
        );
        // A critical alert displaces the least urgent (the warning one).
        queue.push(id, item(3, EventLevel::Critical, Kind::Opened));
        let dropped = queue
            .stats
            .dropped
            .load(std::sync::atomic::Ordering::Relaxed);
        assert_eq!(dropped, 1);
        let items: Vec<_> = queue.drain();
        let ids: Vec<_> = items.iter().map(|item| item.alert.id.get()).collect();
        assert_eq!(ids, [1, 3]);
    }

    #[test]
    fn a_critical_opened_is_not_replaced_by_a_lower_priority_resolved() {
        let queue = queue(4);
        let id = NotifierId::new(1);
        queue.push(id, item(1, EventLevel::Critical, Kind::Opened));
        queue.push(id, item(1, EventLevel::Critical, Kind::Resolved));
        assert_eq!(
            queue
                .stats
                .coalesced
                .load(std::sync::atomic::Ordering::Relaxed),
            0
        );
        let items: Vec<_> = queue.drain();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].kind, Kind::Opened);
        assert_eq!(items[1].kind, Kind::Resolved);
    }

    #[test]
    fn a_lower_priority_item_is_dropped_when_the_queue_is_full() {
        let queue = queue(1);
        let id = NotifierId::new(1);
        queue.push(id, item(1, EventLevel::Critical, Kind::Resolved));
        queue.push(id, item(2, EventLevel::Info, Kind::Opened));
        let items = queue.drain();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].alert.id.get(), 1);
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
