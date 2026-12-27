//! Recording metrics (`uniwrt_metrics`; features/observability.md, Metrics): a sampler fed by
//! the bus (facts, topology builds, clients' samples) whose closed windows are written every
//! [`MetricsConfig::flush_every`], and the store's upkeep beside it: rollups every
//! [`MetricsConfig::roll_up_every`], retention every [`MetricsConfig::prune_every`].

use std::{
    collections::HashSet,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use tokio::{
    sync::{
        broadcast::{self, error::RecvError},
        mpsc, oneshot,
    },
    task::JoinHandle,
};
use tracing::warn;
use uniwrt_metrics::{Retention, Sampler};
use uniwrt_model::metric::Sample;
use uniwrt_node::{NodeLink, proto::ops::Set};
use uniwrt_store::{MetricsPrune, MetricsRepo};

use crate::{ClockGuard, Engine, Event, engine::Context};

#[derive(Debug, Clone, Copy)]
pub struct MetricsConfig {
    pub retention: Retention,
    pub flush_every: Duration,
    pub roll_up_every: Duration,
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
            // Often enough that each run deletes little, so the writer is never held long.
            prune_every: Duration::from_mins(15),
            clock_guard: ClockGuard::default(),
        }
    }
}

/// How long after a minute ends its rollup waits for the windows still on their way: a
/// window is written at most a flush and the sampler's grace after it ends.
const ROLL_UP_LAG: Duration = Duration::from_secs(40);
/// The most rollup calls in one round; a longer catch-up goes on next round.
const ROLL_UPS_PER_ROUND: usize = 48;
/// Write batches waiting for the store writer; more are dropped (and logged).
const QUEUED_WRITES: usize = 8;
/// The most bounded metric prunes in one round (64 × 10,000 raw points covers a 15-minute
/// steady state at 1,000 clients); a longer catch-up goes on next round.
const PRUNE_BATCHES_PER_ROUND: usize = 64;

/// Records the engine's metrics until stopped.
#[derive(Debug)]
pub struct MetricsRecorder {
    stop: oneshot::Sender<()>,
    tasks: [JoinHandle<()>; 3],
    store_failures: Arc<AtomicU64>,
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
        let store_failures = Arc::new(AtomicU64::new(0));
        let writer = tokio::spawn(write(
            Arc::clone(&ctx),
            repo.clone(),
            queued,
            Arc::clone(&store_failures),
        ));
        let sampling = tokio::spawn(sample(
            Arc::clone(&ctx),
            bus,
            config,
            stopped,
            stop_upkeep,
            batches,
        ));
        let upkeep = tokio::spawn(upkeep(ctx, repo, config, upkeep_stopped));
        Self {
            stop,
            tasks: [sampling, writer, upkeep],
            store_failures,
        }
    }

    /// How many metric write batches the store refused so far.
    pub fn store_failures(&self) -> u64 {
        self.store_failures.load(Ordering::Relaxed)
    }

    /// Writes every open window, and stops.
    pub async fn stop(self) {
        let _ = self.stop.send(());
        for task in self.tasks {
            let _ = task.await;
        }
    }
}

async fn sample(
    ctx: Arc<Context>,
    mut bus: broadcast::Receiver<Event>,
    config: MetricsConfig,
    mut stopped: oneshot::Receiver<()>,
    stop_upkeep: oneshot::Sender<()>,
    batches: mpsc::Sender<Arc<[Sample]>>,
) {
    let mut sampler = Sampler::new();
    let mut flush = tokio::time::interval(config.flush_every);
    flush.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            event = bus.recv() => match event {
                Ok(event) => feed(&mut sampler, &event),
                Err(RecvError::Lagged(skipped)) => resync(&ctx, &mut sampler, skipped),
                Err(RecvError::Closed) => break,
            },
            _ = flush.tick() => enqueue(&batches, &mut sampler, ctx.clock.now()),
            _ = &mut stopped => {
                while let Ok(event) = bus.try_recv() {
                    feed(&mut sampler, &event);
                }
                break;
            }
        }
    }
    // Every window, the open ones too: a restart within one replaces it with what follows.
    let end = ctx.clock.now().saturating_add(Duration::from_mins(1));
    let closed = sampler.drain(end);
    if !closed.is_empty() {
        let windows: Arc<[Sample]> = closed.into();
        let _ = batches.send(windows).await;
    }
    let _ = stop_upkeep.send(());
}

/// Drops windows that are closed without holding up the bus: the writer task stores and
/// announces them in order.
fn enqueue(
    batches: &mpsc::Sender<Arc<[Sample]>>,
    sampler: &mut Sampler,
    now: uniwrt_core::Timestamp,
) {
    let closed = sampler.drain(now);
    if closed.is_empty() {
        return;
    }
    let windows: Arc<[Sample]> = closed.into();
    match batches.try_send(windows) {
        Ok(()) => {}
        Err(mpsc::error::TrySendError::Full(_)) => {
            warn!("the metrics writer is behind: a batch of windows was dropped");
        }
        Err(mpsc::error::TrySendError::Closed(_)) => {
            warn!("the metrics writer stopped: a batch of windows was dropped");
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
/// accepted.
async fn write<S: MetricsRepo>(
    ctx: Arc<Context>,
    repo: S,
    mut queued: mpsc::Receiver<Arc<[Sample]>>,
    failures: Arc<AtomicU64>,
) {
    while let Some(windows) = queued.recv().await {
        match repo.record_metrics(windows.to_vec()).await {
            Ok(()) => ctx.publish(Event::Sampled { samples: windows }),
            Err(err) => {
                let failures = failures.fetch_add(1, Ordering::Relaxed) + 1;
                warn!(
                    %err,
                    failures,
                    "cannot record the metrics; the batch was not announced"
                );
            }
        }
    }
}

async fn upkeep<S: MetricsRepo>(
    ctx: Arc<Context>,
    repo: S,
    config: MetricsConfig,
    mut stopped: oneshot::Receiver<()>,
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
                let until = now.saturating_sub(ROLL_UP_LAG);
                let earliest = now.saturating_sub(retention.raw);
                for _ in 0..ROLL_UPS_PER_ROUND {
                    match repo.roll_up_metrics(until, earliest).await {
                        Ok(true) => {}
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
                for _ in 0..PRUNE_BATCHES_PER_ROUND {
                    match repo.prune_metrics(before).await {
                        Ok(0) => break,
                        Ok(_) => {}
                        Err(err) => {
                            warn!(%err, "cannot prune the metrics");
                            break;
                        }
                    }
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
        metric::{Entity, Metric, Resolution},
    };
    use uniwrt_node::proto::ops::Set;
    use uniwrt_store::{MetricsRepo as _, Store};

    use super::{MetricsConfig, MetricsRecorder};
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
}
