//! Recording metrics (`uniwrt_metrics`; features/observability.md, Metrics): a sampler fed by
//! the bus (facts, topology builds, clients' samples) whose closed windows are written every
//! [`MetricsConfig::flush_every`], and the store's upkeep beside it: rollups every
//! [`MetricsConfig::roll_up_every`], retention every [`MetricsConfig::prune_every`].

use std::{
    any::Any,
    collections::{HashSet, VecDeque},
    future::Future,
    panic::{self, AssertUnwindSafe},
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    task::{Context as TaskContext, Poll},
    time::Duration,
};

use tokio::sync::{
    broadcast::{self, error::RecvError},
    mpsc, oneshot,
};
use tracing::{error, warn};
use uniwrt_metrics::{Retention, Sampler};
use uniwrt_model::metric::Sample;
use uniwrt_node::{NodeLink, proto::ops::Set};
use uniwrt_store::{MetricsPrune, MetricsRepo};

use crate::task::AbortTask;
use crate::{ClockGuard, Engine, Event, engine::Context};

#[derive(Debug, Clone, Copy)]
pub struct MetricsConfig {
    pub retention: Retention,
    pub flush_every: Duration,
    pub roll_up_every: Duration,
    /// How long one rollup tick may spend catching up before leaving the rest for the next.
    pub roll_up_budget: Duration,
    pub prune_every: Duration,
    /// Pruning is skipped while the controller's clock is outside this window.
    pub clock_guard: ClockGuard,
}

impl Default for MetricsConfig {
    fn default() -> Self {
        Self {
            retention: Retention::default(),
            flush_every: uniwrt_metrics::WINDOW,
            roll_up_every: Duration::from_mins(1),
            roll_up_budget: Duration::from_secs(2),
            // Often enough that each run deletes little, so the writer is never held long.
            prune_every: Duration::from_mins(15),
            clock_guard: ClockGuard::default(),
        }
    }
}

/// How long after a minute ends its rollup waits for the windows still on their way: a
/// window is written at most a flush and the sampler's grace after it ends.
const ROLL_UP_LAG: Duration = Duration::from_secs(40);
/// The most rollup calls in one round; the time budget usually ends the catch-up first.
const ROLL_UPS_PER_ROUND: usize = 48;
/// Write batches waiting for the store writer; the sampler keeps a bounded overflow backlog and
/// counts any batch it has to drop.
const QUEUED_WRITES: usize = 8;
/// The most batches the sampler keeps while the writer is behind or retrying.
const MAX_PENDING_BATCHES: usize = 64;
/// How often pending batches are handed to the writer once it has room again.
const RETRY_QUEUE_EVERY: Duration = Duration::from_millis(100);
/// The most attempts to store one batch before giving up and counting it as dropped.
const WRITE_ATTEMPTS: u32 = 3;
/// The first delay between store attempts, doubled for each further attempt.
const WRITE_RETRY_DELAY: Duration = Duration::from_millis(250);
/// How long one prune round may spend deleting before leaving the rest for the next round.
const PRUNE_BUDGET: Duration = Duration::from_secs(2);

/// Records the engine's metrics until stopped.
#[derive(Debug)]
pub struct MetricsRecorder {
    stop: oneshot::Sender<()>,
    tasks: [AbortTask; 3],
    stopping: Arc<AtomicBool>,
    degraded: Arc<AtomicBool>,
    store_failures: Arc<AtomicU64>,
    dropped_batches: Arc<AtomicU64>,
    prune_backlog: Arc<AtomicBool>,
}

impl MetricsRecorder {
    pub fn spawn<L: NodeLink, S: MetricsRepo + Clone + 'static>(
        engine: &Engine<L>,
        repo: S,
        config: MetricsConfig,
    ) -> Self {
        let ctx = Arc::clone(engine.context());
        let bus = engine.subscribe();
        let (stop, stopped) = oneshot::channel();
        let (stop_upkeep, upkeep_stopped) = oneshot::channel();
        let (batches, queued) = mpsc::channel(QUEUED_WRITES);
        let stopping = Arc::new(AtomicBool::new(false));
        let degraded = Arc::new(AtomicBool::new(false));
        let store_failures = Arc::new(AtomicU64::new(0));
        let dropped_batches = Arc::new(AtomicU64::new(0));
        let prune_backlog = Arc::new(AtomicBool::new(false));
        let writer = tokio::spawn(observe(
            "writer",
            Arc::clone(&stopping),
            Arc::clone(&degraded),
            write(
                Arc::clone(&ctx),
                repo.clone(),
                queued,
                Arc::clone(&store_failures),
                Arc::clone(&dropped_batches),
            ),
        ));
        let sampling = tokio::spawn(observe(
            "sampler",
            Arc::clone(&stopping),
            Arc::clone(&degraded),
            sample(
                Arc::clone(&ctx),
                bus,
                config,
                stopped,
                stop_upkeep,
                batches,
                Arc::clone(&dropped_batches),
            ),
        ));
        let upkeep = tokio::spawn(observe(
            "upkeep",
            Arc::clone(&stopping),
            Arc::clone(&degraded),
            upkeep(
                ctx,
                repo,
                config,
                upkeep_stopped,
                Arc::clone(&prune_backlog),
            ),
        ));
        Self {
            stop,
            tasks: [sampling.into(), writer.into(), upkeep.into()],
            stopping,
            degraded,
            store_failures,
            dropped_batches,
            prune_backlog,
        }
    }

    /// How many metric write batches the store refused so far.
    pub fn store_failures(&self) -> u64 {
        self.store_failures.load(Ordering::Relaxed)
    }

    /// How many metric write batches were dropped (store retries exhausted or the bounded
    /// sampler backlog overflowed) so far.
    pub fn dropped_batches(&self) -> u64 {
        self.dropped_batches.load(Ordering::Relaxed)
    }

    /// Whether the latest prune round hit its time budget with deletion work left for the next
    /// round.
    pub fn prune_backlog(&self) -> bool {
        self.prune_backlog.load(Ordering::Relaxed)
    }

    /// Whether any of the recorder's tasks panicked or stopped before it was asked to.
    pub fn degraded(&self) -> bool {
        self.degraded.load(Ordering::Relaxed)
    }

    /// A probe that follows whether the recorder degraded, for readiness reporting.
    pub fn degraded_probe(&self) -> impl Fn() -> bool + Send + Sync + 'static {
        let degraded = Arc::clone(&self.degraded);
        move || degraded.load(Ordering::Relaxed)
    }

    /// Writes every open window, and stops.
    pub async fn stop(self) {
        self.stopping.store(true, Ordering::Relaxed);
        let _ = self.stop.send(());
        for task in self.tasks {
            if let Err(err) = task.await {
                self.degraded.store(true, Ordering::Relaxed);
                error!(%err, "a metrics task failed during stop");
            }
        }
    }
}

/// Supervises one spawned task: a panic is caught and logged, and an exit before
/// [`MetricsRecorder::stop`] marks the recorder degraded, so a dead task cannot go unnoticed.
async fn observe<F>(
    name: &'static str,
    stopping: Arc<AtomicBool>,
    degraded: Arc<AtomicBool>,
    future: F,
) where
    F: Future<Output = ()>,
{
    if let Err(panic) = CatchUnwind(Box::pin(future)).await {
        degraded.store(true, Ordering::Relaxed);
        error!(
            task = name,
            panic = panic_message(panic.as_ref()),
            "a metrics task panicked"
        );
    } else if !stopping.load(Ordering::Relaxed) {
        degraded.store(true, Ordering::Relaxed);
        error!(task = name, "a metrics task stopped unexpectedly");
    }
}

/// A future that ends with its panic, if it panics.
struct CatchUnwind<F>(Pin<Box<F>>);

impl<F: Future<Output = ()>> Future for CatchUnwind<F> {
    type Output = Result<(), Box<dyn Any + Send>>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<Self::Output> {
        let inner = self.0.as_mut();
        match panic::catch_unwind(AssertUnwindSafe(|| inner.poll(cx))) {
            Ok(Poll::Pending) => Poll::Pending,
            Ok(Poll::Ready(())) => Poll::Ready(Ok(())),
            Err(panic) => Poll::Ready(Err(panic)),
        }
    }
}

fn panic_message(panic: &(dyn Any + Send)) -> &str {
    panic
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| panic.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("(no message)")
}

async fn sample(
    ctx: Arc<Context>,
    mut bus: broadcast::Receiver<Event>,
    config: MetricsConfig,
    mut stopped: oneshot::Receiver<()>,
    stop_upkeep: oneshot::Sender<()>,
    batches: mpsc::Sender<Arc<[Sample]>>,
    dropped: Arc<AtomicU64>,
) {
    let mut sampler = Sampler::new();
    let mut flush = tokio::time::interval(config.flush_every);
    flush.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut retry = tokio::time::interval(RETRY_QUEUE_EVERY);
    retry.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut pending: VecDeque<Arc<[Sample]>> = VecDeque::new();
    loop {
        tokio::select! {
            event = bus.recv() => match event {
                Ok(event) => feed(&mut sampler, &event),
                Err(RecvError::Lagged(skipped)) => resync(&ctx, &mut sampler, skipped),
                Err(RecvError::Closed) => break,
            },
            _ = flush.tick() => {
                enqueue(&mut pending, &mut sampler, ctx.clock.now(), &dropped);
                drain_pending(&batches, &mut pending, &dropped);
            }
            _ = retry.tick(), if !pending.is_empty() => {
                drain_pending(&batches, &mut pending, &dropped);
            }
            _ = &mut stopped => {
                while let Ok(event) = bus.try_recv() {
                    feed(&mut sampler, &event);
                }
                break;
            }
        }
    }
    // Every window, the open ones too: a restart within one replaces it with what follows.
    enqueue(
        &mut pending,
        &mut sampler,
        ctx.clock.now().saturating_add(Duration::from_mins(1)),
        &dropped,
    );
    while let Some(windows) = pending.pop_front() {
        if batches.send(windows).await.is_err() {
            let remaining = pending.len() as u64 + 1;
            dropped.fetch_add(remaining, Ordering::Relaxed);
            warn!("the metrics writer stopped: pending window batches were dropped");
            break;
        }
    }
    let _ = stop_upkeep.send(());
}

/// Takes the windows closed now into the bounded sampler backlog; returns without holding up
/// the bus when the writer is behind.
fn enqueue(
    pending: &mut VecDeque<Arc<[Sample]>>,
    sampler: &mut Sampler,
    now: uniwrt_core::Timestamp,
    dropped: &AtomicU64,
) {
    let closed = sampler.drain(now);
    if closed.is_empty() {
        return;
    }
    pending.push_back(closed.into());
    while pending.len() > MAX_PENDING_BATCHES {
        pending.pop_front();
        let count = dropped.fetch_add(1, Ordering::Relaxed) + 1;
        warn!(
            dropped_batches = count,
            "the metrics writer is behind: a batch of windows was dropped"
        );
    }
}

/// Hands as many pending batches to the writer as its queue takes without waiting; the rest
/// stay for the next retry tick.
fn drain_pending(
    batches: &mpsc::Sender<Arc<[Sample]>>,
    pending: &mut VecDeque<Arc<[Sample]>>,
    dropped: &AtomicU64,
) {
    while let Some(windows) = pending.front() {
        match batches.try_send(Arc::clone(windows)) {
            Ok(()) => {
                pending.pop_front();
            }
            Err(mpsc::error::TrySendError::Full(_)) => break,
            Err(mpsc::error::TrySendError::Closed(_)) => {
                let count = pending.len() as u64;
                pending.clear();
                dropped.fetch_add(count, Ordering::Relaxed);
                warn!("the metrics writer stopped: pending window batches were dropped");
                break;
            }
        }
    }
}

/// Refills what the bus dropped while this task was behind: the nodes' current facts and the
/// topology.
fn resync(ctx: &Context, sampler: &mut Sampler, skipped: u64) {
    warn!(
        skipped,
        "the metrics sampler fell behind the bus; resynchronizing"
    );
    let views = ctx.live.all();
    let live: HashSet<_> = views.iter().map(|(node, _)| *node).collect();
    sampler.retain_nodes(|node| live.contains(&node));
    for (node, view) in views {
        if let Some(facts) = view.facts {
            sampler.facts(node, &facts, true);
        }
    }
    sampler.topology(&ctx.topology.current());
}

fn feed(sampler: &mut Sampler, event: &Event) {
    match event {
        Event::Facts {
            node,
            facts,
            changed,
        } => {
            sampler.facts(*node, facts, changed.contains(&Set::Devices));
        }
        Event::Topology { topology } => sampler.topology(topology),
        Event::Clients { changes } => sampler.clients(&changes.samples),
        Event::Removed { node } => sampler.forget(*node),
        Event::Status { .. }
        | Event::Node { .. }
        | Event::Roam { .. }
        | Event::Log { .. }
        | Event::Logged { .. }
        | Event::Recorded { .. }
        | Event::Sampled { .. }
        | Event::Alerts { .. }
        | Event::Rf { .. }
        | Event::Drift { .. }
        | Event::Noted { .. } => {}
    }
}

/// Stores the closed windows in order; announces ([`Event::Sampled`]) only what the store
/// accepted. A failed batch is retried a few times with backoff, then counted and dropped.
async fn write<S: MetricsRepo>(
    ctx: Arc<Context>,
    repo: S,
    mut queued: mpsc::Receiver<Arc<[Sample]>>,
    failures: Arc<AtomicU64>,
    dropped: Arc<AtomicU64>,
) {
    while let Some(windows) = queued.recv().await {
        let mut attempt = 1;
        loop {
            match repo.record_metrics(windows.to_vec()).await {
                Ok(()) => {
                    ctx.publish(Event::Sampled { samples: windows });
                    break;
                }
                Err(err) => {
                    let count = failures.fetch_add(1, Ordering::Relaxed) + 1;
                    if attempt >= WRITE_ATTEMPTS {
                        let batches = dropped.fetch_add(1, Ordering::Relaxed) + 1;
                        warn!(
                            %err,
                            failures = count,
                            dropped_batches = batches,
                            "cannot record the metrics; the batch was dropped after retries"
                        );
                        break;
                    }
                    warn!(%err, failures = count, attempt, "cannot record the metrics; retrying");
                    tokio::time::sleep(WRITE_RETRY_DELAY * attempt).await;
                    attempt += 1;
                }
            }
        }
    }
}

async fn upkeep<S: MetricsRepo>(
    ctx: Arc<Context>,
    repo: S,
    config: MetricsConfig,
    mut stopped: oneshot::Receiver<()>,
    prune_backlog: Arc<AtomicBool>,
) {
    let mut roll_up = tokio::time::interval(config.roll_up_every);
    let mut prune = tokio::time::interval(config.prune_every);
    for timer in [&mut roll_up, &mut prune] {
        timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    }
    let retention = config.retention;
    loop {
        tokio::select! {
            _ = roll_up.tick() => {
                let now = ctx.clock.now();
                if !config.clock_guard.plausible(now) {
                    warn!(%now, "clock is implausible; skipping the metrics rollup");
                    continue;
                }
                let until = now.saturating_sub(ROLL_UP_LAG);
                let earliest = now.saturating_sub(retention.raw);
                let started = tokio::time::Instant::now();
                for _ in 0..ROLL_UPS_PER_ROUND {
                    match repo.roll_up_metrics(until, earliest).await {
                        Ok(true) => {
                            if started.elapsed() >= config.roll_up_budget {
                                warn!(
                                    "the metrics rollup used its time budget; the backlog continues next tick"
                                );
                                break;
                            }
                        }
                        Ok(false) => break,
                        Err(err) => {
                            warn!(%err, "cannot roll the metrics up");
                            break;
                        }
                    }
                }
            }
            _ = prune.tick() => {
                let now = ctx.clock.now();
                let client = retention.client();
                let Some(raw) = config.clock_guard.prune_before(now, retention.raw) else {
                    warn!(%now, "clock is implausible; skipping the metrics prune");
                    continue;
                };
                let Some(minute) = config.clock_guard.prune_before(now, retention.minute) else {
                    continue;
                };
                let Some(hour) = config.clock_guard.prune_before(now, retention.hour) else {
                    continue;
                };
                let Some(client_raw) = config.clock_guard.prune_before(now, client.raw) else {
                    continue;
                };
                let Some(client_minute) = config.clock_guard.prune_before(now, client.minute) else {
                    continue;
                };
                let Some(client_hour) = config.clock_guard.prune_before(now, client.hour) else {
                    continue;
                };
                let before = MetricsPrune {
                    raw,
                    minute,
                    hour,
                    client_raw,
                    client_minute,
                    client_hour,
                };
                let started = tokio::time::Instant::now();
                let mut pruned = 0usize;
                let mut backlog = false;
                loop {
                    match repo.prune_metrics(before).await {
                        Ok(0) => break,
                        Ok(deleted) => {
                            pruned = pruned.saturating_add(deleted);
                            if started.elapsed() >= PRUNE_BUDGET {
                                backlog = true;
                                break;
                            }
                        }
                        Err(err) => {
                            warn!(%err, "cannot prune the metrics");
                            break;
                        }
                    }
                }
                prune_backlog.store(backlog, Ordering::Relaxed);
                if backlog {
                    warn!(
                        pruned,
                        "the metrics prune used its time budget; the backlog continues next round"
                    );
                }
            }
            _ = &mut stopped => return,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{sync::Arc, time::Duration};

    use uniwrt_core::{Clock as _, ManualClock, NodeId, Timestamp};
    use uniwrt_model::{
        facts::NodeFacts,
        metric::{Entity, Metric, Resolution, Sample},
    };
    use uniwrt_node::proto::ops::Set;
    use uniwrt_store::{MetricsPrune, MetricsRepo as _, Store};

    use super::{MetricsConfig, MetricsRecorder, drain_pending};
    use crate::{Engine, EngineConfig, Event, testing::SharedLink};

    /// Real time with short intervals: the store's writer is a thread, so tokio's paused clock
    /// would run ahead of it. Windows follow the manual clock.
    #[tokio::test]
    async fn facts_become_windows_then_rollups() {
        let dir = tempfile::tempdir().unwrap();
        let start = Timestamp::from_unix_secs(1_800_000_000);
        let clock = ManualClock::new(start);
        let store = Store::open(dir.path().join("test.db"), Arc::new(clock.clone()))
            .await
            .unwrap();
        let engine: Engine<SharedLink> =
            Engine::new(EngineConfig::default(), Arc::new(clock.clone()));
        let config = MetricsConfig {
            flush_every: Duration::from_millis(10),
            roll_up_every: Duration::from_millis(10),
            ..MetricsConfig::default()
        };
        let recorder = MetricsRecorder::spawn(&engine, store.clone(), config);
        let mut facts: NodeFacts =
            serde_json::from_str(include_str!("../../model/fixtures/facts/gateway.json")).unwrap();
        let node = NodeId::new(1);
        let entity = Entity::Node(node);
        // Sampling and upkeep are separate tasks on real time, while the test moves the clock
        // in big steps: before the clock moves on, wait for the windows that closed to be
        // stored, so a rollup (40 s behind the clock) never runs ahead of their flush.
        let stored = |windows: usize| {
            let (store, clock) = (store.clone(), clock.clone());
            let entity = entity.clone();
            async move {
                let wait = async {
                    while store
                        .metric_points(&entity, Metric::Cpu, Resolution::Raw, start, clock.now())
                        .await
                        .unwrap()
                        .len()
                        < windows
                    {
                        tokio::time::sleep(Duration::from_millis(2)).await;
                    }
                };
                tokio::time::timeout(Duration::from_secs(10), wait)
                    .await
                    .unwrap();
            }
        };
        // Facts every 5 s for three minutes, CPU climbing 1 point each time.
        for i in 0..36_u8 {
            facts.collected_at = clock.now();
            facts.system.cpu_percent = Some(f32::from(i));
            engine.context().publish(Event::Facts {
                node,
                facts: Arc::new(facts.clone()),
                changed: vec![Set::System, Set::Devices],
            });
            tokio::time::sleep(Duration::from_millis(1)).await;
            clock.advance(Duration::from_secs(5));
            // Window j (15 s) closes 5 s after it ends.
            let elapsed = 5 * (u64::from(i) + 1);
            stored(usize::try_from(elapsed.saturating_sub(5) / 15).unwrap()).await;
        }
        // The last windows close; the last minute may not be rolled up yet (40 s behind).
        clock.advance(Duration::from_secs(10));
        stored(12).await;
        // Long enough for the three minutes to be rolled up.
        clock.advance(Duration::from_secs(60));
        let minutes = async {
            loop {
                let minutes = store
                    .metric_points(&entity, Metric::Cpu, Resolution::Minute, start, clock.now())
                    .await
                    .unwrap();
                if minutes.len() == 3 {
                    return minutes;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        let minutes = tokio::time::timeout(Duration::from_secs(10), minutes)
            .await
            .unwrap();
        // Three minutes rolled up, each with its envelope; the raw windows stay.
        assert_eq!(minutes[0].avg, 5.5);
        assert_eq!(minutes[1].avg, 17.5);
        assert_eq!(minutes[2].avg, 29.5);
        assert_eq!((minutes[1].min, minutes[1].max), (13.0, 22.0));
        let end = clock.now();
        let raw = store
            .metric_points(&entity, Metric::Cpu, Resolution::Raw, start, end)
            .await
            .unwrap();
        assert_eq!(raw.len(), 12);
        assert_eq!(raw[0].avg, 1.0);
        // Device rates were recorded too.
        let lan = Entity::Device {
            node,
            name: "br-lan".to_owned(),
        };
        let series = store.metric_series(Some(entity.clone())).await.unwrap();
        assert!(
            series
                .iter()
                .any(|(entity, metrics)| *entity == lan && metrics.contains(&Metric::RxBps))
        );
        assert!(!recorder.degraded());
        recorder.stop().await;
    }

    #[derive(Clone)]
    struct Flaky {
        store: Store,
        fail: Arc<std::sync::atomic::AtomicBool>,
    }

    impl uniwrt_store::MetricsRepo for Flaky {
        async fn record_metrics(
            &self,
            samples: Vec<uniwrt_model::metric::Sample>,
        ) -> uniwrt_store::Result<()> {
            if self.fail.load(std::sync::atomic::Ordering::Relaxed) {
                return Err(uniwrt_store::Error::VaultLocked);
            }
            self.store.record_metrics(samples).await
        }

        async fn metric_points(
            &self,
            entity: &Entity,
            metric: Metric,
            resolution: Resolution,
            from: Timestamp,
            to: Timestamp,
        ) -> uniwrt_store::Result<Vec<uniwrt_model::metric::Point>> {
            self.store
                .metric_points(entity, metric, resolution, from, to)
                .await
        }

        async fn metric_series(
            &self,
            under: Option<Entity>,
        ) -> uniwrt_store::Result<Vec<(Entity, Vec<Metric>)>> {
            self.store.metric_series(under).await
        }

        async fn roll_up_metrics(
            &self,
            until: Timestamp,
            earliest: Timestamp,
        ) -> uniwrt_store::Result<bool> {
            self.store.roll_up_metrics(until, earliest).await
        }

        async fn prune_metrics(
            &self,
            before: uniwrt_store::MetricsPrune,
        ) -> uniwrt_store::Result<usize> {
            self.store.prune_metrics(before).await
        }
    }

    #[tokio::test]
    async fn windows_are_announced_only_after_the_store_accepts_them() {
        let dir = tempfile::tempdir().unwrap();
        let start = Timestamp::from_unix_secs(1_800_000_000);
        let clock = ManualClock::new(start);
        let store = Store::open(dir.path().join("test.db"), Arc::new(clock.clone()))
            .await
            .unwrap();
        let engine: Engine<SharedLink> =
            Engine::new(EngineConfig::default(), Arc::new(clock.clone()));
        let mut bus = engine.subscribe();
        let fail = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let repo = Flaky {
            store: store.clone(),
            fail: Arc::clone(&fail),
        };
        let recorder = MetricsRecorder::spawn(
            &engine,
            repo,
            MetricsConfig {
                flush_every: Duration::from_millis(5),
                roll_up_every: Duration::from_millis(10),
                prune_every: Duration::from_millis(10),
                ..MetricsConfig::default()
            },
        );
        let node = NodeId::new(1);
        let mut facts: NodeFacts =
            serde_json::from_str(include_str!("../../model/fixtures/facts/gateway.json")).unwrap();
        facts.collected_at = clock.now();
        engine.context().publish(Event::Facts {
            node,
            facts: Arc::new(facts.clone()),
            changed: vec![Set::System],
        });
        clock.advance(Duration::from_secs(21));
        facts.collected_at = clock.now();
        engine.context().publish(Event::Facts {
            node,
            facts: Arc::new(facts.clone()),
            changed: vec![Set::System],
        });
        let wait = async {
            while recorder.store_failures() == 0 {
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(5), wait)
            .await
            .unwrap();
        while let Ok(event) = bus.try_recv() {
            assert!(
                !matches!(event, Event::Sampled { .. }),
                "a failed store must not announce samples"
            );
        }
        // Once the store works, the next window is stored and announced.
        fail.store(false, std::sync::atomic::Ordering::Relaxed);
        clock.advance(Duration::from_secs(21));
        facts.collected_at = clock.now();
        engine.context().publish(Event::Facts {
            node,
            facts: Arc::new(facts),
            changed: vec![Set::System],
        });
        let announced = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Ok(Event::Sampled { samples }) = bus.recv().await {
                    return samples;
                }
            }
        })
        .await
        .unwrap();
        assert!(!announced.is_empty());
        recorder.stop().await;
    }

    #[tokio::test]
    async fn pending_batches_are_retained_until_the_queue_has_room_or_counted_dropped() {
        use std::sync::atomic::{AtomicU64, Ordering};

        let (tx, mut rx) = tokio::sync::mpsc::channel::<Arc<[Sample]>>(1);
        let dropped = Arc::new(AtomicU64::new(0));
        let mut pending: std::collections::VecDeque<Arc<[Sample]>> =
            (0..3).map(|_| Arc::from(Vec::<Sample>::new())).collect();
        drain_pending(&tx, &mut pending, &dropped);
        assert_eq!(
            pending.len(),
            2,
            "the queue refused the rest instead of dropping them"
        );
        assert_eq!(dropped.load(Ordering::Relaxed), 0);
        rx.recv().await.expect("the first batch was queued");
        drain_pending(&tx, &mut pending, &dropped);
        assert_eq!(pending.len(), 1);
        drop(rx);
        drain_pending(&tx, &mut pending, &dropped);
        assert!(pending.is_empty());
        assert_eq!(
            dropped.load(Ordering::Relaxed),
            1,
            "a closed writer is counted"
        );
    }

    #[tokio::test]
    async fn a_panicking_or_early_stopping_task_marks_the_recorder_degraded() {
        use std::sync::atomic::{AtomicBool, Ordering};

        let stopping = Arc::new(AtomicBool::new(false));
        let degraded = Arc::new(AtomicBool::new(false));
        let task = tokio::spawn(super::observe(
            "test",
            Arc::clone(&stopping),
            Arc::clone(&degraded),
            async {
                panic!("boom");
            },
        ));
        task.await.unwrap();
        assert!(degraded.load(Ordering::Relaxed));
        assert!(!stopping.load(Ordering::Relaxed));

        // Ending because the recorder is stopping is expected.
        stopping.store(true, Ordering::Relaxed);
        degraded.store(false, Ordering::Relaxed);
        super::observe(
            "test",
            Arc::clone(&stopping),
            Arc::clone(&degraded),
            async {},
        )
        .await;
        assert!(!degraded.load(Ordering::Relaxed));

        // Ending before it is asked to is unexpected.
        stopping.store(false, Ordering::Relaxed);
        super::observe(
            "test",
            Arc::clone(&stopping),
            Arc::clone(&degraded),
            async {},
        )
        .await;
        assert!(degraded.load(Ordering::Relaxed));
    }

    #[tokio::test]
    async fn an_outage_longer_than_client_raw_retention_rolls_up_before_pruning() {
        let dir = tempfile::tempdir().unwrap();
        let start = Timestamp::from_unix_secs(1_800_000_000);
        let clock = ManualClock::new(start);
        let at = |secs: u64| start.saturating_add(Duration::from_secs(secs));
        let store = Store::open(dir.path().join("test.db"), Arc::new(clock.clone()))
            .await
            .unwrap();
        let client = Entity::Client("f0:18:98:00:00:01".parse().unwrap());
        let node = Entity::Node(NodeId::new(1));
        // Prior rollups reached 01:00; the next raw windows at 02:00 were never rolled up.
        store.roll_up_metrics(at(3_600), start).await.unwrap();
        store
            .record_metrics(vec![
                Sample {
                    entity: client.clone(),
                    metric: Metric::Signal,
                    at: at(7_200),
                    value: -50.0,
                },
                Sample {
                    entity: node.clone(),
                    metric: Metric::Cpu,
                    at: at(7_200),
                    value: 10.0,
                },
            ])
            .await
            .unwrap();
        // The controller was down for 24 h, longer than the 12 h client raw tier.
        clock.advance(Duration::from_hours(24));
        let retention = uniwrt_metrics::Retention::default();
        let now = clock.now();
        let before = MetricsPrune {
            raw: now.saturating_sub(retention.raw),
            minute: now.saturating_sub(retention.minute),
            hour: now.saturating_sub(retention.hour),
            client_raw: now.saturating_sub(retention.client().raw),
            client_minute: now.saturating_sub(retention.client().minute),
            client_hour: now.saturating_sub(retention.client().hour),
        };
        // A prune round that runs before any rollup must not delete the unrolled windows.
        assert_eq!(store.prune_metrics(before).await.unwrap(), 0);
        assert_eq!(
            store
                .metric_points(&client, Metric::Signal, Resolution::Raw, start, at(7_320))
                .await
                .unwrap()
                .len(),
            1
        );

        let engine: Engine<SharedLink> =
            Engine::new(EngineConfig::default(), Arc::new(clock.clone()));
        let recorder = MetricsRecorder::spawn(
            &engine,
            store.clone(),
            MetricsConfig {
                retention,
                flush_every: Duration::from_millis(10),
                roll_up_every: Duration::from_millis(10),
                prune_every: Duration::from_millis(10),
                ..MetricsConfig::default()
            },
        );
        // The rollup catches up and the client's minute survives even after its raw window,
        // now older than the 12 h tier, is pruned.
        let wait = async {
            loop {
                let minute = store
                    .metric_points(
                        &client,
                        Metric::Signal,
                        Resolution::Minute,
                        start,
                        at(7_320),
                    )
                    .await
                    .unwrap();
                let raw = store
                    .metric_points(&client, Metric::Signal, Resolution::Raw, start, at(7_320))
                    .await
                    .unwrap();
                if !minute.is_empty() && raw.is_empty() {
                    return (minute, raw);
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        let (minute, raw) = tokio::time::timeout(Duration::from_secs(10), wait)
            .await
            .unwrap();
        assert_eq!(raw, []);
        assert_eq!(minute.len(), 1);
        assert_eq!(minute[0].avg, -50.0);
        let node_minute = store
            .metric_points(&node, Metric::Cpu, Resolution::Minute, start, at(7_320))
            .await
            .unwrap();
        assert_eq!(node_minute.len(), 1);
        assert_eq!(node_minute[0].avg, 10.0);
        assert!(!recorder.degraded());
        recorder.stop().await;
    }

    #[derive(Clone)]
    struct SlowRollup {
        store: Store,
        calls: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl uniwrt_store::MetricsRepo for SlowRollup {
        async fn record_metrics(
            &self,
            samples: Vec<uniwrt_model::metric::Sample>,
        ) -> uniwrt_store::Result<()> {
            self.store.record_metrics(samples).await
        }

        async fn metric_points(
            &self,
            entity: &Entity,
            metric: Metric,
            resolution: Resolution,
            from: Timestamp,
            to: Timestamp,
        ) -> uniwrt_store::Result<Vec<uniwrt_model::metric::Point>> {
            self.store
                .metric_points(entity, metric, resolution, from, to)
                .await
        }

        async fn metric_series(
            &self,
            under: Option<Entity>,
        ) -> uniwrt_store::Result<Vec<(Entity, Vec<Metric>)>> {
            self.store.metric_series(under).await
        }

        async fn roll_up_metrics(
            &self,
            _until: Timestamp,
            _earliest: Timestamp,
        ) -> uniwrt_store::Result<bool> {
            self.calls
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            tokio::time::sleep(Duration::from_millis(40)).await;
            Ok(true)
        }

        async fn prune_metrics(
            &self,
            before: uniwrt_store::MetricsPrune,
        ) -> uniwrt_store::Result<usize> {
            self.store.prune_metrics(before).await
        }
    }

    #[tokio::test]
    async fn a_large_rollup_backlog_is_bounded_by_the_tick_time_budget() {
        let dir = tempfile::tempdir().unwrap();
        let clock = Arc::new(ManualClock::new(Timestamp::from_unix_secs(1_800_000_000)));
        let store = Store::open(dir.path().join("test.db"), clock.clone())
            .await
            .unwrap();
        let engine: Engine<SharedLink> = Engine::new(EngineConfig::default(), clock);
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let recorder = MetricsRecorder::spawn(
            &engine,
            SlowRollup {
                store,
                calls: Arc::clone(&calls),
            },
            MetricsConfig {
                flush_every: Duration::from_secs(3600),
                roll_up_every: Duration::from_secs(3600),
                roll_up_budget: Duration::from_millis(50),
                prune_every: Duration::from_secs(3600),
                ..MetricsConfig::default()
            },
        );
        // One catch-up tick: each call sleeps 40 ms and stops once the 50 ms budget is hit,
        // instead of running all 48 catch-up calls back-to-back on the writer.
        tokio::time::sleep(Duration::from_millis(150)).await;
        recorder.stop().await;
        let count = calls.load(std::sync::atomic::Ordering::Relaxed);
        assert!(
            (1..=3).contains(&count),
            "rollup calls were not budgeted: {count}"
        );
    }
}
