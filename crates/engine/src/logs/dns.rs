//! DNS query statistics (features/network.md, Query statistics; D-133): the lines of dnsmasq's
//! query log never become log entries. Intake hands them here through a queue of their own
//! ([`Feed`]: a full queue drops lines, never blocking intake), where each query is paired with
//! its answer (`uniwrt_model::dns_queries::Pairing`, per node and dnsmasq process), given the
//! MAC of the client holding its address, and stored with its client's hourly counts through
//! [`DnsQueryRepo`] every few seconds; queries are kept 24 h, hourly counts 30 days. Queries
//! from the gateway itself (loopback) are left out: its own lookups, and the unfiltered
//! instance asking the main one for local names.

use std::{collections::HashMap, net::IpAddr, sync::Arc, time::Duration};
use tokio::task::JoinHandle;

use tokio::{
    sync::mpsc,
    time::{Instant, MissedTickBehavior},
};
use tracing::warn;
use uniwrt_core::{MacAddr, NodeId, Timestamp};
use uniwrt_model::{
    dns_queries::{self, DnsHour, DnsQuery, Outcome, Pairing},
    log::LogEntry,
};
use uniwrt_node::NodeLink;
use uniwrt_store::{DnsPrune, DnsQueryRepo, RevisionRepo};

use crate::{ClockGuard, Engine};

#[derive(Debug, Clone, Copy)]
pub struct DnsStatsConfig {
    /// How often completed queries and counts are stored.
    pub flush_every: Duration,
    /// How long a query may wait for its answer line before it counts as forwarded.
    pub answer_within: Duration,
    pub keep_queries: Duration,
    pub keep_hours: Duration,
    pub prune_every: Duration,
    /// The most raw queries kept (the oldest go beyond it).
    pub max_queries: u64,
    /// The most estimated bytes of raw queries kept.
    pub max_bytes: u64,
    /// How long one prune round may spend deleting before leaving the rest for the next round.
    pub prune_budget: Duration,
    /// Pruning is skipped while the controller's clock is outside this window.
    pub clock_guard: ClockGuard,
    /// How often the clients' addresses and the site's local domain are read again.
    pub refresh_every: Duration,
}

impl Default for DnsStatsConfig {
    fn default() -> Self {
        Self {
            flush_every: Duration::from_secs(2),
            answer_within: Duration::from_secs(5),
            keep_queries: Duration::from_hours(24),
            keep_hours: Duration::from_hours(30 * 24),
            prune_every: Duration::from_mins(15),
            max_queries: 4_000_000,
            max_bytes: 256 << 20,
            prune_budget: Duration::from_secs(2),
            clock_guard: ClockGuard::default(),
            refresh_every: Duration::from_secs(30),
        }
    }
}

/// Lines waiting for the task; more are dropped.
const QUEUE: usize = 8_192;
/// How often drops are reported in the log at most.
const WARN_EVERY: Duration = Duration::from_mins(1);
/// A node's clock this far from the controller's isn't trusted for a query's time.
const SKEW: Duration = Duration::from_mins(5);
/// The most prune calls in one round even on a very fast store; the time budget normally ends
/// the round first.
const PRUNES_PER_ROUND: usize = 10_000;
/// The site's local domain until a revision says otherwise.
const DEFAULT_DOMAIN: &str = "lan";
/// Retry bounds for storing a refused DNS statistics batch.
const RETRY_MIN: Duration = Duration::from_millis(250);
const RETRY_MAX: Duration = Duration::from_secs(30);
/// The most raw queries kept while the store refuses writes; older ones are dropped.
const MAX_BACKLOG_QUERIES: usize = 65_536;

/// Whether `entry` is a line of dnsmasq's query log.
pub(super) fn is_query(entry: &LogEntry) -> bool {
    dns_queries::parse(entry.program.as_deref(), &entry.message).is_some()
}

struct Line {
    node: NodeId,
    received: Timestamp,
    entry: LogEntry,
}

/// Intake's end of the queue.
pub(super) struct Feed {
    tx: mpsc::Sender<Line>,
    dropped: u64,
    warned: Option<Instant>,
}

impl Feed {
    /// Hands on a query-log line `node` logged, which arrived at `received`.
    pub(super) fn send(&mut self, node: NodeId, received: Timestamp, entry: LogEntry) {
        let line = Line {
            node,
            received,
            entry,
        };
        if self.tx.try_send(line).is_err() {
            self.dropped += 1;
            let now = Instant::now();
            if self
                .warned
                .is_none_or(|at| now.duration_since(at) >= WARN_EVERY)
            {
                self.warned = Some(now);
                warn!(
                    total = self.dropped,
                    "DNS query log lines dropped: more than the statistics keep up with"
                );
            }
        }
    }
}

/// Starts the task; it stores what it holds and ends once the feed is dropped.
pub(super) fn spawn<L, S>(
    engine: &Engine<L>,
    repo: S,
    config: DnsStatsConfig,
) -> (Feed, JoinHandle<()>)
where
    L: NodeLink,
    S: DnsQueryRepo + RevisionRepo + Clone + 'static,
{
    let (tx, rx) = mpsc::channel(QUEUE);
    let stats = Stats {
        pairing: Pairing::new(DEFAULT_DOMAIN),
        macs: HashMap::new(),
        queries: Vec::new(),
        hours: HashMap::new(),
        retry_at: None,
        retry_delay: RETRY_MIN,
        dropped: 0,
    };
    let task = tokio::spawn(run(engine.clone(), repo, config, stats, rx));
    let feed = Feed {
        tx,
        dropped: 0,
        warned: None,
    };
    (feed, task)
}

struct Stats {
    pairing: Pairing<(NodeId, Option<u32>)>,
    /// Who holds each address: online clients over offline ones.
    macs: HashMap<IpAddr, MacAddr>,
    queries: Vec<DnsQuery>,
    /// (hour's start in ms, client) → (queries, blocked).
    hours: HashMap<(i64, String), (u64, u64)>,
    retry_at: Option<Instant>,
    retry_delay: Duration,
    dropped: u64,
}

impl Stats {
    fn take(&mut self, line: &Line) {
        let entry = &line.entry;
        let Some(parsed) = dns_queries::parse(entry.program.as_deref(), &entry.message) else {
            return;
        };
        let skew = entry.time.as_unix_ms().abs_diff(line.received.as_unix_ms());
        let at = if u128::from(skew) <= SKEW.as_millis() {
            entry.time
        } else {
            line.received
        };
        let done = self.pairing.line(&(line.node, entry.pid), at, parsed);
        self.count(done);
    }

    fn count(&mut self, done: Vec<DnsQuery>) {
        for mut query in done {
            if query.client.is_loopback() {
                continue;
            }
            query.mac = self.macs.get(&query.client).copied();
            let hour = query.at.as_unix_ms().div_euclid(3_600_000) * 3_600_000;
            let counts = self.hours.entry((hour, query.client_key())).or_default();
            counts.0 += 1;
            counts.1 += u64::from(query.outcome == Outcome::Blocked);
            self.queries.push(query);
        }
    }

    fn refresh_clients<L: NodeLink>(&mut self, engine: &Engine<L>) {
        self.macs.clear();
        let mut clients = engine.clients();
        // Online clients last, so theirs win an address an offline one held before.
        clients.sort_by_key(|client| client.online);
        for client in clients {
            for ip in &client.ips {
                self.macs.insert(*ip, client.mac);
            }
        }
    }

    /// Stores the collected queries and hourly counts, keeping the batch in memory when the
    /// store refuses it. Returns whether nothing is left to store. `force` ignores a pending
    /// retry backoff (the final shutdown flush).
    async fn store<S: DnsQueryRepo>(&mut self, repo: &S, force: bool) -> bool {
        if self.queries.is_empty() && self.hours.is_empty() {
            self.retry_at = None;
            return true;
        }
        if !force && self.retry_at.is_some_and(|at| Instant::now() < at) {
            return false;
        }
        let queries = std::mem::take(&mut self.queries);
        let count = queries.len();
        let hours: Vec<DnsHour> = self
            .hours
            .drain()
            .map(|((hour, client), (queries, blocked))| DnsHour {
                hour: Timestamp::from_unix_ms(hour),
                client,
                queries,
                blocked,
            })
            .collect();
        match repo.record_dns(queries.clone(), hours.clone()).await {
            Ok(()) => {
                self.retry_at = None;
                self.retry_delay = RETRY_MIN;
                true
            }
            Err(err) => {
                // Put the failed batch back ahead of anything that arrived later and retry with
                // bounded backoff; keep the memory bounded if the store stays down.
                warn!(%err, queries = count, "cannot store DNS queries; retrying");
                let mut restored = queries;
                restored.append(&mut self.queries);
                self.queries = restored;
                for hour in hours {
                    let entry = self
                        .hours
                        .entry((hour.hour.as_unix_ms(), hour.client))
                        .or_default();
                    entry.0 += hour.queries;
                    entry.1 += hour.blocked;
                }
                if self.queries.len() > MAX_BACKLOG_QUERIES {
                    let excess = self.queries.len() - MAX_BACKLOG_QUERIES;
                    self.queries.drain(..excess);
                    self.dropped += u64::try_from(excess).unwrap_or(u64::MAX);
                    warn!(
                        dropped = excess,
                        total_dropped = self.dropped,
                        "DNS queries dropped: the store is not accepting statistics"
                    );
                }
                self.retry_at = Some(Instant::now() + self.retry_delay);
                self.retry_delay = (self.retry_delay * 2).min(RETRY_MAX);
                false
            }
        }
    }
}

async fn run<L, S>(
    engine: Engine<L>,
    repo: S,
    config: DnsStatsConfig,
    mut stats: Stats,
    mut rx: mpsc::Receiver<Line>,
) where
    L: NodeLink,
    S: DnsQueryRepo + RevisionRepo,
{
    let clock = Arc::clone(&engine.context().clock);
    let mut flush = tokio::time::interval(config.flush_every);
    let mut refresh = tokio::time::interval(config.refresh_every);
    let mut prune = tokio::time::interval(config.prune_every);
    for timer in [&mut flush, &mut refresh, &mut prune] {
        timer.set_missed_tick_behavior(MissedTickBehavior::Delay);
    }
    loop {
        let retry = stats.retry_at;
        tokio::select! {
            line = rx.recv() => match line {
                Some(line) => stats.take(&line),
                None => break,
            },
            _ = flush.tick() => {
                let before = clock.now().saturating_sub(config.answer_within);
                let expired = stats.pairing.expire(before);
                stats.count(expired);
                stats.store(&repo, false).await;
            }
            _ = refresh.tick() => {
                stats.refresh_clients(&engine);
                match repo.head_revision().await {
                    Ok(Some(head)) => stats.pairing.set_local_domain(&head.config.site.domain),
                    Ok(None) => {}
                    Err(err) => warn!(%err, "cannot read the site's local domain"),
                }
                let watched: Vec<NodeId> = engine.all().into_iter().map(|(node, _)| node).collect();
                stats.pairing.retain(|(node, _)| watched.contains(node));
            }
            _ = prune.tick() => prune_old(&repo, clock.now(), config).await,
            () = async {
                match retry {
                    Some(at) => tokio::time::sleep_until(at).await,
                    None => std::future::pending().await,
                }
            } => {
                stats.store(&repo, false).await;
            }
        }
    }
    let expired = stats.pairing.expire(Timestamp::from_unix_ms(i64::MAX));
    stats.count(expired);
    for attempt in 0..3u32 {
        if stats.store(&repo, true).await {
            break;
        }
        if attempt < 2 {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}

async fn prune_old<S: DnsQueryRepo>(repo: &S, now: Timestamp, config: DnsStatsConfig) {
    let Some(queries_before) = config.clock_guard.prune_before(now, config.keep_queries) else {
        warn!(%now, "clock is implausible; skipping the DNS query prune");
        return;
    };
    let Some(hours_before) = config.clock_guard.prune_before(now, config.keep_hours) else {
        return;
    };
    let prune = DnsPrune {
        queries_before,
        hours_before,
        max_rows: config.max_queries,
        max_bytes: config.max_bytes,
    };
    let started = tokio::time::Instant::now();
    for _ in 0..PRUNES_PER_ROUND {
        match repo.prune_dns(prune).await {
            Ok(0) => break,
            Ok(_) => {
                if started.elapsed() >= config.prune_budget {
                    warn!("the DNS prune used its time budget; the backlog continues next round");
                    break;
                }
            }
            Err(err) => {
                warn!(%err, "cannot prune the DNS queries");
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
        time::Duration,
    };

    use uniwrt_core::Timestamp;
    use uniwrt_model::dns_queries::{DnsClientTotal, DnsHour, DnsHourTotal, DnsQuery, DomainCount};
    use uniwrt_store::{DnsPrune, DnsQueryFilter, DnsQueryRepo, DnsTotals};

    use super::{DnsStatsConfig, prune_old};

    #[derive(Clone)]
    struct AlwaysWork {
        calls: Arc<AtomicUsize>,
    }

    #[allow(clippy::unused_async_trait_impl)]
    impl DnsQueryRepo for AlwaysWork {
        async fn record_dns(
            &self,
            _queries: Vec<DnsQuery>,
            _hours: Vec<DnsHour>,
        ) -> uniwrt_store::Result<()> {
            Ok(())
        }

        async fn dns_queries(
            &self,
            _filter: DnsQueryFilter,
            _before: Option<(Timestamp, i64)>,
            _limit: usize,
        ) -> uniwrt_store::Result<Vec<(i64, DnsQuery)>> {
            Ok(Vec::new())
        }

        async fn dns_totals(&self, _since: Timestamp) -> uniwrt_store::Result<DnsTotals> {
            Ok(DnsTotals {
                hours: Vec::<DnsHourTotal>::new(),
                clients: Vec::<DnsClientTotal>::new(),
            })
        }

        async fn dns_top_domains(
            &self,
            _since: Timestamp,
            _blocked: bool,
            _limit: usize,
        ) -> uniwrt_store::Result<Vec<DomainCount>> {
            Ok(Vec::new())
        }

        async fn dns_hours(&self, _since: Timestamp) -> uniwrt_store::Result<Vec<DnsHour>> {
            Ok(Vec::new())
        }

        async fn dns_hours_for(
            &self,
            _client: &str,
            _since: Timestamp,
        ) -> uniwrt_store::Result<Vec<DnsHour>> {
            Ok(Vec::new())
        }

        async fn prune_dns(&self, _prune: DnsPrune) -> uniwrt_store::Result<usize> {
            self.calls.fetch_add(1, Ordering::Relaxed);
            Ok(1)
        }
    }

    #[tokio::test]
    async fn a_prune_round_respects_its_time_budget() {
        let calls = Arc::new(AtomicUsize::new(0));
        let repo = AlwaysWork {
            calls: Arc::clone(&calls),
        };
        prune_old(
            &repo,
            Timestamp::from_unix_secs(1_800_000_000),
            DnsStatsConfig {
                prune_budget: Duration::ZERO,
                ..DnsStatsConfig::default()
            },
        )
        .await;
        assert_eq!(calls.load(Ordering::Relaxed), 1);
    }

    #[derive(Clone)]
    struct FlakyDns {
        fail: Arc<AtomicUsize>,
        batches: Arc<std::sync::Mutex<Vec<(usize, usize)>>>,
    }

    #[allow(clippy::unused_async_trait_impl)]
    impl DnsQueryRepo for FlakyDns {
        async fn record_dns(
            &self,
            queries: Vec<DnsQuery>,
            hours: Vec<DnsHour>,
        ) -> uniwrt_store::Result<()> {
            if self
                .fail
                .try_update(Ordering::SeqCst, Ordering::SeqCst, |left| {
                    left.checked_sub(1)
                })
                .is_ok()
            {
                return Err(uniwrt_store::Error::VaultLocked);
            }
            self.batches
                .lock()
                .unwrap()
                .push((queries.len(), hours.len()));
            Ok(())
        }

        async fn dns_queries(
            &self,
            _filter: DnsQueryFilter,
            _before: Option<(Timestamp, i64)>,
            _limit: usize,
        ) -> uniwrt_store::Result<Vec<(i64, DnsQuery)>> {
            Ok(Vec::new())
        }

        async fn dns_totals(&self, _since: Timestamp) -> uniwrt_store::Result<DnsTotals> {
            Ok(DnsTotals {
                hours: Vec::<DnsHourTotal>::new(),
                clients: Vec::<DnsClientTotal>::new(),
            })
        }

        async fn dns_top_domains(
            &self,
            _since: Timestamp,
            _blocked: bool,
            _limit: usize,
        ) -> uniwrt_store::Result<Vec<DomainCount>> {
            Ok(Vec::new())
        }

        async fn dns_hours(&self, _since: Timestamp) -> uniwrt_store::Result<Vec<DnsHour>> {
            Ok(Vec::new())
        }

        async fn dns_hours_for(
            &self,
            _client: &str,
            _since: Timestamp,
        ) -> uniwrt_store::Result<Vec<DnsHour>> {
            Ok(Vec::new())
        }

        async fn prune_dns(&self, _prune: DnsPrune) -> uniwrt_store::Result<usize> {
            Ok(0)
        }
    }

    #[tokio::test]
    async fn a_transient_store_error_keeps_the_dns_batch_for_retry() {
        use std::collections::HashMap;

        use uniwrt_model::dns_queries::{Outcome, Pairing};

        use super::{MAX_BACKLOG_QUERIES, RETRY_MIN, Stats};

        let fail = Arc::new(AtomicUsize::new(1));
        let batches = Arc::new(std::sync::Mutex::new(Vec::new()));
        let repo = FlakyDns {
            fail: Arc::clone(&fail),
            batches: Arc::clone(&batches),
        };
        let mut stats = Stats {
            pairing: Pairing::new("lan"),
            macs: HashMap::new(),
            queries: Vec::new(),
            hours: HashMap::new(),
            retry_at: None,
            retry_delay: RETRY_MIN,
            dropped: 0,
        };
        let at = Timestamp::from_unix_secs(1_800_000_000);
        let query = DnsQuery {
            at,
            client: "10.0.0.5".parse().unwrap(),
            mac: None,
            qtype: "A".to_owned(),
            domain: "example.com".to_owned(),
            outcome: Outcome::Forwarded,
        };
        let hour = at.as_unix_ms().div_euclid(3_600_000) * 3_600_000;
        stats.queries.push(query);
        stats.hours.insert((hour, "10.0.0.5".to_owned()), (1, 0));
        assert!(!stats.store(&repo, false).await);
        assert_eq!(stats.queries.len(), 1);
        assert_eq!(stats.hours.len(), 1);
        assert!(stats.retry_at.is_some());
        assert!(stats.store(&repo, true).await);
        assert_eq!(stats.queries.len(), 0);
        assert_eq!(stats.hours.len(), 0);
        assert_eq!(*batches.lock().unwrap(), [(1, 1)]);
        assert_eq!(MAX_BACKLOG_QUERIES, 65_536);
    }
}
