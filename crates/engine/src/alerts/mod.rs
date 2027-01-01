//! Alerting (features/observability.md, Alerts; `uniwrt_events::alerts`): an evaluator fed by
//! the bus (recorded events, metric windows) and by the job runner (maintenance while jobs run),
//! ticked for alerts that resolve with time, its writes stored through [`AlertRepo`] and
//! announced as [`Event::Alerts`]; retention runs beside it.
//!
//! At start it stores the built-in rules not stored yet, and resumes the alerts still firing
//! (and those within their cool-down). The API changes rules and maintenance windows in the
//! store and then [`Alerts::reload`]s; acknowledgements go through [`Alerts::acknowledge`], so
//! that every change to an alert is announced in the order it was stored.

use std::{collections::VecDeque, sync::Arc, time::Duration};

use tokio::{
    sync::{
        broadcast::{self, error::RecvError},
        mpsc, oneshot,
    },
    task::JoinHandle,
};
use tracing::warn;
use uniwrt_core::{AlertId, Timestamp};
use uniwrt_events::{AlertWrite, Evaluator, presets};
use uniwrt_model::{
    alerts::{Acknowledgement, AlertRecord, MAX_WINDOW_S},
    job::{Job, JobState},
};
use uniwrt_node::NodeLink;
use uniwrt_store::AlertRepo;

use crate::{ClockGuard, Engine, Event, engine::Context};

#[derive(Debug, Clone, Copy)]
pub struct AlertsConfig {
    pub evaluate: uniwrt_events::AlertsConfig,
    /// How often alerts that resolve with time are looked at.
    pub tick_every: Duration,
    /// Resolved alerts are kept this long.
    pub retention: Duration,
    pub prune_every: Duration,
    /// Pruning is skipped while the controller's clock is outside this window.
    pub clock_guard: ClockGuard,
}

impl Default for AlertsConfig {
    fn default() -> Self {
        Self {
            evaluate: uniwrt_events::AlertsConfig::default(),
            tick_every: Duration::from_secs(5),
            retention: Duration::from_hours(90 * 24),
            prune_every: Duration::from_hours(1),
            clock_guard: ClockGuard::default(),
        }
    }
}

/// Alert writes kept while the store refuses them; beyond this many, the evaluator is rebuilt
/// from the store instead of growing without bound.
const MAX_PENDING_WRITES: usize = 4_096;
/// The first delay before retrying a refused alert write, doubled up to [`RETRY_MAX`].
const RETRY_MIN: Duration = Duration::from_millis(250);
const RETRY_MAX: Duration = Duration::from_secs(30);
/// How long stopping keeps trying to store pending alert writes.
const SHUTDOWN_FLUSH: Duration = Duration::from_secs(2);

/// The API's way to the alert engine. Clones share it.
#[derive(Debug, Clone)]
pub struct Alerts {
    commands: mpsc::Sender<Command>,
}

/// The alert engine stopped, or could not store the change.
#[derive(Debug, thiserror::Error)]
pub enum AlertsError {
    #[error("the alert engine is not running")]
    Stopped,
    #[error("cannot store the alert: {0}")]
    Store(#[from] uniwrt_store::Error),
}

#[derive(Debug)]
enum Command {
    Reload(oneshot::Sender<()>),
    Acknowledge {
        id: AlertId,
        ack: Acknowledgement,
        reply: oneshot::Sender<Result<Option<AlertRecord>, uniwrt_store::Error>>,
    },
}

impl Alerts {
    /// Reads the rules and maintenance windows again, once they changed in the store; returns
    /// once they apply.
    pub async fn reload(&self) -> Result<(), AlertsError> {
        let (done, applied) = oneshot::channel();
        self.commands
            .send(Command::Reload(done))
            .await
            .map_err(|_| AlertsError::Stopped)?;
        applied.await.map_err(|_| AlertsError::Stopped)
    }

    /// Acknowledges an alert that still fires; `None` when there is no such alert or it
    /// resolved.
    pub async fn acknowledge(
        &self,
        id: AlertId,
        ack: Acknowledgement,
    ) -> Result<Option<AlertRecord>, AlertsError> {
        let (reply, replied) = oneshot::channel();
        self.commands
            .send(Command::Acknowledge { id, ack, reply })
            .await
            .map_err(|_| AlertsError::Stopped)?;
        Ok(replied.await.map_err(|_| AlertsError::Stopped)??)
    }
}

/// Evaluates alert rules until stopped.
#[derive(Debug)]
pub struct AlertEngine {
    stop: oneshot::Sender<()>,
    task: JoinHandle<()>,
    handle: Alerts,
}

impl AlertEngine {
    /// Starts evaluating what the engine announces, and silencing while `jobs` run.
    pub async fn start<L: NodeLink, S: AlertRepo + Clone + 'static>(
        engine: &Engine<L>,
        repo: S,
        jobs: Option<broadcast::Receiver<Arc<Job>>>,
        config: AlertsConfig,
    ) -> Self {
        let bus = engine.subscribe();
        let ctx = Arc::clone(engine.context());
        let now = ctx.clock.now();
        match presets() {
            Ok(presets) => {
                let presets = presets.into_iter().map(|p| (p.id, p.spec)).collect();
                if let Err(err) = repo.seed_alert_rules(presets).await {
                    warn!(%err, "cannot store the built-in alert rules");
                }
            }
            Err(err) => warn!(%err, "the built-in alert rules do not load"),
        }
        let since = now.saturating_sub(Duration::from_secs(MAX_WINDOW_S.into()));
        let restored = repo.alerts_to_resume(since).await.unwrap_or_else(|err| {
            warn!(%err, "cannot read the alerts to resume: they start afresh");
            Vec::new()
        });
        let mut task = Task {
            ctx,
            repo,
            evaluate: config.evaluate,
            evaluator: Evaluator::new(config.evaluate, restored, now),
            pending: VecDeque::new(),
            retry_at: None,
            retry_delay: RETRY_MIN,
        };
        let writes = task.reload().await;
        task.store(writes).await;
        let (commands, received) = mpsc::channel(16);
        let (stop, stopped) = oneshot::channel();
        let task = tokio::spawn(task.run(bus, jobs, received, config, stopped));
        Self {
            stop,
            task,
            handle: Alerts { commands },
        }
    }

    pub fn handle(&self) -> Alerts {
        self.handle.clone()
    }

    pub async fn stop(self) {
        let _ = self.stop.send(());
        let _ = self.task.await;
    }
}

struct Task<S> {
    ctx: Arc<Context>,
    repo: S,
    evaluate: uniwrt_events::AlertsConfig,
    evaluator: Evaluator,
    /// Writes the store refused, retried in order with bounded backoff.
    pending: VecDeque<AlertWrite>,
    retry_at: Option<tokio::time::Instant>,
    retry_delay: Duration,
}

impl<S: AlertRepo> Task<S> {
    async fn run(
        mut self,
        mut bus: broadcast::Receiver<Event>,
        mut jobs: Option<broadcast::Receiver<Arc<Job>>>,
        mut commands: mpsc::Receiver<Command>,
        config: AlertsConfig,
        mut stopped: oneshot::Receiver<()>,
    ) {
        let mut tick = tokio::time::interval(config.tick_every);
        let mut prune = tokio::time::interval(config.prune_every);
        for timer in [&mut tick, &mut prune] {
            timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        }
        loop {
            let retry = self.retry_at;
            let writes = tokio::select! {
                event = bus.recv() => match event {
                    Ok(event) => self.on_event(&event),
                    Err(RecvError::Lagged(missed)) => {
                        warn!(missed, "the alert engine fell behind the bus: alerts may be missed");
                        Vec::new()
                    }
                    Err(RecvError::Closed) => break,
                },
                Some(job) = next_job(&mut jobs) => {
                    if let Some(node) = job.node {
                        let at = job.finished_at.unwrap_or_else(|| self.now());
                        let running = job.state == JobState::Running;
                        self.evaluator.silences().job(node, running, at);
                    }
                    Vec::new()
                }
                Some(command) = commands.recv() => self.command(command).await,
                _ = tick.tick() => {
                    let now = self.now();
                    self.evaluator.tick(now)
                }
                _ = prune.tick() => {
                    let now = self.now();
                    if let Some(before) = config.clock_guard.prune_before(now, config.retention) {
                        if let Err(err) = self.repo.prune_alerts(before).await {
                            warn!(%err, "cannot prune the alerts");
                        }
                    } else {
                        warn!(%now, "clock is implausible; skipping the alerts prune");
                    }
                    Vec::new()
                }
                () = async {
                    match retry {
                        Some(at) => tokio::time::sleep_until(at).await,
                        None => std::future::pending().await,
                    }
                } => {
                    self.store(Vec::new()).await;
                    continue;
                }
                _ = &mut stopped => break,
            };
            self.store(writes).await;
        }
        self.flush_pending().await;
    }

    fn now(&self) -> Timestamp {
        self.ctx.clock.now()
    }

    fn on_event(&mut self, event: &Event) -> Vec<AlertWrite> {
        match event {
            Event::Recorded { events } => {
                let now = self.now();
                self.evaluator.events(events, now)
            }
            Event::Sampled { samples } => self.evaluator.windows(samples),
            _ => Vec::new(),
        }
    }

    async fn command(&mut self, command: Command) -> Vec<AlertWrite> {
        match command {
            Command::Reload(done) => {
                let writes = self.reload().await;
                let _ = done.send(());
                writes
            }
            Command::Acknowledge { id, ack, reply } => {
                let acked = self.repo.acknowledge_alert(id, ack).await;
                if let Ok(Some(alert)) = &acked {
                    self.ctx.publish(Event::Alerts {
                        alerts: Arc::from([alert.clone()]),
                    });
                }
                let _ = reply.send(acked);
                Vec::new()
            }
        }
    }

    /// The rules and windows from the store.
    async fn reload(&mut self) -> Vec<AlertWrite> {
        let now = self.now();
        match self.repo.maintenance_windows(now).await {
            Ok(windows) => self.evaluator.silences().set_windows(windows),
            Err(err) => warn!(%err, "cannot read the maintenance windows"),
        }
        match self.repo.alert_rules().await {
            Ok(rules) => self.evaluator.set_rules(rules, now),
            Err(err) => {
                warn!(%err, "cannot read the alert rules");
                Vec::new()
            }
        }
    }

    async fn store(&mut self, writes: Vec<AlertWrite>) {
        self.store_with(writes, false).await;
    }

    /// Tries to store everything pending; `ignore_backoff` lets the final shutdown flush try
    /// at once instead of leaving the batch for a retry that will never run. Returns whether
    /// nothing is left pending.
    async fn store_with(&mut self, writes: Vec<AlertWrite>, ignore_backoff: bool) -> bool {
        self.pending.extend(writes);
        if self.pending.is_empty() {
            self.retry_at = None;
            return true;
        }
        if self.pending.len() > MAX_PENDING_WRITES {
            warn!(
                pending = self.pending.len(),
                "too many refused alert writes; rebuilding the alert state from the store"
            );
            self.pending.clear();
            self.rebuild().await;
            self.retry_delay = RETRY_MIN;
            self.retry_at = if self.pending.is_empty() {
                None
            } else {
                Some(tokio::time::Instant::now())
            };
            return self.pending.is_empty();
        }
        // While a failed batch's backoff is pending, keep new writes queued behind it: events
        // and the 5 s tick must not hammer a failing store before retry_at.
        if !ignore_backoff
            && self
                .retry_at
                .is_some_and(|at| tokio::time::Instant::now() < at)
        {
            return false;
        }
        let batch: Vec<AlertWrite> = self.pending.drain(..).collect();
        match self.repo.record_alerts(batch.clone()).await {
            Ok(alerts) => {
                if !alerts.is_empty() {
                    self.ctx.publish(Event::Alerts {
                        alerts: alerts.into(),
                    });
                }
                self.retry_at = None;
                self.retry_delay = RETRY_MIN;
                true
            }
            Err(err) => {
                warn!(%err, pending = batch.len(), "cannot store the alerts; retrying");
                // Keep the failed writes at the front, in order, ahead of anything queued later.
                for write in batch.into_iter().rev() {
                    self.pending.push_front(write);
                }
                self.retry_at = Some(tokio::time::Instant::now() + self.retry_delay);
                self.retry_delay = (self.retry_delay * 2).min(RETRY_MAX);
                false
            }
        }
    }

    /// Stores pending writes at shutdown, ignoring any pending backoff and retrying within a
    /// short bound instead of dropping the batch silently.
    async fn flush_pending(&mut self) {
        if self.pending.is_empty() {
            return;
        }
        let deadline = tokio::time::Instant::now() + SHUTDOWN_FLUSH;
        loop {
            if self.store_with(Vec::new(), true).await {
                return;
            }
            let now = tokio::time::Instant::now();
            if now >= deadline {
                warn!(
                    pending = self.pending.len(),
                    "cannot store the pending alerts before stopping; they are lost"
                );
                return;
            }
            let wait = self.retry_delay.min(deadline - now);
            tokio::time::sleep(wait).await;
        }
    }

    /// Reloads the evaluator's rules, windows and resumable alerts from the store after its
    /// write queue overflowed, so its state never drifts from what SQLite holds.
    async fn rebuild(&mut self) {
        let now = self.now();
        let since = now.saturating_sub(Duration::from_secs(MAX_WINDOW_S.into()));
        let restored = self
            .repo
            .alerts_to_resume(since)
            .await
            .unwrap_or_else(|err| {
                warn!(%err, "cannot read the alerts to resume while rebuilding alerts");
                Vec::new()
            });
        self.evaluator = Evaluator::new(self.evaluate, restored, now);
        match self.repo.maintenance_windows(now).await {
            Ok(windows) => self.evaluator.silences().set_windows(windows),
            Err(err) => warn!(%err, "cannot read the maintenance windows while rebuilding alerts"),
        }
        match self.repo.alert_rules().await {
            Ok(rules) => {
                let writes = self.evaluator.set_rules(rules, now);
                self.pending.extend(writes);
            }
            Err(err) => warn!(%err, "cannot read the alert rules while rebuilding alerts"),
        }
    }
}

async fn next_job(jobs: &mut Option<broadcast::Receiver<Arc<Job>>>) -> Option<Arc<Job>> {
    let Some(rx) = jobs else {
        return std::future::pending().await;
    };
    loop {
        match rx.recv().await {
            Ok(job) => return Some(job),
            Err(RecvError::Lagged(_)) => {}
            Err(RecvError::Closed) => {
                *jobs = None;
                return std::future::pending().await;
            }
        }
    }
}

#[cfg(test)]
mod tests;
