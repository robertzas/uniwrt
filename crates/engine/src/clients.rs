//! Keeping the clients' book (`uniwrt_clients`; features/observability.md, Clients): restored
//! from the store before the nodes are watched, its records and sessions saved through
//! [`ClientRepo`] as [`Event::Clients`] announces them, and clients long gone (and sessions
//! older than [`RecorderConfig::keep`]) pruned every [`RecorderConfig::prune_every`].

use std::{sync::Arc, time::Duration};

use tokio::sync::{
    broadcast::{self, error::RecvError},
    oneshot,
};
use tracing::warn;
use uniwrt_clients::Changes;
use uniwrt_node::NodeLink;
use uniwrt_store::ClientRepo;

use crate::task::AbortTask;
use crate::{ClockGuard, Engine, Event, engine::Context};

#[derive(Debug, Clone, Copy)]
pub struct RecorderConfig {
    /// How long sessions are kept; the book forgets clients without an alias after its own
    /// `forget_after`, which should match.
    pub keep: Duration,
    pub prune_every: Duration,
    /// Pruning is skipped while the controller's clock is outside this window.
    pub clock_guard: ClockGuard,
}

impl Default for RecorderConfig {
    fn default() -> Self {
        Self {
            keep: Duration::from_hours(30 * 24),
            prune_every: Duration::from_hours(1),
            clock_guard: ClockGuard::default(),
        }
    }
}

/// Saves the clients' book until stopped.
#[derive(Debug)]
pub struct ClientRecorder {
    stop: oneshot::Sender<()>,
    task: AbortTask,
}

impl ClientRecorder {
    /// Restores the book from `repo` (a store that cannot be read leaves it empty, with a
    /// warning), then records. Start it before adding nodes, so the first builds find their
    /// clients' history.
    pub async fn start<L: NodeLink, S: ClientRepo + 'static>(
        engine: &Engine<L>,
        repo: S,
        config: RecorderConfig,
    ) -> Self {
        let ctx = Arc::clone(engine.context());
        let bus = engine.subscribe();
        let restored = async {
            Ok::<_, uniwrt_store::Error>((repo.clients().await?, repo.latest_sessions().await?))
        };
        match restored.await {
            Ok((records, sessions)) => {
                let changes = ctx.clients().restore(records, sessions);
                ctx.publish_clients(changes);
            }
            Err(err) => warn!(%err, "cannot read the clients; starting without their history"),
        }
        let (stop, stopped) = oneshot::channel();
        let task = tokio::spawn(run(ctx, bus, repo, config, stopped));
        Self {
            stop,
            task: task.into(),
        }
    }

    /// Saves what is left, and stops.
    pub async fn stop(self) {
        let _ = self.stop.send(());
        let _ = self.task.await;
    }
}

/// The first delay before retrying a failed clients save, doubled up to [`SAVE_RETRY_MAX`].
const SAVE_RETRY_MIN: Duration = Duration::from_millis(250);
const SAVE_RETRY_MAX: Duration = Duration::from_secs(30);

async fn run<S: ClientRepo>(
    ctx: Arc<Context>,
    mut bus: broadcast::Receiver<Event>,
    repo: S,
    config: RecorderConfig,
    mut stopped: oneshot::Receiver<()>,
) {
    let mut prune = tokio::time::interval(config.prune_every);
    let mut retry_at: Option<tokio::time::Instant> = None;
    let mut retry_delay = SAVE_RETRY_MIN;
    loop {
        let retry = retry_at;
        tokio::select! {
            event = bus.recv() => match event {
                Ok(Event::Clients { changes }) => {
                    try_save(&ctx, &repo, &changes, &mut retry_at, &mut retry_delay).await;
                }
                Ok(_) => {}
                Err(RecvError::Lagged(_)) => {
                    let unsaved = ctx.clients().unsaved();
                    try_save(&ctx, &repo, &unsaved, &mut retry_at, &mut retry_delay).await;
                }
                Err(RecvError::Closed) => return,
            },
            _ = prune.tick() => {
                let now = ctx.clock.now();
                let Some(before) = config.clock_guard.prune_before(now, config.keep) else {
                    warn!(%now, "clock is implausible; skipping the clients prune");
                    continue;
                };
                let changes = ctx.clients().prune(now);
                ctx.publish_clients(changes);
                if let Err(err) = repo.prune_clients(before).await {
                    warn!(%err, "cannot prune the clients");
                }
            }
            () = async {
                match retry {
                    Some(at) => tokio::time::sleep_until(at).await,
                    None => std::future::pending().await,
                }
            } => {
                let unsaved = ctx.clients().unsaved();
                if unsaved.is_empty() {
                    retry_at = None;
                    retry_delay = SAVE_RETRY_MIN;
                } else {
                    try_save(&ctx, &repo, &unsaved, &mut retry_at, &mut retry_delay).await;
                }
            }
            _ = &mut stopped => {
                // What the bus holds yet, then whatever was not saved.
                while let Ok(event) = bus.try_recv() {
                    if let Event::Clients { changes } = event {
                        let _ = save(&ctx, &repo, &changes).await;
                    }
                }
                let unsaved = ctx.clients().unsaved();
                let _ = save(&ctx, &repo, &unsaved).await;
                return;
            }
        }
    }
}

async fn try_save<S: ClientRepo>(
    ctx: &Context,
    repo: &S,
    changes: &Changes,
    retry_at: &mut Option<tokio::time::Instant>,
    retry_delay: &mut Duration,
) {
    if changes.records.is_empty() && changes.sessions.is_empty() {
        settle_retry(ctx, retry_at, retry_delay);
        return;
    }
    if save(ctx, repo, changes).await {
        settle_retry(ctx, retry_at, retry_delay);
    } else {
        *retry_at = Some(tokio::time::Instant::now() + *retry_delay);
        *retry_delay = (*retry_delay * 2).min(SAVE_RETRY_MAX);
    }
}

/// Clears the retry timer and backoff when nothing is pending any more; keeps (or arms) the
/// retry while an earlier failed write is still pending, so a later successful save cannot
/// strand it without a scheduled retry.
fn settle_retry(
    ctx: &Context,
    retry_at: &mut Option<tokio::time::Instant>,
    retry_delay: &mut Duration,
) {
    if ctx.clients().has_pending() {
        if retry_at.is_none() {
            *retry_at = Some(tokio::time::Instant::now() + *retry_delay);
        }
    } else {
        *retry_at = None;
        *retry_delay = SAVE_RETRY_MIN;
    }
}

/// Saves the records and sessions of `changes`; acknowledged parts leave the book's pending
/// set, failed parts stay there for the next retry.
async fn save<S: ClientRepo>(ctx: &Context, repo: &S, changes: &Changes) -> bool {
    let mut ok = true;
    if !changes.records.is_empty() {
        match repo.save_clients(changes.records.clone()).await {
            Ok(()) => ctx.clients().acknowledge_records(&changes.records),
            Err(err) => {
                warn!(%err, "cannot save the clients; will retry");
                ctx.clients()
                    .requeue_part(changes.seq, &changes.records, &[]);
                ok = false;
            }
        }
    }
    if !changes.sessions.is_empty() {
        match repo.save_sessions(changes.sessions.clone()).await {
            Ok(()) => ctx.clients().acknowledge_sessions(&changes.sessions),
            Err(err) => {
                warn!(%err, "cannot save the clients' sessions; will retry");
                ctx.clients()
                    .requeue_part(changes.seq, &[], &changes.sessions);
                ok = false;
            }
        }
    }
    ok
}

#[cfg(test)]
mod tests {
    use std::{sync::Arc, time::Duration};

    use uniwrt_clients::Changes;
    use uniwrt_core::{Clock as _, MacAddr, ManualClock, NodeId, Timestamp};
    use uniwrt_model::client::{ClientMedium, ClientRecord, ClientSession, ClientWifi};
    use uniwrt_store::{ClientRepo, Store};

    use super::{ClientRecorder, RecorderConfig};
    use crate::{Engine, EngineConfig, testing::SharedLink};

    #[tokio::test(start_paused = true)]
    async fn the_book_is_restored_saved_and_pruned() {
        let dir = tempfile::tempdir().unwrap();
        let clock = ManualClock::new(Timestamp::from_unix_secs(1_800_000_000));
        let store = Store::open(dir.path().join("test.db"), Arc::new(clock.clone()))
            .await
            .unwrap();
        let mac = "f0:18:98:00:00:01".parse().unwrap();
        let old = "f0:18:98:00:00:02".parse().unwrap();
        let record = |mac, last_seen| ClientRecord {
            mac,
            alias: None,
            hostname: None,
            first_seen: Timestamp::from_unix_secs(1_000),
            last_seen,
            blocked: None,
            wifi: ClientWifi::default(),
        };
        store
            .save_clients(vec![
                record(mac, clock.now()),
                record(old, Timestamp::from_unix_secs(1_000)),
            ])
            .await
            .unwrap();
        let open = ClientSession {
            mac,
            node: Some(NodeId::new(1)),
            port: Some("phy1-ap0".to_owned()),
            medium: ClientMedium::Wifi,
            band: None,
            ssid: None,
            start: Timestamp::from_unix_secs(1_500),
            end: None,
            ended_by: None,
        };
        store.save_sessions(vec![open.clone()]).await.unwrap();

        let engine: Engine<SharedLink> =
            Engine::new(EngineConfig::default(), Arc::new(clock.clone()));
        let recorder =
            ClientRecorder::start(&engine, store.clone(), RecorderConfig::default()).await;
        // The first prune forgets the client gone for decades.
        tokio::time::sleep(Duration::from_millis(10)).await;
        let clients = engine.clients();
        assert_eq!(clients.len(), 1);
        assert_eq!(clients[0].connection.as_ref().unwrap().since, open.start);

        assert!(
            engine
                .rename_client(mac, Some("Phone".to_owned()))
                .is_some()
        );
        recorder.stop().await;
        // Stopping saved the open session again; nothing ended it.
        assert_eq!(store.latest_sessions().await.unwrap(), [open]);
        assert_eq!(store.clients().await.unwrap().len(), 1);
    }

    #[derive(Clone)]
    struct FlakyClients {
        store: Store,
        fail: Arc<std::sync::atomic::AtomicBool>,
        calls: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl ClientRepo for FlakyClients {
        async fn clients(&self) -> uniwrt_store::Result<Vec<ClientRecord>> {
            self.store.clients().await
        }

        async fn save_clients(&self, records: Vec<ClientRecord>) -> uniwrt_store::Result<()> {
            self.calls
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if self.fail.load(std::sync::atomic::Ordering::Relaxed) {
                return Err(uniwrt_store::Error::VaultLocked);
            }
            self.store.save_clients(records).await
        }

        async fn save_choices(&self, record: ClientRecord) -> uniwrt_store::Result<()> {
            self.store.save_choices(record).await
        }

        async fn save_client_alias(&self, record: ClientRecord) -> uniwrt_store::Result<()> {
            self.store.save_client_alias(record).await
        }

        async fn save_client_block(&self, record: ClientRecord) -> uniwrt_store::Result<()> {
            self.store.save_client_block(record).await
        }

        async fn restore_client_alias(
            &self,
            mac: uniwrt_core::MacAddr,
            expected: Option<&str>,
            alias: Option<String>,
        ) -> uniwrt_store::Result<bool> {
            self.store.restore_client_alias(mac, expected, alias).await
        }

        async fn restore_client_block(
            &self,
            mac: uniwrt_core::MacAddr,
            expected: Option<Timestamp>,
            blocked: Option<Timestamp>,
        ) -> uniwrt_store::Result<bool> {
            self.store
                .restore_client_block(mac, expected, blocked)
                .await
        }

        async fn save_sessions(&self, sessions: Vec<ClientSession>) -> uniwrt_store::Result<()> {
            if self.fail.load(std::sync::atomic::Ordering::Relaxed) {
                return Err(uniwrt_store::Error::VaultLocked);
            }
            self.store.save_sessions(sessions).await
        }

        async fn client_sessions(
            &self,
            mac: uniwrt_core::MacAddr,
            since: Timestamp,
        ) -> uniwrt_store::Result<Vec<ClientSession>> {
            self.store.client_sessions(mac, since).await
        }

        async fn latest_sessions(&self) -> uniwrt_store::Result<Vec<ClientSession>> {
            self.store.latest_sessions().await
        }

        async fn prune_clients(&self, before: Timestamp) -> uniwrt_store::Result<(usize, usize)> {
            self.store.prune_clients(before).await
        }
    }

    #[tokio::test]
    async fn failed_client_saves_are_retried_after_the_store_recovers() {
        use uniwrt_model::facts::StationCapability;

        let dir = tempfile::tempdir().unwrap();
        let clock = ManualClock::new(Timestamp::from_unix_secs(1_800_000_000));
        let store = Store::open(dir.path().join("test.db"), Arc::new(clock.clone()))
            .await
            .unwrap();
        let fail = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let repo = FlakyClients {
            store: store.clone(),
            fail: Arc::clone(&fail),
            calls: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        };
        let engine: Engine<SharedLink> =
            Engine::new(EngineConfig::default(), Arc::new(clock.clone()));
        let recorder = ClientRecorder::start(&engine, repo, RecorderConfig::default()).await;
        let mac = "f0:18:98:00:00:09".parse().unwrap();
        let record = ClientRecord {
            mac,
            alias: None,
            hostname: None,
            first_seen: clock.now(),
            last_seen: clock.now(),
            blocked: None,
            wifi: ClientWifi::default(),
        };
        let open = ClientSession {
            mac,
            node: Some(NodeId::new(1)),
            port: Some("phy1-ap0".to_owned()),
            medium: ClientMedium::Wifi,
            band: None,
            ssid: None,
            start: clock.now(),
            end: None,
            ended_by: None,
        };
        let _ = engine
            .context()
            .clients()
            .restore(vec![record], vec![open.clone()]);
        let learned = engine
            .context()
            .clients()
            .learn(mac, StationCapability::FastTransition)
            .unwrap();
        engine.context().publish_clients(learned);
        let unsaved = engine.context().clients().unsaved();
        assert_ne!(unsaved.sessions.len(), 0);
        engine.context().publish_clients(unsaved);
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(
            store.clients().await.unwrap().is_empty(),
            "the failed record save did not reach the store yet"
        );
        assert!(
            store.latest_sessions().await.unwrap().is_empty(),
            "the failed session save did not reach the store yet"
        );
        fail.store(false, std::sync::atomic::Ordering::Relaxed);
        let wait = async {
            loop {
                let clients = store.clients().await.unwrap();
                let sessions = store.latest_sessions().await.unwrap();
                if clients.len() == 1 && sessions == [open.clone()] {
                    return clients;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        let clients = tokio::time::timeout(Duration::from_secs(3), wait)
            .await
            .expect("the pending client record and session were saved after recovery");
        assert!(
            clients[0]
                .wifi
                .capabilities
                .contains(&StationCapability::FastTransition)
        );
        recorder.stop().await;
    }

    #[tokio::test]
    async fn a_later_successful_save_does_not_strand_an_earlier_failed_clients_save() {
        let dir = tempfile::tempdir().unwrap();
        let clock = ManualClock::new(Timestamp::from_unix_secs(1_800_000_000));
        let store = Store::open(dir.path().join("test.db"), Arc::new(clock.clone()))
            .await
            .unwrap();
        let fail = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let repo = FlakyClients {
            store: store.clone(),
            fail: Arc::clone(&fail),
            calls: Arc::clone(&calls),
        };
        let engine: Engine<SharedLink> =
            Engine::new(EngineConfig::default(), Arc::new(clock.clone()));
        let recorder = ClientRecorder::start(&engine, repo, RecorderConfig::default()).await;
        let a_mac: MacAddr = "f0:18:98:00:00:11".parse().unwrap();
        let b_mac: MacAddr = "f0:18:98:00:00:12".parse().unwrap();
        let record = |mac| ClientRecord {
            mac,
            alias: None,
            hostname: None,
            first_seen: clock.now(),
            last_seen: clock.now(),
            blocked: None,
            wifi: ClientWifi::default(),
        };
        let session = ClientSession {
            mac: a_mac,
            node: Some(NodeId::new(1)),
            port: Some("phy1-ap0".to_owned()),
            medium: ClientMedium::Wifi,
            band: None,
            ssid: None,
            start: clock.now(),
            end: None,
            ended_by: None,
        };
        // A's record and session fail; both stay pending in the book with a retry armed.
        engine.context().publish_clients(Changes {
            records: vec![record(a_mac)],
            sessions: vec![session.clone()],
            ..Changes::default()
        });
        let wait = async {
            while calls.load(std::sync::atomic::Ordering::Relaxed) == 0 {
                tokio::time::sleep(std::time::Duration::from_millis(2)).await;
            }
        };
        tokio::time::timeout(std::time::Duration::from_secs(2), wait)
            .await
            .expect("A's save was attempted");
        assert!(engine.context().clients().has_pending());
        // B succeeds before A's retry timer fires; A's retry must still be scheduled.
        fail.store(false, std::sync::atomic::Ordering::Relaxed);
        engine.context().publish_clients(Changes {
            records: vec![record(b_mac)],
            ..Changes::default()
        });
        let wait = async {
            loop {
                let clients = store.clients().await.unwrap();
                if clients.iter().any(|client| client.mac == b_mac) {
                    return;
                }
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        };
        tokio::time::timeout(std::time::Duration::from_secs(2), wait)
            .await
            .expect("B was saved successfully");
        // An empty change set must not clear the pending retry either.
        engine.context().publish(crate::Event::Clients {
            changes: Arc::new(Changes::default()),
        });
        let wait = async {
            loop {
                let clients = store.clients().await.unwrap();
                let sessions = store.latest_sessions().await.unwrap();
                if clients.len() == 2 && sessions == [session.clone()] {
                    return;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        };
        tokio::time::timeout(std::time::Duration::from_secs(3), wait)
            .await
            .expect("the pending client record and session were retried after B succeeded");
        recorder.stop().await;
    }
}
