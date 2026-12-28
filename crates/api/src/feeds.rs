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
    sync::{Arc, Mutex, PoisonError},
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
use tokio::{io::AsyncReadExt as _, time::Instant};
use ts_rs::TS;
use uniwrt_core::client_key;
use uniwrt_engine::FeedMirrorError;
use uniwrt_feeds::{ServeError, Served};
use uniwrt_model::{
    feeds::{MirrorSettings, MirrorStatus},
    user::AuditAction,
};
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
    let value = serde_json::to_value(settings)
        .map_err(|err| ApiError::Internal(format!("cannot encode the settings: {err}")))?;
    api.store().put_setting(MirrorSettings::KEY, value).await?;
    feeds.reload().await.map_err(|err| stopped(&err))?;
    let detail = format!(
        "set the feed mirror {}{}",
        if settings.enabled { "on" } else { "off" },
        if settings.whole_feeds {
            ", keeping whole feeds"
        } else {
            ""
        }
    );
    audit(&api, &user, &client, AuditAction::Packages, detail).await?;
    Ok(Json(view(feeds)))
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
    /// Serializes refreshing the address set; a stale set is served while it runs.
    refresh: Arc<tokio::sync::Mutex<()>>,
}

impl Default for FeedGate {
    fn default() -> Self {
        Self {
            rate: Mutex::default(),
            addresses: tokio::sync::RwLock::new(None),
            refresh: Arc::new(tokio::sync::Mutex::new(())),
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

    /// The addresses of the adopted nodes and loopback, cached for [`ADDRESS_TTL`]. A stale
    /// set is served while a refresh runs in the background only up to [`STALE_GRACE`]; after
    /// that a refresh is awaited and failures fail closed (503 at the route). The store/DNS work
    /// never holds the cache lock, and only one refresh runs at a time.
    async fn node_addresses(
        self: &Arc<Self>,
        api: &Api,
    ) -> Result<Arc<HashSet<IpAddr>>, uniwrt_store::Error> {
        let cached = self.addresses.read().await.clone();
        if let Some(cached) = cached {
            let age = cached.at.elapsed();
            if age < ADDRESS_TTL {
                return Ok(cached.addresses);
            }
            if age < ADDRESS_TTL + STALE_GRACE {
                if let Ok(guard) = Arc::clone(&self.refresh).try_lock_owned() {
                    let gate = Arc::clone(self);
                    let api = api.clone();
                    tokio::spawn(async move {
                        let _guard = guard;
                        match load_node_addresses(&api).await {
                            Ok(addresses) => {
                                *gate.addresses.write().await = Some(CachedAddresses {
                                    at: Instant::now(),
                                    addresses: Arc::new(addresses),
                                });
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
        let addresses = Arc::new(load_node_addresses(api).await?);
        *self.addresses.write().await = Some(CachedAddresses {
            at: Instant::now(),
            addresses: Arc::clone(&addresses),
        });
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

/// Loopback, plus every adopted node's address: its management address (hostnames resolved
/// concurrently under one shared timeout) and the addresses of its interfaces.
async fn load_node_addresses(api: &Api) -> Result<HashSet<IpAddr>, uniwrt_store::Error> {
    let store = api.store();
    let mut addresses = HashSet::new();
    addresses.insert(IpAddr::V4(Ipv4Addr::LOCALHOST));
    addresses.insert(IpAddr::V6(Ipv6Addr::LOCALHOST));
    let nodes = store.nodes().await?;
    let facts =
        futures_util::future::join_all(nodes.iter().map(|node| store.latest_facts(node.id))).await;
    let mut hostnames = Vec::new();
    for (node, facts) in nodes.iter().zip(facts) {
        let host = node.host.trim();
        if let Ok(ip) = host.parse::<IpAddr>() {
            addresses.insert(ip.to_canonical());
        } else if !host.is_empty() {
            hostnames.push(host.to_owned());
        }
        if let Some(facts) = facts? {
            for interface in &facts.interfaces {
                for net in &interface.ipv4 {
                    addresses.insert(IpAddr::V4(net.addr()).to_canonical());
                }
                for net in &interface.ipv6 {
                    addresses.insert(IpAddr::V6(net.addr()).to_canonical());
                }
            }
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
        net::{IpAddr, Ipv4Addr},
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
        time::Duration,
    };

    use super::{
        ADDRESS_TTL, CachedAddresses, FEED_RATE_LIMIT, FeedGate, Resolver, STALE_GRACE,
        resolve_hosts,
    };
    use uniwrt_store::NodeRepo as _;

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
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&calls);
        let resolver: Resolver = Arc::new(move |host| {
            let n = counter.fetch_add(1, Ordering::AcqRel);
            std::thread::sleep(Duration::from_millis(100));
            let last = u8::try_from(n + 1).unwrap();
            let _ = host;
            Ok(vec![IpAddr::V4(Ipv4Addr::new(192, 0, 2, last))])
        });
        let started = std::time::Instant::now();
        let found = resolve_hosts(
            ["a", "b", "c", "d"].map(String::from).to_vec(),
            Duration::from_secs(2),
            Arc::clone(&resolver),
        )
        .await;
        assert_eq!(found.len(), 4);
        assert!(
            started.elapsed() < Duration::from_millis(350),
            "four 100 ms lookups ran together, not serially: {:?}",
            started.elapsed()
        );
        assert_eq!(calls.load(Ordering::Acquire), 4);

        let slow: Resolver = Arc::new(|_| {
            std::thread::sleep(Duration::from_millis(150));
            Ok(Vec::new())
        });
        let started = std::time::Instant::now();
        let found = resolve_hosts(
            ["a", "b", "c"].map(String::from).to_vec(),
            Duration::from_millis(30),
            slow,
        )
        .await;
        assert_eq!(found, Vec::<IpAddr>::new());
        assert!(started.elapsed() < Duration::from_millis(120));

        // One slow hostname must not discard the addresses of the fast ones that finished.
        let mixed: Resolver = Arc::new(|host| {
            if host == "slow" {
                std::thread::sleep(Duration::from_millis(150));
            } else {
                std::thread::sleep(Duration::from_millis(10));
            }
            let last = if host == "slow" { 99 } else { 7 };
            Ok(vec![IpAddr::V4(Ipv4Addr::new(192, 0, 2, last))])
        });
        let found = resolve_hosts(
            vec!["fast1".to_owned(), "slow".to_owned(), "fast2".to_owned()],
            Duration::from_millis(40),
            mixed,
        )
        .await;
        assert!(
            found.contains(&"192.0.2.7".parse::<IpAddr>().unwrap()),
            "fast results are kept: {found:?}"
        );
        assert!(!found.contains(&"192.0.2.99".parse::<IpAddr>().unwrap()));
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
}
