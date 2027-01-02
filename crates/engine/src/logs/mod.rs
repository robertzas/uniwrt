//! Recording logs (features/observability.md, Logs; D-059): every watched node's log, followed
//! by its agent or received by syslog ([`source`]), and other hosts' syslog, annotated
//! (`uniwrt_syslog::Patterns`), stored in batches through [`LogRepo`] and announced as
//! [`Event::Logged`] once stored; retention runs beside it.
//!
//! Intake never waits on the store: batches go to a writer task, so the bus is read
//! as fast as it fills. The lines of dnsmasq's query log go to the DNS statistics instead
//! ([`dns`]), with a queue of their own.

mod dns;
mod source;

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    net::IpAddr,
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
    time::Instant,
};
use tracing::{debug, error, info, warn};
use uniwrt_core::{NodeId, Timestamp};
use uniwrt_model::log::{LogEntry, LogVia, NewLog};
use uniwrt_node::{NodeLink, proto::ops::Set};
use uniwrt_store::{DnsQueryRepo, LogRepo, LogsPrune, RevisionRepo};
use uniwrt_syslog::{Patterns, Received};

pub use self::dns::DnsStatsConfig;
use self::{
    dns::Feed,
    source::{Key, NodeLog},
};
use crate::task::AbortTask;
use crate::{ClockGuard, Engine, Event, engine::Context};

#[derive(Debug, Clone, Copy)]
pub struct LogsConfig {
    /// How long entries gather before they are stored together, and the most in one batch.
    pub flush_every: Duration,
    pub max_batch: usize,
    /// Entries are kept this long, and while they take at most `max_bytes` (estimated).
    pub retention: Duration,
    pub max_bytes: u64,
    pub prune_every: Duration,
    /// How long one prune round may spend deleting before leaving the rest for the next round.
    pub prune_budget: Duration,
    /// How long a node's syslog over UDP may be quiet before its agent follows the log again.
    pub syslog_quiet: Duration,
    /// Pruning is skipped while the controller's clock is outside this window.
    pub clock_guard: ClockGuard,
    pub dns: DnsStatsConfig,
}

impl Default for LogsConfig {
    fn default() -> Self {
        Self {
            flush_every: Duration::from_millis(250),
            max_batch: 512,
            retention: Duration::from_hours(14 * 24),
            max_bytes: 1 << 30,
            prune_every: Duration::from_mins(15),
            prune_budget: Duration::from_secs(2),
            syslog_quiet: Duration::from_mins(10),
            clock_guard: ClockGuard::default(),
            dns: DnsStatsConfig::default(),
        }
    }
}

/// Batches waiting for the writer; intake waits when they are all taken.
const QUEUED_BATCHES: usize = 64;
/// The most prunes in one round even on a fast store; the time budget normally ends the round.
const PRUNES_PER_ROUND: usize = 10_000;
/// How often the retained size is checked for the byte high-water mark between scheduled prunes.
const HIGH_WATER_CHECK: Duration = Duration::from_secs(30);
/// How often quiet syslog is looked for.
const QUIET_CHECK: Duration = Duration::from_secs(30);
/// The most attempts to store one batch before dropping it.
const WRITE_ATTEMPTS: u32 = 3;
/// The first delay between store attempts, doubled for each further attempt.
const WRITE_RETRY_DELAY: Duration = Duration::from_millis(250);
/// How long the writer waits before restarting after a panic, and its cap.
const WRITER_RESTART_MIN: Duration = Duration::from_millis(100);
const WRITER_RESTART_MAX: Duration = Duration::from_secs(5);
/// A writer that ran this long resets its restart backoff.
const WRITER_STABLE: Duration = Duration::from_secs(60);

/// Records logs until stopped.
#[derive(Debug)]
pub struct LogRecorder {
    stop: oneshot::Sender<()>,
    tasks: [AbortTask; 4],
    store_failures: Arc<AtomicU64>,
    dropped_batches: Arc<AtomicU64>,
    writer_restarts: Arc<AtomicU64>,
}

impl LogRecorder {
    /// Starts following every node the engine watches (and those it watches later), resuming
    /// after the entries already stored, and takes in `syslog` when given.
    pub async fn start<L: NodeLink, S: LogRepo + DnsQueryRepo + RevisionRepo + Clone + 'static>(
        engine: &Engine<L>,
        repo: S,
        syslog: Option<mpsc::Receiver<Received>>,
        config: LogsConfig,
    ) -> Self {
        let bus = engine.subscribe();
        let (dns, dns_task) = dns::spawn(engine, repo.clone(), config.dns);
        let mut intake = Intake {
            dns,
            engine: engine.clone(),
            config,
            nodes: BTreeMap::new(),
            peers: Peers::default(),
            connections: HashMap::new(),
            pending: Vec::new(),
        };
        for (node, _) in engine.all() {
            intake.watch(node, &repo).await;
        }
        let (batches, queued) = mpsc::channel(QUEUED_BATCHES);
        let (stop, stopped) = oneshot::channel();
        let (stop_upkeep, upkeep_stopped) = oneshot::channel();
        let ctx = Arc::clone(engine.context());
        let store_failures = Arc::new(AtomicU64::new(0));
        let dropped_batches = Arc::new(AtomicU64::new(0));
        let writer_restarts = Arc::new(AtomicU64::new(0));
        let writer = tokio::spawn(write(
            Arc::clone(&ctx),
            repo.clone(),
            queued,
            Arc::clone(&store_failures),
            Arc::clone(&dropped_batches),
            Arc::clone(&writer_restarts),
        ));
        let intake = tokio::spawn(intake.run(
            bus,
            syslog,
            repo.clone(),
            batches,
            stopped,
            stop_upkeep,
            Arc::clone(&dropped_batches),
        ));
        let upkeep = tokio::spawn(upkeep(ctx, repo, config, upkeep_stopped));
        Self {
            stop,
            tasks: [intake.into(), writer.into(), upkeep.into(), dns_task.into()],
            store_failures,
            dropped_batches,
            writer_restarts,
        }
    }

    /// How many log write attempts the store refused so far.
    pub fn store_failures(&self) -> u64 {
        self.store_failures.load(Ordering::Relaxed)
    }

    /// How many log write batches were dropped (retries exhausted, a closed writer channel, or
    /// a writer panic) so far.
    pub fn dropped_batches(&self) -> u64 {
        self.dropped_batches.load(Ordering::Relaxed)
    }

    /// How many times the log writer restarted after a panic.
    pub fn writer_restarts(&self) -> u64 {
        self.writer_restarts.load(Ordering::Relaxed)
    }

    /// Stores what was taken in, and stops.
    pub async fn stop(self) {
        let _ = self.stop.send(());
        for task in self.tasks {
            let _ = task.await;
        }
    }
}

struct Intake<L: NodeLink> {
    dns: Feed,
    engine: Engine<L>,
    config: LogsConfig,
    nodes: BTreeMap<NodeId, NodeLog>,
    peers: Peers,
    /// The open TCP connections of each sender address, by connection id.
    connections: HashMap<IpAddr, HashSet<u64>>,
    pending: Vec<NewLog>,
}

impl<L: NodeLink> Intake<L> {
    #[expect(
        clippy::too_many_arguments,
        reason = "the spawned loop's channels and counters"
    )]
    async fn run<S: LogRepo>(
        mut self,
        mut bus: broadcast::Receiver<Event>,
        mut syslog: Option<mpsc::Receiver<Received>>,
        repo: S,
        batches: mpsc::Sender<Vec<NewLog>>,
        mut stopped: oneshot::Receiver<()>,
        stop_upkeep: oneshot::Sender<()>,
        dropped: Arc<AtomicU64>,
    ) {
        let mut flush = tokio::time::interval(self.config.flush_every);
        let mut quiet = tokio::time::interval(QUIET_CHECK.min(self.config.syslog_quiet));
        for timer in [&mut flush, &mut quiet] {
            timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        }
        loop {
            tokio::select! {
                event = bus.recv() => match event {
                    Ok(event) => self.on_event(event, &repo).await,
                    Err(RecvError::Lagged(missed)) => {
                        warn!(missed, "the log recorder fell behind the bus: entries may be lost");
                    }
                    Err(RecvError::Closed) => break,
                },
                Some(received) = recv(&mut syslog) => self.on_syslog(received),
                _ = flush.tick() => self.flush(&batches, &dropped).await,
                _ = quiet.tick() => self.hand_back_quiet(),
                _ = &mut stopped => {
                    while let Ok(event) = bus.try_recv() {
                        self.on_event(event, &repo).await;
                    }
                    break;
                }
            }
            if self.pending.len() >= self.config.max_batch {
                self.flush(&batches, &dropped).await;
            }
        }
        self.flush(&batches, &dropped).await;
        let _ = stop_upkeep.send(());
    }

    /// Starts on a node the engine watches: the agent follows its log, after what is stored.
    async fn watch<S: LogRepo>(&mut self, node: NodeId, repo: &S) {
        if self.nodes.contains_key(&node) {
            return;
        }
        let last = match repo.last_log(node).await {
            Ok(last) => last.map(|record| Key::of(&record.entry)),
            Err(err) => {
                warn!(node_id = %node, %err, "cannot read the node's last stored log entry");
                None
            }
        };
        let mut log = NodeLog::new(last);
        log.follow(self.engine.follow_logs(node));
        self.nodes.insert(node, log);
    }

    async fn on_event<S: LogRepo>(&mut self, event: Event, repo: &S) {
        match event {
            Event::Log {
                node,
                entries,
                dropped,
            } => {
                if dropped > 0 {
                    debug!(node_id = %node, dropped, "log entries lost on the node's side");
                }
                self.watch(node, repo).await;
                let Some(log) = self.nodes.get_mut(&node) else {
                    return;
                };
                let (now, received) = (Instant::now(), self.engine.context().clock.now());
                let others: Vec<LogEntry>;
                let entries: &[LogEntry] = if entries.iter().any(dns::is_query) {
                    let (queries, rest): (Vec<_>, Vec<_>) =
                        entries.iter().cloned().partition(dns::is_query);
                    for query in queries {
                        self.dns.send(node, received, query);
                    }
                    others = rest;
                    &others
                } else {
                    &entries
                };
                for entry in log.agent_batch(entries, now) {
                    self.pending
                        .push(annotated(Some(node), None, LogVia::Agent, received, entry));
                }
            }
            Event::Status { node, .. } => self.watch(node, repo).await,
            Event::Facts { node, changed, .. } => {
                if changed
                    .iter()
                    .any(|set| matches!(set, Set::Interfaces | Set::Board))
                {
                    self.peers.stale = true;
                }
                self.watch(node, repo).await;
            }
            Event::Removed { node } => {
                self.nodes.remove(&node);
                self.peers.stale = true;
                // A removed node's open TCP connection ids are stale now: prune them so a
                // later node at the same address cannot inherit them.
                self.connections.retain(|peer, _| {
                    self.peers.addresses.get(peer).copied().flatten() != Some(node)
                });
            }
            Event::Node { .. }
            | Event::Roam { .. }
            | Event::Topology { .. }
            | Event::Clients { .. }
            | Event::Logged { .. }
            | Event::Recorded { .. }
            | Event::Sampled { .. }
            | Event::Alerts { .. }
            | Event::Rf { .. }
            | Event::Drift { .. }
            | Event::Noted { .. } => {}
        }
    }

    fn on_syslog(&mut self, received: Received) {
        match received {
            Received::Message {
                peer,
                at,
                tcp,
                connection,
                message,
            } => {
                if tcp && let Some(connection) = connection {
                    self.connections.entry(peer).or_default().insert(connection);
                }
                let now = Instant::now();
                let node = self
                    .peers
                    .node(&self.engine, peer)
                    .filter(|node| self.nodes.contains_key(node));
                let Some(node) = node else {
                    // Kept apart, by the name it gives unless that is an adopted node's: a line
                    // proves nothing about its sender, so a name never makes it a node's.
                    let host = message
                        .hostname
                        .filter(|name| !self.peers.is_node_name(name))
                        .unwrap_or_else(|| peer.to_string());
                    self.pending
                        .push(annotated_at(None, Some(host), at, message.entry));
                    return;
                };
                let Some(log) = self.nodes.get_mut(&node) else {
                    return;
                };
                if log.syslog_arrived(now, tcp) {
                    info!(node_id = %node, %peer, "the node's log arrives by syslog: the agent stops following it");
                }
                if dns::is_query(&message.entry) {
                    self.dns.send(node, at, message.entry);
                    return;
                }
                if log.keep(&message.entry, LogVia::Syslog, now) {
                    self.pending
                        .push(annotated_at(Some(node), None, at, message.entry));
                }
            }
            Received::Closed {
                peer,
                connection,
                open,
            } => {
                let empty = match self.connections.get_mut(&peer) {
                    Some(ids) => {
                        ids.remove(&connection);
                        if ids.is_empty() {
                            self.connections.remove(&peer);
                            true
                        } else {
                            false
                        }
                    }
                    None => true,
                };
                // Another TCP connection from the same sender may still be delivering its log
                // (or connected silently: the receiver counts every open connection).
                if !empty || open > 0 {
                    return;
                }
                let Some(node) = self.peers.node(&self.engine, peer) else {
                    return;
                };
                if let Some(log) = self.nodes.get_mut(&node)
                    && log.syslog_tcp()
                {
                    info!(node_id = %node, "the node's syslog connection closed: the agent follows its log again");
                    log.follow(self.engine.follow_logs(node));
                }
            }
        }
    }

    /// Nodes whose syslog over UDP went quiet: their agents follow the log again.
    fn hand_back_quiet(&mut self) {
        let now = Instant::now();
        for (&node, log) in &mut self.nodes {
            if log.syslog_quiet(now, self.config.syslog_quiet) {
                info!(node_id = %node, "the node's syslog went quiet: the agent follows its log again");
                log.follow(self.engine.follow_logs(node));
            }
        }
    }

    async fn flush(&mut self, batches: &mpsc::Sender<Vec<NewLog>>, dropped: &AtomicU64) {
        if !self.pending.is_empty() {
            let batch = std::mem::take(&mut self.pending);
            if let Err(err) = batches.send(batch).await {
                let count = dropped.fetch_add(1, Ordering::Relaxed) + 1;
                error!(
                    %err,
                    dropped_batches = count,
                    "the log writer stopped: a batch of log entries was dropped"
                );
            }
        }
    }
}

async fn recv(syslog: &mut Option<mpsc::Receiver<Received>>) -> Option<Received> {
    match syslog {
        Some(rx) => rx.recv().await,
        None => std::future::pending().await,
    }
}

fn annotated(
    node: Option<NodeId>,
    host: Option<String>,
    via: LogVia,
    received: Timestamp,
    entry: LogEntry,
) -> NewLog {
    NewLog {
        received,
        node,
        host,
        via,
        pattern: Patterns::embedded()
            .annotate(&entry)
            .map(|pattern| pattern.id.clone()),
        entry,
    }
}

/// A syslog entry, which arrived at `at`.
fn annotated_at(
    node: Option<NodeId>,
    host: Option<String>,
    at: Timestamp,
    entry: LogEntry,
) -> NewLog {
    annotated(node, host, LogVia::Syslog, at, entry)
}

/// Which node a syslog sender is: by its address among the nodes' interface addresses, never by
/// the host name its messages give, which any sender can claim (threat-model.md, §3). Loopback
/// addresses (every node has 127.0.0.1) and addresses that several nodes share name none.
#[derive(Default)]
struct Peers {
    /// `None` where several nodes claim it.
    addresses: HashMap<IpAddr, Option<NodeId>>,
    /// The nodes' host names, lowercase: another sender's lines never carry one.
    hostnames: HashSet<String>,
    stale: bool,
    built: bool,
}

impl Peers {
    fn node<L: NodeLink>(&mut self, engine: &Engine<L>, peer: IpAddr) -> Option<NodeId> {
        if self.stale || !self.built {
            self.rebuild(engine);
        }
        self.addresses.get(&peer).copied().flatten()
    }

    /// Whether `name` is an adopted node's host name (as of the last rebuild).
    fn is_node_name(&self, name: &str) -> bool {
        self.hostnames.contains(&name.to_ascii_lowercase())
    }

    fn rebuild<L: NodeLink>(&mut self, engine: &Engine<L>) {
        self.addresses.clear();
        self.hostnames.clear();
        for (node, view) in engine.all() {
            let Some(facts) = view.facts else { continue };
            for interface in &facts.interfaces {
                let v4 = interface.ipv4.iter().map(|net| IpAddr::V4(net.addr()));
                let v6 = interface.ipv6.iter().map(|net| IpAddr::V6(net.addr()));
                for address in v4.chain(v6) {
                    if !address.is_loopback() && !address.is_unspecified() {
                        claim(&mut self.addresses, address, node);
                    }
                }
            }
            if !facts.board.hostname.is_empty() {
                self.hostnames
                    .insert(facts.board.hostname.to_ascii_lowercase());
            }
        }
        self.stale = false;
        self.built = true;
    }
}

fn claim<K: Eq + std::hash::Hash>(map: &mut HashMap<K, Option<NodeId>>, key: K, node: NodeId) {
    map.entry(key)
        .and_modify(|owner| {
            if *owner != Some(node) {
                *owner = None;
            }
        })
        .or_insert(Some(node));
}

/// Stores batches in order and announces what was stored. A panic restarts the loop with the
/// same queue, counting the batch in flight as dropped.
async fn write<S: LogRepo>(
    ctx: Arc<Context>,
    repo: S,
    mut queued: mpsc::Receiver<Vec<NewLog>>,
    failures: Arc<AtomicU64>,
    dropped: Arc<AtomicU64>,
    restarts: Arc<AtomicU64>,
) {
    let mut delay = WRITER_RESTART_MIN;
    loop {
        let started = tokio::time::Instant::now();
        let outcome = crate::engine::catch_unwind(write_batches(
            &ctx,
            &repo,
            &mut queued,
            &failures,
            &dropped,
        ))
        .await;
        match outcome {
            Ok(()) => return,
            Err(panic) => {
                failures.fetch_add(1, Ordering::Relaxed);
                dropped.fetch_add(1, Ordering::Relaxed);
                restarts.fetch_add(1, Ordering::Relaxed);
                error!(
                    panic = crate::engine::panic_message(panic.as_ref()),
                    "the log writer panicked; restarting it in {delay:?}"
                );
            }
        }
        let ran = started.elapsed();
        tokio::time::sleep(delay).await;
        if ran >= WRITER_STABLE {
            delay = WRITER_RESTART_MIN;
        } else {
            delay = (delay * 2).min(WRITER_RESTART_MAX);
        }
    }
}

/// Stores one batch at a time, retrying a refused write a bounded number of times.
async fn write_batches<S: LogRepo>(
    ctx: &Context,
    repo: &S,
    queued: &mut mpsc::Receiver<Vec<NewLog>>,
    failures: &AtomicU64,
    dropped: &AtomicU64,
) {
    while let Some(batch) = queued.recv().await {
        let mut attempt = 1;
        loop {
            match repo.record_logs(batch.clone()).await {
                Ok(records) => {
                    ctx.publish(Event::Logged {
                        records: records.into(),
                    });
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
                            "cannot store log entries; the batch was dropped after retries"
                        );
                        break;
                    }
                    warn!(%err, failures = count, attempt, "cannot store log entries; retrying");
                    tokio::time::sleep(WRITE_RETRY_DELAY * attempt).await;
                    attempt += 1;
                }
            }
        }
    }
}

async fn upkeep<S: LogRepo>(
    ctx: Arc<Context>,
    repo: S,
    config: LogsConfig,
    mut stopped: oneshot::Receiver<()>,
) {
    let mut prune = tokio::time::interval(config.prune_every);
    let mut high_water = tokio::time::interval(config.prune_every.min(HIGH_WATER_CHECK));
    for timer in [&mut prune, &mut high_water] {
        timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    }
    loop {
        tokio::select! {
            _ = prune.tick() => prune_logs_round(&ctx, &repo, config, true).await,
            _ = high_water.tick() => prune_logs_round(&ctx, &repo, config, false).await,
            _ = &mut stopped => return,
        }
    }
}

/// One bounded prune round: always when a scheduled prune is due, or when the retained logs
/// exceed `max_bytes` at the high-water check. The elapsed time budget leaves any remaining
/// backlog for the next round so a large cleanup never holds the writer.
async fn prune_logs_round<S: LogRepo>(
    ctx: &Context,
    repo: &S,
    config: LogsConfig,
    scheduled: bool,
) {
    let now = ctx.clock.now();
    let before = config.clock_guard.prune_before(now, config.retention);
    if scheduled && before.is_none() {
        warn!(%now, "clock is implausible; skipping the logs age prune");
        return;
    }
    if !scheduled {
        match repo.log_bytes().await {
            Ok(bytes) if bytes <= config.max_bytes => return,
            Ok(_) => {}
            Err(err) => {
                warn!(%err, "cannot read the retained log size");
                return;
            }
        }
    }
    let started = Instant::now();
    let mut pruned = 0usize;
    for _ in 0..PRUNES_PER_ROUND {
        // With an implausible clock the byte cap still applies: delete the oldest rows by size
        // only, without any age cutoff.
        let result = match before {
            Some(before) => {
                repo.prune_logs(LogsPrune {
                    before,
                    max_bytes: config.max_bytes,
                })
                .await
            }
            None => repo.prune_logs_by_size(config.max_bytes).await,
        };
        match result {
            Ok(0) => break,
            Ok(deleted) => {
                pruned = pruned.saturating_add(deleted);
                if started.elapsed() >= config.prune_budget {
                    warn!(
                        pruned,
                        "the logs prune used its time budget; the backlog continues next round"
                    );
                    break;
                }
            }
            Err(err) => {
                warn!(%err, "cannot prune the logs");
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests;
