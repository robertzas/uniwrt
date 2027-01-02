//! The package feed mirror (features/lifecycle.md, Offline packages; D-147):
//!
//! - `GET /api/v1/feeds`: its settings and what it holds ([`FeedsView`]).
//! - `PUT /api/v1/feeds/settings` (admins): the settings ([`MirrorSettings`]), in force at once;
//!   the view. Audited.
//! - `POST /api/v1/feeds/refresh` (admins): every index asked for again now (conditionally);
//!   202 with the view, or 409 while the mirror is off. Audited.
//! - `GET /feeds/{*path}` ([`feed_files`]), without a session, on the HTTPS listener: what a
//!   node's package manager fetches, a planned feed's index or a package it lists (plain text
//!   404 for anything else, 502 when upstream can't give it now). Nodes check the feeds'
//!   signatures, so the controller's certificate isn't checked by them. Because it is
//!   unauthenticated it only answers adopted nodes' addresses and loopback (`127.0.0.1`/`::1`),
//!   rate-limits each client, and bounds the mirror's package cache and remembered requests.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, ToSocketAddrs as _},
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use axum::{
    Json, Router,
    body::{Body, Bytes},
    extract::State,
    http::{StatusCode, header},
    response::{IntoResponse as _, Response},
};
use serde::Serialize;
use tokio::{io::AsyncReadExt as _, sync::broadcast::error::TryRecvError, time::Instant};
use ts_rs::TS;
use uniwrt_core::{NodeId, client_key};
use uniwrt_engine::FeedMirrorError;
use uniwrt_feeds::{ServeError, Served};
use uniwrt_model::{
    facts::{InterfaceFacts, NodeFacts},
    feeds::{MirrorSettings, MirrorStatus},
    user::AuditAction,
};
use uniwrt_node::proto::ops::Set;
use uniwrt_store::{FactsRepo as _, NodeRepo as _, SettingsRepo as _};

use crate::{
    Api, ApiError, ApiResult, Client, CurrentUser,
    alerts::{admin, audit},
    extract::{ApiJson, ApiPath},
};

/// The mirror's settings, and what it holds.
#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct FeedsView {
    pub settings: MirrorSettings,
    #[serde(flatten)]
    #[ts(flatten)]
    pub status: MirrorStatus,
}

fn view(feeds: &uniwrt_engine::FeedMirror) -> FeedsView {
    FeedsView {
        settings: feeds.settings(),
        status: feeds.status(),
    }
}

fn stopped(err: &FeedMirrorError) -> ApiError {
    match err {
        FeedMirrorError::Off => ApiError::Conflict(err.to_string()),
        FeedMirrorError::Stopped => ApiError::Unavailable(err.to_string()),
    }
}

pub(crate) async fn get_view(
    State(api): State<Api>,
    _user: CurrentUser,
) -> ApiResult<Json<FeedsView>> {
    Ok(Json(view(api.feeds()?)))
}

pub(crate) async fn put_settings(
    State(api): State<Api>,
    user: CurrentUser,
    client: Client,
    ApiJson(settings): ApiJson<MirrorSettings>,
) -> ApiResult<Json<FeedsView>> {
    admin(&user, "change the feed mirror")?;
    let feeds = api.feeds()?;
    let previous = api.store().setting(MirrorSettings::KEY).await?;
    let value = serde_json::to_value(settings)
        .map_err(|err| ApiError::Internal(format!("cannot encode the settings: {err}")))?;
    api.store().put_setting(MirrorSettings::KEY, value).await?;
    if let Err(err) = feeds.reload().await {
        restore_settings(&api, previous).await;
        return Err(stopped(&err));
    }
    let detail = format!(
        "set the feed mirror {}{}",
        if settings.enabled { "on" } else { "off" },
        if settings.whole_feeds {
            ", keeping whole feeds"
        } else {
            ""
        }
    );
    if let Err(err) = audit(&api, &user, &client, AuditAction::Packages, detail).await {
        restore_settings(&api, previous).await;
        return Err(err);
    }
    Ok(Json(view(feeds)))
}

/// Puts back the mirror settings saved before a failed reload/audit and reloads the mirror.
async fn restore_settings(api: &Api, previous: Option<serde_json::Value>) {
    let value = previous
        .or_else(|| serde_json::to_value(MirrorSettings::default()).ok())
        .unwrap_or_default();
    if let Err(err) = api.store().put_setting(MirrorSettings::KEY, value).await {
        tracing::warn!(%err, "cannot restore the feed mirror settings after a failure");
        return;
    }
    if let Ok(feeds) = api.feeds()
        && let Err(err) = feeds.reload().await
    {
        tracing::warn!(%err, "cannot reload the feed mirror after restoring its settings");
    }
}

pub(crate) async fn refresh(
    State(api): State<Api>,
    user: CurrentUser,
    client: Client,
) -> ApiResult<(StatusCode, Json<FeedsView>)> {
    admin(&user, "refresh the feed mirror")?;
    let feeds = api.feeds()?;
    feeds.refresh().await.map_err(|err| stopped(&err))?;
    let detail = "refreshed the feed mirror".to_owned();
    audit(&api, &user, &client, AuditAction::Packages, detail).await?;
    Ok((StatusCode::ACCEPTED, Json(view(feeds))))
}

pub(crate) fn routes() -> Router<Api> {
    use axum::routing::{get, post, put};
    Router::new()
        .route("/v1/feeds", get(get_view))
        .route("/v1/feeds/settings", put(put_settings))
        .route("/v1/feeds/refresh", post(refresh))
}

/// The nodes' route to the mirror, to serve at the root of the HTTPS listener.
///
/// It is unauthenticated (a node's package manager has no session), so it only answers clients
/// whose address belongs to an adopted node (its management address or one of its interfaces'
/// addresses) or is loopback (`127.0.0.1` or `::1`), limits each client to [`FEED_RATE_LIMIT`]
/// requests per [`RATE_WINDOW`], and the mirror itself bounds its package cache (LRU eviction)
/// and remembered requested names.
pub fn feed_files(api: Api) -> Router {
    Router::new()
        .route("/feeds/{*path}", axum::routing::get(serve))
        .with_state(FeedState {
            api,
            gate: Arc::new(FeedGate::default()),
        })
}

/// How many package requests one client may make in [`RATE_WINDOW`]. A package installation
/// fetches its packages and their dependencies in a short burst, so the window is generous.
const FEED_RATE_LIMIT: usize = 600;
const RATE_WINDOW: Duration = Duration::from_mins(1);
/// The most clients tracked by the limiter before the least recently active is dropped.
const RATE_TRACKED: usize = 1024;
/// How long the adopted nodes' addresses (with loopback) are cached before the store is read
/// again.
const ADDRESS_TTL: Duration = Duration::from_secs(10);
/// How long past [`ADDRESS_TTL`] a cached set may still be served while background refreshes
/// fail; after this the gate answers 503 instead of trusting an unbounded stale allowlist.
const STALE_GRACE: Duration = Duration::from_secs(30);
/// How long resolving all adopted nodes' hostnames may take, together.
const RESOLVE_TIMEOUT: Duration = Duration::from_millis(500);
/// The longest `/feeds/…` path served; a real feed file path is far shorter.
const MAX_PATH: usize = 1024;

#[derive(Clone)]
struct FeedState {
    api: Api,
    gate: Arc<FeedGate>,
}

struct FeedGate {
    rate: Mutex<RateState>,
    addresses: tokio::sync::RwLock<Option<CachedAddresses>>,
    /// Bumped whenever the address set is invalidated, so a load started before the change
    /// cannot install its stale result afterwards.
    generation: AtomicU64,
    /// Serializes refreshing the address set; a stale set is served while it runs.
    refresh: Arc<tokio::sync::Mutex<()>>,
    /// Engine events that can change the address set, subscribed on the first request.
    watch: Mutex<Option<EventWatch>>,
    #[cfg(test)]
    load_gate: Mutex<Option<(Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)>>,
}

struct EventWatch {
    fleet: tokio::sync::broadcast::Receiver<uniwrt_engine::Event>,
    nodes: tokio::sync::broadcast::Receiver<NodeId>,
}

impl Default for FeedGate {
    fn default() -> Self {
        Self {
            rate: Mutex::default(),
            addresses: tokio::sync::RwLock::new(None),
            generation: AtomicU64::new(0),
            refresh: Arc::new(tokio::sync::Mutex::new(())),
            watch: Mutex::default(),
            #[cfg(test)]
            load_gate: Mutex::default(),
        }
    }
}

#[derive(Clone)]
struct CachedAddresses {
    at: Instant,
    addresses: Arc<HashSet<IpAddr>>,
}

#[derive(Default)]
struct RateState {
    clients: HashMap<IpAddr, VecDeque<Instant>>,
}

impl FeedGate {
    /// Counts one request from `ip`, or says how long to wait before trying again.
    fn allow_request(&self, ip: IpAddr) -> Result<(), Duration> {
        let now = Instant::now();
        let key = client_key(ip);
        let mut state = self.rate.lock().unwrap_or_else(PoisonError::into_inner);
        if !state.clients.contains_key(&key) && state.clients.len() >= RATE_TRACKED {
            let oldest = state
                .clients
                .iter()
                .min_by_key(|(_, queue)| queue.back().copied())
                .map(|(key, _)| *key);
            if let Some(oldest) = oldest {
                state.clients.remove(&oldest);
            }
        }
        let queue = state.clients.entry(key).or_default();
        while queue
            .front()
            .is_some_and(|at| now.duration_since(*at) >= RATE_WINDOW)
        {
            queue.pop_front();
        }
        if queue.len() >= FEED_RATE_LIMIT {
            let wait = queue.front().map_or(RATE_WINDOW, |oldest| {
                RATE_WINDOW.saturating_sub(now.duration_since(*oldest))
            });
            return Err(wait.max(Duration::from_millis(1)));
        }
        queue.push_back(now);
        Ok(())
    }

    /// Drops the cached addresses when the engine announces a change that can move or remove a
    /// node's addresses (interfaces facts, a node removed, a node record changed), so those
    /// changes take effect at once instead of waiting for [`ADDRESS_TTL`].
    async fn note_changes(&self, api: &Api) {
        let changed = {
            let mut slot = self.watch.lock().unwrap_or_else(PoisonError::into_inner);
            if slot.is_none() {
                *slot = Some(EventWatch {
                    fleet: api.fleet().subscribe(),
                    nodes: api.node_changes(),
                });
            }
            let watch = slot.as_mut().expect("the address watcher is set");
            let mut invalidated = false;
            loop {
                match watch.fleet.try_recv() {
                    Ok(uniwrt_engine::Event::Facts { changed, .. })
                        if changed.is_empty() || changed.contains(&Set::Interfaces) =>
                    {
                        invalidated = true;
                    }
                    Ok(uniwrt_engine::Event::Removed { .. }) | Err(TryRecvError::Lagged(_)) => {
                        invalidated = true;
                    }
                    Ok(_) => {}
                    Err(TryRecvError::Empty | TryRecvError::Closed) => break,
                }
            }
            while let Ok(_) | Err(TryRecvError::Lagged(_)) = watch.nodes.try_recv() {
                invalidated = true;
            }
            invalidated
        };
        if changed {
            let mut addresses = self.addresses.write().await;
            self.generation.fetch_add(1, Ordering::AcqRel);
            *addresses = None;
        }
    }

    /// Loads the adopted nodes' addresses, with a test gate after the load so races between a
    /// load and an invalidation can be exercised deterministically.
    async fn load_addresses(&self, api: &Api) -> Result<HashSet<IpAddr>, uniwrt_store::Error> {
        let addresses = load_node_addresses(api).await?;
        #[cfg(test)]
        {
            let gate = self
                .load_gate
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take();
            if let Some((entered, release)) = gate {
                entered.notify_one();
                release.notified().await;
            }
        }
        Ok(addresses)
    }

    /// The addresses of the adopted nodes and loopback, cached for [`ADDRESS_TTL`]. A stale
    /// set is served while a refresh runs in the background only up to [`STALE_GRACE`]; after
    /// that a refresh is awaited and failures fail closed (503 at the route). The store/DNS work
    /// never holds the cache lock, and only one refresh runs at a time.
    async fn node_addresses(
        self: &Arc<Self>,
        api: &Api,
    ) -> Result<Arc<HashSet<IpAddr>>, uniwrt_store::Error> {
        self.note_changes(api).await;
        let cached = self.addresses.read().await.clone();
        if let Some(cached) = cached {
            let age = cached.at.elapsed();
            if age < ADDRESS_TTL {
                return Ok(cached.addresses);
            }
            if age < ADDRESS_TTL + STALE_GRACE {
                if let Ok(guard) = Arc::clone(&self.refresh).try_lock_owned() {
                    let generation = self.generation.load(Ordering::Acquire);
                    let gate = Arc::clone(self);
                    let api = api.clone();
                    tokio::spawn(async move {
                        let _guard = guard;
                        match gate.load_addresses(&api).await {
                            Ok(addresses) => {
                                let mut cached = gate.addresses.write().await;
                                // An invalidation while loading means this result may include a
                                // removed node or old interface: don't install it.
                                if gate.generation.load(Ordering::Acquire) == generation {
                                    *cached = Some(CachedAddresses {
                                        at: Instant::now(),
                                        addresses: Arc::new(addresses),
                                    });
                                }
                            }
                            Err(err) => tracing::warn!(
                                %err,
                                "cannot refresh the adopted nodes' addresses for the feed mirror"
                            ),
                        }
                    });
                }
                return Ok(cached.addresses);
            }
        }
        let guard = Arc::clone(&self.refresh).lock_owned().await;
        if let Some(cached) = self.addresses.read().await.clone()
            && cached.at.elapsed() < ADDRESS_TTL
        {
            return Ok(cached.addresses);
        }
        let addresses = loop {
            let generation = self.generation.load(Ordering::Acquire);
            let addresses = Arc::new(self.load_addresses(api).await?);
            let mut cached = self.addresses.write().await;
            if self.generation.load(Ordering::Acquire) == generation {
                *cached = Some(CachedAddresses {
                    at: Instant::now(),
                    addresses: Arc::clone(&addresses),
                });
                break addresses;
            }
            // Invalidated while loading: leave the cache cleared and reload from the store.
            *cached = None;
            drop(cached);
        };
        drop(guard);
        Ok(addresses)
    }
}

type Resolver = Arc<dyn Fn(&str) -> std::io::Result<Vec<IpAddr>> + Send + Sync>;

fn system_resolver() -> Resolver {
    Arc::new(|host: &str| {
        (host, 0u16).to_socket_addrs().map(|addresses| {
            addresses
                .map(|address| address.ip().to_canonical())
                .collect()
        })
    })
}

/// Resolves every hostname concurrently within `timeout`, merging the results that arrived in
/// time: one slow lookup must not discard the other hostnames' addresses.
async fn resolve_hosts(hosts: Vec<String>, timeout: Duration, resolver: Resolver) -> Vec<IpAddr> {
    if hosts.is_empty() {
        return Vec::new();
    }
    let mut tasks = tokio::task::JoinSet::new();
    for host in hosts {
        let resolver = Arc::clone(&resolver);
        tasks.spawn_blocking(move || resolver(&host));
    }
    let deadline = Instant::now() + timeout;
    let mut found = Vec::new();
    loop {
        match tokio::time::timeout_at(deadline, tasks.join_next()).await {
            Ok(Some(Ok(Ok(addresses)))) => found.extend(addresses),
            Ok(Some(_)) => {}
            Ok(None) => break,
            Err(_) => {
                tasks.abort_all();
                break;
            }
        }
    }
    found
}

fn add_interfaces(addresses: &mut HashSet<IpAddr>, interfaces: &[InterfaceFacts]) {
    for interface in interfaces {
        for net in &interface.ipv4 {
            addresses.insert(IpAddr::V4(net.addr()).to_canonical());
        }
        for net in &interface.ipv6 {
            addresses.insert(IpAddr::V6(net.addr()).to_canonical());
        }
    }
}

/// Loopback, plus every adopted node's address: its management address (hostnames resolved
/// concurrently under one shared timeout) and the addresses of its interfaces. Watched nodes'
/// facts come from the engine in memory; only nodes the engine doesn't watch fall back to the
/// stored snapshot.
async fn load_node_addresses(api: &Api) -> Result<HashSet<IpAddr>, uniwrt_store::Error> {
    let store = api.store();
    let mut addresses = HashSet::new();
    addresses.insert(IpAddr::V4(Ipv4Addr::LOCALHOST));
    addresses.insert(IpAddr::V6(Ipv6Addr::LOCALHOST));
    let nodes = store.nodes().await?;
    let live: HashMap<NodeId, Arc<NodeFacts>> = api
        .fleet()
        .all()
        .into_iter()
        .filter_map(|(node, view)| view.facts.map(|facts| (node, facts)))
        .collect();
    let mut hostnames = Vec::new();
    let mut unwatched = Vec::new();
    for node in &nodes {
        let host = node.host.trim();
        if let Ok(ip) = host.parse::<IpAddr>() {
            addresses.insert(ip.to_canonical());
        } else if !host.is_empty() {
            hostnames.push(host.to_owned());
        }
        match live.get(&node.id) {
            Some(facts) => add_interfaces(&mut addresses, &facts.interfaces),
            None => unwatched.push(node.id),
        }
    }
    let facts =
        futures_util::future::join_all(unwatched.iter().map(|id| store.latest_facts(*id))).await;
    for facts in facts {
        if let Some(facts) = facts? {
            add_interfaces(&mut addresses, &facts.interfaces);
        }
    }
    hostnames.sort();
    hostnames.dedup();
    for address in resolve_hosts(hostnames, RESOLVE_TIMEOUT, system_resolver()).await {
        addresses.insert(address);
    }
    Ok(addresses)
}

async fn serve(
    State(state): State<FeedState>,
    client: Client,
    ApiPath(path): ApiPath<String>,
) -> Response {
    let text = |status: StatusCode, why: String| (status, format!("{why}\n")).into_response();
    if let Err(wait) = state.gate.allow_request(client.ip) {
        let secs = wait.as_secs() + u64::from(wait.subsec_nanos() > 0);
        return (
            StatusCode::TOO_MANY_REQUESTS,
            [(header::RETRY_AFTER, secs.to_string())],
            "Too many feed requests; try again shortly\n",
        )
            .into_response();
    }
    if path.len() > MAX_PATH {
        return text(StatusCode::NOT_FOUND, ServeError::NotFound.to_string());
    }
    let allowed = match state.gate.node_addresses(&state.api).await {
        Ok(addresses) => addresses.contains(&client.ip.to_canonical()),
        Err(err) => {
            tracing::warn!(%err, "cannot read the adopted nodes' addresses for the feed mirror");
            return text(
                StatusCode::SERVICE_UNAVAILABLE,
                "The controller cannot read its nodes; its log has the details".to_owned(),
            );
        }
    };
    if !allowed {
        return text(
            StatusCode::FORBIDDEN,
            "The feed mirror serves adopted node addresses and loopback only".to_owned(),
        );
    }
    let Ok(feeds) = state.api.feeds() else {
        return text(StatusCode::NOT_FOUND, ServeError::NotFound.to_string());
    };
    match feeds.serve(&path).await {
        Ok(Served { file, len }) => {
            let chunks = futures_util::stream::try_unfold(file, |mut file| async move {
                let mut chunk = vec![0; 64 * 1024];
                let read = file.read(&mut chunk).await?;
                chunk.truncate(read);
                Ok::<_, std::io::Error>((read > 0).then(|| (Bytes::from(chunk), file)))
            });
            (
                [
                    (header::CONTENT_TYPE, "application/octet-stream".to_owned()),
                    (header::CONTENT_LENGTH, len.to_string()),
                    (header::CACHE_CONTROL, "no-store".to_owned()),
                ],
                Body::from_stream(chunks),
            )
                .into_response()
        }
        Err(err @ ServeError::NotFound) => text(StatusCode::NOT_FOUND, err.to_string()),
        Err(ServeError::Unavailable(why)) => text(StatusCode::BAD_GATEWAY, why),
    }
}

#[cfg(test)]
#[path = "feeds_tests.rs"]
mod tests;

#[cfg(test)]
mod gate_tests {
    use std::{
        collections::HashSet,
        net::{IpAddr, Ipv4Addr},
        sync::{
            Arc, Condvar, Mutex,
            atomic::{AtomicUsize, Ordering},
        },
        time::Duration,
    };

    use super::{
        ADDRESS_TTL, CachedAddresses, FEED_RATE_LIMIT, FeedGate, Resolver, STALE_GRACE,
        resolve_hosts,
    };
    use uniwrt_store::{FactsRepo as _, NodeRepo as _};

    /// Blocks until the test releases it, with a safety timeout so a failed test can't leave a
    /// blocking thread stuck.
    #[derive(Default)]
    struct Gate {
        open: Mutex<bool>,
        changed: Condvar,
    }

    impl Gate {
        fn wait(&self) {
            let mut open = self.open.lock().unwrap();
            while !*open {
                let (guard, timeout) = self
                    .changed
                    .wait_timeout(open, Duration::from_secs(5))
                    .unwrap();
                open = guard;
                if timeout.timed_out() {
                    break;
                }
            }
        }

        fn release(&self) {
            *self.open.lock().unwrap() = true;
            self.changed.notify_all();
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_client_is_rate_limited_and_recovers_after_the_window() {
        let gate = FeedGate::default();
        let ip: IpAddr = "192.168.1.20".parse().unwrap();
        for _ in 0..FEED_RATE_LIMIT {
            assert!(gate.allow_request(ip).is_ok());
        }
        assert!(gate.allow_request(ip).is_err());
        assert!(
            gate.allow_request("192.168.1.21".parse().unwrap()).is_ok(),
            "another client is not limited"
        );
        tokio::time::advance(Duration::from_mins(1) + Duration::from_secs(1)).await;
        assert!(gate.allow_request(ip).is_ok());
    }

    #[tokio::test]
    async fn a_stale_address_cache_is_served_while_refreshing_in_the_background() {
        let demo = crate::testing::Demo::start_with(false).await;
        let gate = Arc::new(FeedGate::default());
        let fresh = gate.node_addresses(&demo.api).await.unwrap();
        assert!(fresh.contains(&IpAddr::V4(Ipv4Addr::LOCALHOST)));
        let marker: IpAddr = "192.0.2.55".parse().unwrap();
        let mut previous = (*fresh).clone();
        previous.insert(marker);
        *gate.addresses.write().await = Some(CachedAddresses {
            at: tokio::time::Instant::now() - ADDRESS_TTL - Duration::from_secs(1),
            addresses: Arc::new(previous),
        });
        let served = gate.node_addresses(&demo.api).await.unwrap();
        assert!(
            served.contains(&marker),
            "the previous set is served while a refresh runs"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn hostnames_resolve_concurrently_under_one_shared_timeout() {
        // Every lookup meets at the barrier: if they ran serially, the first would wait out
        // the timeout and the test would get no addresses at all.
        let barrier = Arc::new(std::sync::Barrier::new(4));
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&calls);
        let resolver: Resolver = Arc::new(move |host| {
            let n = counter.fetch_add(1, Ordering::AcqRel);
            let last = u8::try_from(n + 1).unwrap();
            let _ = host;
            barrier.wait();
            Ok(vec![IpAddr::V4(Ipv4Addr::new(192, 0, 2, last))])
        });
        let found = resolve_hosts(
            ["a", "b", "c", "d"].map(String::from).to_vec(),
            Duration::from_secs(5),
            Arc::clone(&resolver),
        )
        .await;
        assert_eq!(found.len(), 4);
        assert_eq!(calls.load(Ordering::Acquire), 4);

        // All lookups slow: the timeout returns nothing and releases no stale work.
        let slow_gate = Arc::new(Gate::default());
        let slow: Resolver = {
            let gate = Arc::clone(&slow_gate);
            Arc::new(move |_| {
                gate.wait();
                Ok(vec![IpAddr::V4(Ipv4Addr::new(192, 0, 2, 99))])
            })
        };
        let found = resolve_hosts(
            ["a", "b", "c"].map(String::from).to_vec(),
            Duration::from_millis(100),
            slow,
        )
        .await;
        slow_gate.release();
        assert_eq!(found, Vec::<IpAddr>::new());

        // Fast results are kept while one slow host blocks past the timeout; the slow host is
        // released only after resolve_hosts has returned, so scheduling order can't race it.
        let gate = Arc::new(Gate::default());
        let mixed: Resolver = {
            let gate = Arc::clone(&gate);
            Arc::new(move |host| {
                if host == "slow" {
                    gate.wait();
                    return Ok(vec![IpAddr::V4(Ipv4Addr::new(192, 0, 2, 99))]);
                }
                Ok(vec![IpAddr::V4(Ipv4Addr::new(192, 0, 2, 7))])
            })
        };
        let found = resolve_hosts(
            vec!["fast1".to_owned(), "slow".to_owned(), "fast2".to_owned()],
            Duration::from_secs(1),
            mixed,
        )
        .await;
        gate.release();
        assert!(
            found.contains(&"192.0.2.7".parse::<IpAddr>().unwrap()),
            "fast results are kept: {found:?}"
        );
        assert!(!found.contains(&"192.0.2.99".parse::<IpAddr>().unwrap()));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn live_facts_feed_the_allowlist_without_decoding_stored_facts() {
        let demo = crate::testing::Demo::start_with(false).await;
        let gateway = demo.ids[0];
        let hosts: HashSet<IpAddr> = demo
            .store
            .nodes()
            .await
            .unwrap()
            .iter()
            .filter_map(|node| node.host.parse::<IpAddr>().ok())
            .map(|ip| ip.to_canonical())
            .collect();
        let live: IpAddr = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let found = demo.engine.node(gateway).and_then(|view| view.facts);
                if let Some(ip) = found.and_then(|facts| {
                    facts
                        .interfaces
                        .iter()
                        .flat_map(|interface| {
                            interface
                                .ipv4
                                .iter()
                                .map(|net| IpAddr::V4(net.addr()))
                                .chain(interface.ipv6.iter().map(|net| IpAddr::V6(net.addr())))
                        })
                        .map(|ip| ip.to_canonical())
                        .find(|ip| !ip.is_loopback() && !hosts.contains(ip))
                }) {
                    return ip;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the simulator's live facts arrive");
        // Drop the stored snapshot's interfaces: the allowlist must use the engine's copy.
        demo.store
            .save_facts(gateway, &uniwrt_model::facts::NodeFacts::default())
            .await
            .unwrap();
        let gate = Arc::new(FeedGate::default());
        let addresses = gate.node_addresses(&demo.api).await.unwrap();
        assert!(
            addresses.contains(&live.to_canonical()),
            "live interface address {live} is allowed: {addresses:?}"
        );
        // A node the engine doesn't watch still falls back to its stored facts.
        let unwatched = demo
            .store
            .create_node(uniwrt_model::node::NewNode {
                name: "unwatched".to_owned(),
                mac: uniwrt_core::MacAddr::new([2, 0, 0, 0, 0, 9]),
                board_name: "x".to_owned(),
                host: "192.0.2.1".to_owned(),
                port: 22,
                role: uniwrt_model::node::NodeRole::Ap,
            })
            .await
            .unwrap();
        let stored = uniwrt_model::facts::NodeFacts {
            interfaces: vec![uniwrt_model::facts::InterfaceFacts {
                name: "lan".to_owned(),
                proto: "static".to_owned(),
                up: true,
                device: None,
                uptime_s: None,
                ipv4: vec!["192.0.2.88/24".parse().unwrap()],
                ipv6: Vec::new(),
                delegated_prefixes: Vec::new(),
                ipv4_gateway: None,
                ipv6_gateway: None,
                dns_servers: Vec::new(),
                errors: Vec::new(),
            }],
            ..uniwrt_model::facts::NodeFacts::default()
        };
        demo.store.save_facts(unwatched.id, &stored).await.unwrap();
        let gate = Arc::new(FeedGate::default());
        let addresses = gate.node_addresses(&demo.api).await.unwrap();
        assert!(addresses.contains(&"192.0.2.88".parse::<IpAddr>().unwrap()));
    }

    #[tokio::test]
    async fn node_changes_invalidate_the_address_cache_before_its_ttl() {
        let demo = crate::testing::Demo::start_with(false).await;
        let gate = Arc::new(FeedGate::default());
        let fresh = gate.node_addresses(&demo.api).await.unwrap();
        let old: IpAddr = demo.store.nodes().await.unwrap()[0]
            .host
            .parse::<IpAddr>()
            .expect("the demo node's address")
            .to_canonical();
        assert!(fresh.contains(&old));
        demo.store.delete_node(demo.ids[0]).await.unwrap();
        demo.api.node_changed(demo.ids[0]);
        let refreshed = gate.node_addresses(&demo.api).await.unwrap();
        assert!(
            !refreshed.contains(&old),
            "the removed node's address is no longer authorized before the TTL"
        );
        assert!(refreshed.contains(&IpAddr::V4(Ipv4Addr::LOCALHOST)));
    }

    #[tokio::test]
    async fn stale_addresses_are_bounded_and_fail_closed_when_refreshes_fail() {
        let demo = crate::testing::Demo::start_with(false).await;
        let gate = Arc::new(FeedGate::default());
        let fresh = gate.node_addresses(&demo.api).await.unwrap();
        let marker: IpAddr = "192.0.2.55".parse().unwrap();
        let mut previous = (*fresh).clone();
        previous.insert(marker);
        demo.store.close().await;
        // Within the grace window a stale set is still served while refresh fails.
        *gate.addresses.write().await = Some(CachedAddresses {
            at: tokio::time::Instant::now() - ADDRESS_TTL - Duration::from_secs(1),
            addresses: Arc::new(previous.clone()),
        });
        let stale = gate.node_addresses(&demo.api).await.unwrap();
        assert!(stale.contains(&marker));
        // Past it, the failed refresh fails closed (the route answers 503) instead of trusting
        // the stale allowlist forever.
        *gate.addresses.write().await = Some(CachedAddresses {
            at: tokio::time::Instant::now() - ADDRESS_TTL - STALE_GRACE - Duration::from_secs(1),
            addresses: Arc::new(previous),
        });
        assert!(gate.node_addresses(&demo.api).await.is_err());
    }

    #[tokio::test]
    async fn a_refresh_drops_the_addresses_of_removed_nodes() {
        let demo = crate::testing::Demo::start_with(false).await;
        let gate = Arc::new(FeedGate::default());
        let fresh = gate.node_addresses(&demo.api).await.unwrap();
        let old: IpAddr = demo.store.nodes().await.unwrap()[0]
            .host
            .parse()
            .expect("the demo node's address");
        assert!(fresh.contains(&old.to_canonical()));
        demo.store.delete_node(demo.ids[0]).await.unwrap();
        // Expire the cache past the stale grace so the next read rebuilds from the store.
        *gate.addresses.write().await = Some(CachedAddresses {
            at: tokio::time::Instant::now() - ADDRESS_TTL - STALE_GRACE - Duration::from_secs(1),
            addresses: fresh,
        });
        let refreshed = gate.node_addresses(&demo.api).await.unwrap();
        assert!(
            !refreshed.contains(&old.to_canonical()),
            "the removed node's address is no longer authorized: {refreshed:?}"
        );
        assert!(refreshed.contains(&IpAddr::V4(Ipv4Addr::LOCALHOST)));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_invalidation_during_a_background_refresh_is_not_overwritten() {
        let demo = crate::testing::Demo::start_with(false).await;
        let gate = Arc::new(FeedGate::default());
        let fresh = gate.node_addresses(&demo.api).await.unwrap();
        let old: IpAddr = demo.store.nodes().await.unwrap()[0]
            .host
            .parse::<IpAddr>()
            .expect("the demo node's address")
            .to_canonical();
        assert!(fresh.contains(&old));
        *gate.addresses.write().await = Some(CachedAddresses {
            at: tokio::time::Instant::now() - ADDRESS_TTL - Duration::from_secs(1),
            addresses: fresh,
        });
        let entered = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        *gate.load_gate.lock().unwrap() = Some((Arc::clone(&entered), Arc::clone(&release)));
        let served = {
            let gate = Arc::clone(&gate);
            let api = demo.api.clone();
            tokio::spawn(async move { gate.node_addresses(&api).await })
        };
        tokio::time::timeout(Duration::from_secs(5), entered.notified())
            .await
            .expect("the background load reached the gate");
        demo.store.delete_node(demo.ids[0]).await.unwrap();
        demo.api.node_changed(demo.ids[0]);
        gate.note_changes(&demo.api).await;
        assert!(
            gate.addresses.read().await.is_none(),
            "invalidation clears the cached set"
        );
        release.notify_one();
        let served = served.await.unwrap().unwrap();
        assert!(served.contains(&old));
        // Let the background task run past its gate; its stale result must not be installed.
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(
            gate.addresses.read().await.is_none(),
            "the stale background refresh was not installed"
        );
        let refreshed = gate.node_addresses(&demo.api).await.unwrap();
        assert!(
            !refreshed.contains(&old),
            "the removed node's address is no longer authorized: {refreshed:?}"
        );
        assert!(refreshed.contains(&IpAddr::V4(Ipv4Addr::LOCALHOST)));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_invalidation_during_a_foreground_refresh_reloads_the_allowlist() {
        let demo = crate::testing::Demo::start_with(false).await;
        let old: IpAddr = demo.store.nodes().await.unwrap()[0]
            .host
            .parse::<IpAddr>()
            .expect("the demo node's address")
            .to_canonical();
        let gate = Arc::new(FeedGate::default());
        let entered = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        *gate.load_gate.lock().unwrap() = Some((Arc::clone(&entered), Arc::clone(&release)));
        let load = {
            let gate = Arc::clone(&gate);
            let api = demo.api.clone();
            tokio::spawn(async move { gate.node_addresses(&api).await })
        };
        tokio::time::timeout(Duration::from_secs(5), entered.notified())
            .await
            .expect("the foreground load reached the gate");
        demo.store.delete_node(demo.ids[0]).await.unwrap();
        demo.api.node_changed(demo.ids[0]);
        gate.note_changes(&demo.api).await;
        release.notify_one();
        let refreshed = load.await.unwrap().unwrap();
        assert!(
            !refreshed.contains(&old),
            "the stale foreground load was not returned: {refreshed:?}"
        );
        assert!(refreshed.contains(&IpAddr::V4(Ipv4Addr::LOCALHOST)));
        let cached = gate.addresses.read().await.clone().expect("fresh cache");
        assert!(!cached.addresses.contains(&old));
    }
}
