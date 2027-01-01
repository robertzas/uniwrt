//! Notifications (features/observability.md, Notifications; `uniwrt_notify`): the alerts the
//! alert engine stores ([`Event::Alerts`]) go through the notifiers' [`Policy`], which is also
//! ticked for reminders; what it decides goes to each notifier's worker, which gathers what
//! arrives together into one message, delivers it with its secrets from the vault, tries again
//! when that may help, and records how it went.
//!
//! Start it before the alert engine, so that it hears of what that one stores at its start; it
//! resumes the alerts already firing as heard of. The API changes notifiers and their settings
//! in the store and the vault, then [`Notify::reload`]s; [`Notify::test`] sends a test.

mod worker;

use std::{
    collections::{BTreeSet, HashMap},
    sync::Arc,
    time::Duration,
};

use tokio::{
    sync::{
        broadcast::{self, error::RecvError},
        mpsc, oneshot,
    },
    time::Instant,
};
use tracing::{debug, warn};
use uniwrt_core::{Clock, NotifierId};
use uniwrt_model::{
    alerts::{AlertFilter, AlertRecord},
    notify::{NotificationSettings, NotifierConfig, NotifierSpec},
};
use uniwrt_node::NodeLink;
use uniwrt_notify::{Item, Kind, Message, Names, Policy, Secrets, Send, SendError, Sender};
use uniwrt_store::{AlertRepo, NodeRepo, NotifierRepo, SettingsRepo, VaultRepo};

use self::worker::{MAX_DIGEST, Pending, Shared, Stats, Worker};
use crate::task::AbortTask;
use crate::{Engine, Event, engine::Context};

/// Where pending deliveries are kept across a stop, until the next start takes them over.
const PENDING_KEY: &str = "notifications.pending";

/// How long stopping tries to deliver pending notifications at once before saving them.
const SHUTDOWN_DRAIN: Duration = Duration::from_secs(2);
/// How long a failed clearing of the persisted pending list waits before its next try.
const CLEAR_RETRY_MIN: Duration = Duration::from_millis(250);
const CLEAR_RETRY_MAX: Duration = Duration::from_secs(30);

#[derive(Debug, Clone)]
pub struct NotifyConfig {
    /// How often reminders are looked at.
    pub tick_every: Duration,
    /// How long a worker waits after an alert for more, to send them together.
    pub gather: Duration,
    /// How long to wait before each new try of a delivery that failed.
    pub retries: Vec<Duration>,
    /// How many alerts may wait for one notifier.
    pub queue: usize,
}

impl Default for NotifyConfig {
    fn default() -> Self {
        Self {
            tick_every: Duration::from_secs(30),
            gather: Duration::from_secs(2),
            retries: vec![
                Duration::from_secs(15),
                Duration::from_mins(1),
                Duration::from_mins(5),
            ],
            queue: 256,
        }
    }
}

/// What the notification workers dropped or coalesced so far.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct NotifyStats {
    pub dropped: u64,
    pub coalesced: u64,
}

/// The notifications stopped.
#[derive(Debug, thiserror::Error)]
#[error("notifications are not running")]
pub struct NotifyStopped;

/// The API's way to the notifications. Clones share it.
#[derive(Clone)]
pub struct Notify {
    commands: mpsc::Sender<Command>,
    sender: Sender,
    clock: Arc<dyn Clock>,
    stats: Arc<Stats>,
}

impl std::fmt::Debug for Notify {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Notify").finish_non_exhaustive()
    }
}

enum Command {
    Reload(oneshot::Sender<()>),
}

impl Notify {
    /// The workers' dropped and coalesced notification counters.
    pub fn stats(&self) -> NotifyStats {
        self.stats.snapshot()
    }

    /// Reads the notifiers, their secrets and the settings again, once they changed; returns
    /// once they apply.
    pub async fn reload(&self) -> Result<(), NotifyStopped> {
        let (done, applied) = oneshot::channel();
        self.commands
            .send(Command::Reload(done))
            .await
            .map_err(|_| NotifyStopped)?;
        applied.await.map_err(|_| NotifyStopped)
    }

    /// Sends a test through a notifier, stored or not, at once and once.
    pub async fn test(
        &self,
        spec: &NotifierSpec,
        secrets: &Secrets,
        link_url: Option<&str>,
    ) -> Result<(), SendError> {
        let message = Message::test(link_url, self.clock.now());
        self.sender.send(spec, secrets, &message).await
    }
}

/// Sends notifications until stopped.
pub struct Notifications {
    stop: oneshot::Sender<()>,
    task: AbortTask,
    handle: Notify,
}

impl Notifications {
    /// Starts following what the alert engine stores.
    pub async fn start<L, R, V>(
        engine: &Engine<L>,
        repo: R,
        vault: V,
        sender: Sender,
        config: NotifyConfig,
    ) -> Self
    where
        L: NodeLink,
        R: NotifierRepo + NodeRepo + SettingsRepo + AlertRepo + Clone + 'static,
        V: VaultRepo + 'static,
    {
        let bus = engine.subscribe();
        let ctx = Arc::clone(engine.context());
        let clock = Arc::clone(&ctx.clock);
        let tick_every = config.tick_every;
        let stats = Arc::new(Stats::default());
        let (restored_done, restored_done_rx) = mpsc::unbounded_channel();
        let mut task = Task {
            ctx,
            vault,
            shared: Arc::new(Shared {
                repo: repo.clone(),
                sender: sender.clone(),
                clock: Arc::clone(&clock),
                config,
                stats: Arc::clone(&stats),
                restored_done,
            }),
            repo,
            policy: Policy::new(),
            workers: HashMap::new(),
            link_url: None,
            restored_remaining: 0,
            pending_key_held: false,
            pending_restored: false,
            clear_retry_at: None,
            clear_retry_delay: CLEAR_RETRY_MIN,
        };
        if task.reload().await {
            task.restore_pending().await;
        }
        let active = AlertFilter {
            active: true,
            ..AlertFilter::default()
        };
        match task.repo.alerts(active, None, 10_000).await {
            Ok(firing) => task.policy.resume(firing, clock.now()),
            Err(err) => warn!(%err, "cannot read the alerts firing: they may be notified again"),
        }
        let (commands, received) = mpsc::channel(8);
        let (stop, stopped) = oneshot::channel();
        let task = tokio::spawn(task.run(bus, received, tick_every, stopped, restored_done_rx));
        Self {
            stop,
            task: task.into(),
            handle: Notify {
                commands,
                sender,
                clock,
                stats,
            },
        }
    }

    pub fn handle(&self) -> Notify {
        self.handle.clone()
    }

    pub async fn stop(self) {
        let _ = self.stop.send(());
        let _ = self.task.await;
    }
}

/// What a worker was started with: one that changed is started again.
#[derive(PartialEq, Eq)]
struct Started {
    config: NotifierConfig,
    secrets: Secrets,
    link_url: Option<String>,
}

struct Task<R, V> {
    ctx: Arc<Context>,
    repo: R,
    vault: V,
    shared: Arc<Shared<R>>,
    policy: Policy,
    workers: HashMap<NotifierId, (Started, Worker)>,
    link_url: Option<String>,
    /// Restored deliveries still waiting to finish (delivered, failed, or dropped).
    restored_remaining: usize,
    /// Whether `PENDING_KEY` still holds the restored list to clear once all are resolved.
    pending_key_held: bool,
    /// Whether the persisted list was read (or found absent) successfully.
    pending_restored: bool,
    clear_retry_at: Option<Instant>,
    clear_retry_delay: Duration,
}

impl<R, V> Task<R, V>
where
    R: NotifierRepo + NodeRepo + SettingsRepo + Clone + 'static,
    V: VaultRepo,
{
    async fn run(
        mut self,
        mut bus: broadcast::Receiver<Event>,
        mut commands: mpsc::Receiver<Command>,
        tick_every: Duration,
        mut stopped: oneshot::Receiver<()>,
        mut restored_done: mpsc::UnboundedReceiver<usize>,
    ) {
        let mut tick = tokio::time::interval(tick_every);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            let clear_retry = self.clear_retry_at;
            let sends = tokio::select! {
                event = bus.recv() => match event {
                    Ok(Event::Alerts { alerts }) => {
                        let now = self.ctx.clock.now();
                        self.policy.alerts(&alerts, now)
                    }
                    Ok(_) => Vec::new(),
                    Err(RecvError::Lagged(missed)) => {
                        warn!(missed, "notifications fell behind the bus: alerts may be missed");
                        Vec::new()
                    }
                    Err(RecvError::Closed) => break,
                },
                Some(command) = commands.recv() => match command {
                    Command::Reload(done) => {
                        if self.reload().await && !self.pending_restored {
                            self.restore_pending().await;
                        }
                        let _ = done.send(());
                        Vec::new()
                    }
                },
                _ = tick.tick() => {
                    let now = self.ctx.clock.now();
                    self.policy.tick(now)
                }
                Some(resolved) = restored_done.recv() => {
                    self.restored_resolved(resolved).await;
                    Vec::new()
                }
                () = async {
                    match clear_retry {
                        Some(at) => tokio::time::sleep_until(at).await,
                        None => std::future::pending().await,
                    }
                } => {
                    if self.pending_key_held && self.restored_remaining == 0 {
                        self.clear_pending_key().await;
                    } else {
                        self.clear_retry_at = None;
                    }
                    Vec::new()
                }
                _ = &mut stopped => break,
            };
            self.dispatch(sends).await;
        }
        self.shutdown(restored_done).await;
    }

    /// Accounts for finished restored deliveries, clearing the persisted list once none remain.
    async fn restored_resolved(&mut self, count: usize) {
        self.restored_remaining = self.restored_remaining.saturating_sub(count);
        if self.restored_remaining == 0 && self.pending_key_held {
            self.clear_pending_key().await;
        }
    }

    async fn clear_pending_key(&mut self) {
        if self.try_clear_pending_key().await {
            return;
        }
        self.pending_key_held = true;
        self.clear_retry_at = Some(Instant::now() + self.clear_retry_delay);
        self.clear_retry_delay = (self.clear_retry_delay * 2).min(CLEAR_RETRY_MAX);
    }

    async fn try_clear_pending_key(&mut self) -> bool {
        match self
            .repo
            .put_setting(PENDING_KEY, serde_json::Value::Null)
            .await
        {
            Ok(()) => {
                self.pending_key_held = false;
                self.clear_retry_at = None;
                self.clear_retry_delay = CLEAR_RETRY_MIN;
                true
            }
            Err(err) => {
                warn!(%err, "cannot clear the restored pending notifications");
                false
            }
        }
    }

    /// Clears the persisted list at shutdown with a few bounded immediate retries.
    async fn clear_pending_key_retrying(&mut self) {
        for attempt in 0..3 {
            if !self.pending_key_held || self.try_clear_pending_key().await {
                return;
            }
            if attempt < 2 {
                tokio::time::sleep(CLEAR_RETRY_MIN).await;
            }
        }
    }

    /// Stops all workers, saves what was pending before trying to deliver it, and drains all
    /// notifiers together under one shared deadline; whatever did not go out stays persisted for
    /// the next start.
    #[allow(clippy::too_many_lines)]
    async fn shutdown(mut self, mut restored_done: mpsc::UnboundedReceiver<usize>) {
        let workers = std::mem::take(&mut self.workers);
        let mut batches: Vec<(NotifierId, Started, Vec<Pending>)> = Vec::new();
        for (id, (started, worker)) in workers {
            let taken = worker.stop_and_take().await;
            if !taken.is_empty() {
                batches.push((id, started, taken));
            }
        }
        // Persist everything before attempting any delivery: a crash, or the shared deadline
        // cutting the drains short, still leaves every pending item for the next start.
        let all: Vec<(NotifierId, Item)> = batches
            .iter()
            .flat_map(|(id, _, taken)| taken.iter().map(move |pending| (*id, pending.item.clone())))
            .collect();
        if !all.is_empty() {
            let value = encode_pending(&all);
            match self.shared.repo.put_setting(PENDING_KEY, value).await {
                Ok(()) => self.pending_key_held = true,
                Err(err) => warn!(%err, "cannot save pending notifications"),
            }
        }
        let deadline = tokio::time::Instant::now() + SHUTDOWN_DRAIN;
        let mut drains = tokio::task::JoinSet::new();
        let mut reserved: HashMap<NotifierId, Vec<Pending>> = HashMap::new();
        for (id, started, taken) in batches {
            let spec = started.config.spec.clone();
            let secrets = started.secrets.clone();
            let link_url = started.link_url.clone();
            let shared = Arc::clone(&self.shared);
            reserved.insert(id, taken.clone());
            drains.spawn(async move {
                let mut remaining = Vec::new();
                let mut resolved_restored = 0usize;
                let mut delivered = false;
                let mut chunks = taken.chunks(MAX_DIGEST);
                while let Some(chunk) = chunks.next() {
                    let items: Vec<Item> =
                        chunk.iter().map(|pending| pending.item.clone()).collect();
                    let message = Message::new(items, link_url.as_deref(), shared.clock.now());
                    let sent = tokio::time::timeout_at(
                        deadline,
                        shared.sender.send(&spec, &secrets, &message),
                    )
                    .await;
                    if let Ok(Ok(())) = sent {
                        delivered = true;
                        resolved_restored +=
                            chunk.iter().filter(|pending| pending.restored).count();
                    } else {
                        remaining.extend(chunk.iter().cloned());
                        for rest in chunks {
                            remaining.extend(rest.iter().cloned());
                        }
                        break;
                    }
                }
                if delivered
                    && remaining.is_empty()
                    && let Err(err) = shared
                        .repo
                        .record_delivery(id, shared.clock.now(), None)
                        .await
                {
                    warn!(%id, %err, "cannot record how a notification went");
                }
                (id, remaining, resolved_restored, shared)
            });
        }
        let mut remaining: Vec<(NotifierId, Pending)> = Vec::new();
        let mut resolved_restored = 0usize;
        while let Some(joined) = drains.join_next().await {
            match joined {
                Ok((id, left, restored, _shared)) => {
                    reserved.remove(&id);
                    resolved_restored += restored;
                    remaining.extend(left.into_iter().map(|pending| (id, pending)));
                }
                Err(err) => warn!(%err, "a notification drain task failed"),
            }
        }
        // A drain task that failed before returning left its whole reservation persisted above.
        for (id, taken) in reserved {
            remaining.extend(taken.into_iter().map(|pending| (id, pending)));
        }
        while let Ok(resolved) = restored_done.try_recv() {
            resolved_restored += resolved;
        }
        self.restored_remaining = self.restored_remaining.saturating_sub(resolved_restored);
        if !remaining.is_empty() {
            let items: Vec<(NotifierId, Item)> = remaining
                .into_iter()
                .map(|(id, pending)| (id, pending.item))
                .collect();
            let value = encode_pending(&items);
            match self.shared.repo.put_setting(PENDING_KEY, value).await {
                Ok(()) => self.pending_key_held = true,
                Err(err) => warn!(%err, "cannot save pending notifications"),
            }
        } else if self.pending_key_held {
            self.clear_pending_key_retrying().await;
        }
    }

    /// Takes over the pending deliveries a previous stop saved, if any. The persisted list is
    /// cleared only once every restored delivery has finished, so a crash before then does not
    /// lose them.
    async fn restore_pending(&mut self) {
        let value = match self.repo.setting(PENDING_KEY).await {
            Ok(Some(value)) if !value.is_null() => value,
            Ok(_) => {
                self.pending_restored = true;
                return;
            }
            Err(err) => {
                warn!(%err, "cannot read pending notifications");
                return;
            }
        };
        self.pending_restored = true;
        let mut dropped = 0usize;
        let mut by_notifier: HashMap<NotifierId, Vec<Pending>> = HashMap::new();
        for (id, item) in decode_pending(&value) {
            if self.workers.contains_key(&id) {
                by_notifier.entry(id).or_default().push(Pending {
                    item,
                    restored: true,
                });
            } else {
                dropped += 1;
            }
        }
        let mut queued = 0usize;
        for (id, pending) in by_notifier {
            if let Some((_, worker)) = self.workers.get(&id) {
                queued += pending.len();
                worker.restore_pending(pending);
            }
        }
        if dropped > 0 {
            warn!(
                dropped,
                "dropped pending notifications of removed notifiers"
            );
        }
        if queued > 0 {
            self.restored_remaining = queued;
            self.pending_key_held = true;
        } else {
            self.clear_pending_key().await;
        }
    }

    /// The enabled notifiers, their secrets and the settings, from the store and the vault.
    /// Returns false when the notifiers could not be read, leaving the current workers alone:
    /// the persisted pending list must then not be treated as having no destination.
    async fn reload(&mut self) -> bool {
        let link_url = match self.repo.setting(NotificationSettings::KEY).await {
            Ok(Some(value)) => {
                serde_json::from_value::<NotificationSettings>(value)
                    .unwrap_or_default()
                    .link_url
            }
            Ok(None) => None,
            Err(err) => {
                warn!(%err, "cannot read the notification settings");
                self.link_url.clone()
            }
        };
        let notifiers = match self.repo.notifiers().await {
            Ok(notifiers) => notifiers,
            Err(err) => {
                warn!(%err, "cannot read the notifiers");
                return false;
            }
        };
        let mut old = std::mem::take(&mut self.workers);
        let mut workers = HashMap::new();
        let mut filters = Vec::new();
        for notifier in notifiers.into_iter().filter(|n| n.config.enabled) {
            let id = notifier.id;
            let started = Started {
                secrets: self.secrets(id).await,
                config: notifier.config,
                link_url: link_url.clone(),
            };
            filters.push((id, started.config.filter.clone()));
            let worker = match old.remove(&id) {
                Some((before, worker)) if before == started => worker,
                Some((_, worker)) => {
                    // The notifier changed: keep its queued and retrying deliveries and hand
                    // them to its new worker, in their original order and without capacity or
                    // coalescing drops.
                    let pending = worker.stop_and_take().await;
                    if !pending.is_empty() {
                        debug!(%id, pending = pending.len(), "migrating pending notifications");
                    }
                    Worker::start_with_pending(
                        id,
                        started.config.spec.clone(),
                        started.secrets.clone(),
                        link_url.clone(),
                        Arc::clone(&self.shared),
                        pending,
                    )
                }
                None => Worker::start(
                    id,
                    started.config.spec.clone(),
                    started.secrets.clone(),
                    link_url.clone(),
                    Arc::clone(&self.shared),
                ),
            };
            workers.insert(id, (started, worker));
        }
        // Workers of notifiers gone or disabled stop; their pending deliveries no longer have
        // a destination.
        for (id, (_, worker)) in old {
            let pending = worker.stop_and_take().await;
            if !pending.is_empty() {
                warn!(%id, pending = pending.len(), "dropping pending notifications of a disabled or deleted notifier");
                let dropped_restored = pending.iter().filter(|pending| pending.restored).count();
                self.restored_resolved(dropped_restored).await;
            }
        }
        self.workers = workers;
        self.policy.set_notifiers(filters);
        self.link_url = link_url;
        true
    }

    async fn secrets(&self, id: NotifierId) -> Secrets {
        match self.vault.secret(&Secrets::vault_name(id)).await {
            Ok(Some(sealed)) => Secrets::from_json(&sealed).unwrap_or_else(|err| {
                warn!(%id, %err, "the notifier's secrets are unreadable");
                Secrets::default()
            }),
            Ok(None) => Secrets::default(),
            Err(err) => {
                warn!(%id, %err, "cannot read the notifier's secrets");
                Secrets::default()
            }
        }
    }

    /// Hands each send to its notifier's worker, in words.
    async fn dispatch(&self, sends: Vec<Send>) {
        if sends.is_empty() {
            return;
        }
        let names = self.names(&sends).await;
        for send in sends {
            if let Some((_, worker)) = self.workers.get(&send.notifier) {
                let item = Item::new(send.kind, send.alert, &names, self.link_url.as_deref());
                worker.push(send.notifier, item);
            }
        }
    }

    /// What the nodes and the clients of `sends` are called.
    async fn names(&self, sends: &[Send]) -> Names {
        let mut names = Names::default();
        match self.repo.nodes().await {
            Ok(nodes) => names.nodes = nodes.into_iter().map(|n| (n.id, n.name)).collect(),
            Err(err) => warn!(%err, "cannot read the nodes' names"),
        }
        let macs: BTreeSet<_> = sends.iter().filter_map(|s| s.alert.state.client).collect();
        if !macs.is_empty() {
            let clients = self.ctx.clients().clients();
            names.clients = clients
                .iter()
                .filter(|c| macs.contains(&c.mac))
                .filter_map(|c| Some((c.mac, c.alias.clone().or_else(|| c.hostname.clone())?)))
                .collect();
        }
        names
    }
}

fn encode_pending(pending: &[(NotifierId, Item)]) -> serde_json::Value {
    serde_json::Value::Array(
        pending
            .iter()
            .map(|(notifier, item)| {
                serde_json::json!({
                    "notifier": notifier.get(),
                    "kind": item.kind.name(),
                    "alert": &item.alert,
                    "subject": &item.subject,
                    "cause": &item.cause,
                    "link": &item.link,
                })
            })
            .collect(),
    )
}

fn decode_pending(value: &serde_json::Value) -> Vec<(NotifierId, Item)> {
    let Some(entries) = value.as_array() else {
        return Vec::new();
    };
    let mut pending = Vec::new();
    for entry in entries {
        let Some(id) = entry.get("notifier").and_then(serde_json::Value::as_i64) else {
            continue;
        };
        let Some(kind) = entry
            .get("kind")
            .and_then(serde_json::Value::as_str)
            .and_then(kind_from_name)
        else {
            continue;
        };
        let Some(alert) = entry
            .get("alert")
            .cloned()
            .and_then(|value| serde_json::from_value::<AlertRecord>(value).ok())
        else {
            continue;
        };
        let Some(subject) = entry.get("subject").and_then(serde_json::Value::as_str) else {
            continue;
        };
        let cause = entry
            .get("cause")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned);
        let link = entry
            .get("link")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned);
        pending.push((
            NotifierId::new(id),
            Item {
                kind,
                alert,
                subject: subject.to_owned(),
                cause,
                link,
            },
        ));
    }
    pending
}

fn kind_from_name(name: &str) -> Option<Kind> {
    match name {
        "opened" => Some(Kind::Opened),
        "reopened" => Some(Kind::Reopened),
        "reminder" => Some(Kind::Reminder),
        "resolved" => Some(Kind::Resolved),
        "test" => Some(Kind::Test),
        "digest" => Some(Kind::Digest),
        _ => None,
    }
}

#[cfg(test)]
mod tests;
