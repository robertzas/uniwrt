//! Test support: an API over a temporary store (its jobs reach nodes over SSH, or nothing
//! without a dial), and [`Demo`], the simulated fleet adopted into one with an admin logged in,
//! served over the router or a loopback socket.

mod h2;

use std::{net::SocketAddr, sync::Arc, time::Duration};

use axum::{
    Router,
    body::{self, Body},
    extract::Request,
    http::{Method, StatusCode, header},
    middleware::{self, Next},
    response::Response,
};
use serde_json::{Value, json};
use tower::ServiceExt as _;
use uniwrt_core::{Clock, NodeId, SystemClock};
use uniwrt_engine::{
    AlertEngine, Alerts, AlertsConfig, Bans, BansConfig, ClientBans, DriftConfig, DriftWatch,
    Drifts, Engine, EngineConfig, Fleet, LogRecorder, LogsConfig, Notifications, Notify,
    NotifyConfig, Rf, RfConfig, RfScanner,
};
use uniwrt_jobs::{BoxFuture, Dial, Jobs, JobsConfig, SshDial, Watch};
use uniwrt_metrics::Retention;
use uniwrt_model::{
    facts::NodeFacts,
    node::{NewNode, Node},
};
use uniwrt_node::{ControllerKey, HostKey, SshConfig};
use uniwrt_notify::Sender;
use uniwrt_sim::{SimConfig, SimFleet, SimLink};
use uniwrt_store::{MasterKey, NodeRepo as _, Store, Vault};

use crate::{Api, ApiConfig, BuildInfo, Certificate, Client, PasswordCost, TlsInfo, router};

/// The host the test clients address, and the origin of their pages.
pub(crate) const HOST: &str = "uniwrt.lan:8443";
pub(crate) use h2::connect_h2;

pub(crate) const ORIGIN: &str = "https://uniwrt.lan:8443";
pub(crate) const PASSWORD: &str = "correct horse battery";

pub(crate) struct FakeCertificate;

impl Certificate for FakeCertificate {
    fn info(&self) -> TlsInfo {
        TlsInfo {
            ca_name: "uniwrt local CA test".into(),
            ca_sha256: "AA".into(),
            ca_not_after: "2036-10-29T00:00:00Z".into(),
            names: vec!["uniwrt.lan".into()],
            not_after: "2027-12-01T00:00:00Z".into(),
        }
    }

    fn ca_pem(&self) -> String {
        "-----BEGIN CERTIFICATE-----\n".into()
    }
}

/// An API at the cheapest password cost, whose jobs reach nodes over SSH.
pub(crate) async fn api(store: Store, fleet: Arc<dyn Fleet>, clock: Arc<dyn Clock>) -> Api {
    let dial = SshDial {
        config: SshConfig {
            connect_timeout: Duration::from_secs(2),
            ..SshConfig::default()
        },
        via: None,
    };
    api_with(store, fleet, clock, Some(Arc::new(dial))).await
}

/// Logs `admin` in; returns the session cookie, `name=value`.
pub(crate) async fn login(api: &Api) -> String {
    let login = json!({ "username": "admin", "password": PASSWORD });
    let res = router_send(api, post("/v1/auth/login", &login, None)).await;
    assert_eq!(res.status(), StatusCode::OK);
    let set = res.headers()[header::SET_COOKIE].to_str().unwrap();
    set.split(';').next().unwrap().to_owned()
}

/// Sends a request through `api`'s router, as the HTTPS listener hands it over.
pub(crate) async fn router_send(api: &Api, request: Request) -> Response {
    router(api.clone())
        .oneshot(with_client(request))
        .await
        .unwrap()
}

/// Starts watching nobody: the API's tests adopt nothing for real.
struct NoWatch;

impl Watch for NoWatch {
    fn watch(&self, _: Node, _: HostKey, _: NodeFacts) -> BoxFuture<'_, ()> {
        Box::pin(async {})
    }

    fn moved(&self, _: Node, _: HostKey) -> BoxFuture<'_, ()> {
        Box::pin(async {})
    }

    fn unwatch(&self, _: uniwrt_core::NodeId) -> BoxFuture<'_, ()> {
        Box::pin(async {})
    }
}

/// [`api`] whose jobs reach nodes with `dial`; `None` reaches nothing.
pub(crate) async fn api_with(
    store: Store,
    fleet: Arc<dyn Fleet>,
    clock: Arc<dyn Clock>,
    dial: Option<Arc<dyn Dial>>,
) -> Api {
    api_full(store, fleet, clock, dial, Handles::default()).await
}

/// Real SSH with a short connect timeout.
fn ssh_dial() -> Arc<dyn Dial> {
    Arc::new(SshDial {
        config: SshConfig {
            connect_timeout: Duration::from_secs(2),
            ..SshConfig::default()
        },
        via: None,
    })
}

/// Uploaded firmware images in `dir`.
async fn uploads_in(dir: &std::path::Path) -> uniwrt_firmware::Uploads {
    uniwrt_firmware::Uploads::open(dir.join("firmware"))
        .await
        .unwrap()
}

/// Every list holds `ads.example` and a domain of its own (no internet in tests).
struct Lists;

impl uniwrt_dns::Source for Lists {
    fn fetch<'a>(
        &'a self,
        url: &'a str,
        _validators: &'a uniwrt_dns::Validators,
    ) -> uniwrt_dns::BoxFuture<'a, Result<uniwrt_dns::Fetched, uniwrt_dns::Error>> {
        let body = format!("0.0.0.0 ads.example\n0.0.0.0 {}.example\n", url.len());
        Box::pin(async move {
            Ok(uniwrt_dns::Fetched::Body {
                body: body.into(),
                validators: uniwrt_dns::Validators::default(),
            })
        })
    }
}

/// DNS filtering over [`Lists`], looking every 50 ms.
async fn blocklist(
    engine: &Engine<SimLink>,
    store: &Store,
    dir: &std::path::Path,
) -> uniwrt_engine::BlocklistSync {
    let lists = uniwrt_dns::Blocklists::open(dir.join("blocklists"), Arc::new(Lists))
        .await
        .unwrap();
    let config = uniwrt_engine::BlocklistConfig {
        tick_every: Duration::from_millis(50),
        ..uniwrt_engine::BlocklistConfig::default()
    };
    uniwrt_engine::BlocklistSync::start(engine, store.clone(), lists, None, config)
}

/// DNS filtering's lists, the feed mirror and the WAN quality monitor.
async fn services(
    engine: &Engine<SimLink>,
    store: &Store,
    dir: &std::path::Path,
) -> (
    uniwrt_engine::BlocklistSync,
    uniwrt_engine::FeedMirrorSync,
    uniwrt_engine::WanMonitor,
) {
    (
        blocklist(engine, store, dir).await,
        feed_mirror(engine, store, dir).await,
        wan_monitor(engine, store),
    )
}

/// The feed mirror, looking every 50 ms; upstream never answers.
async fn feed_mirror(
    engine: &Engine<SimLink>,
    store: &Store,
    dir: &std::path::Path,
) -> uniwrt_engine::FeedMirrorSync {
    struct Offline;
    impl uniwrt_feeds::Source for Offline {
        fn fetch<'a>(
            &'a self,
            url: &'a str,
            _validators: &'a uniwrt_feeds::Validators,
            _dest: &'a std::path::Path,
            _max: u64,
        ) -> uniwrt_feeds::BoxFuture<'a, Result<uniwrt_feeds::Fetched, uniwrt_feeds::Error>>
        {
            Box::pin(async move {
                Err(uniwrt_feeds::Error::Unreachable {
                    url: url.to_owned(),
                    why: "offline".to_owned(),
                })
            })
        }
    }
    let clock: Arc<dyn Clock> = Arc::new(uniwrt_core::SystemClock);
    let mirror = uniwrt_feeds::Mirror::open(dir.join("feeds"), Arc::new(Offline), clock)
        .await
        .unwrap();
    let config = uniwrt_engine::FeedMirrorConfig {
        tick_every: Duration::from_millis(50),
        ..uniwrt_engine::FeedMirrorConfig::default()
    };
    uniwrt_engine::FeedMirrorSync::start(engine, store.clone(), mirror, config)
}

/// The WAN quality monitor, probing the simulated gateway every 100 ms.
fn wan_monitor(engine: &Engine<SimLink>, store: &Store) -> uniwrt_engine::WanMonitor {
    let config = uniwrt_engine::WanMonitorConfig {
        every: Duration::from_millis(100),
    };
    uniwrt_engine::WanMonitor::start(engine, store.clone(), config)
}

/// The firmware images' cache in `dir`.
async fn images_in(dir: &std::path::Path) -> uniwrt_firmware::ImageCache {
    uniwrt_firmware::ImageCache::open(dir.join("images"), "uniwrt/test")
        .await
        .unwrap()
}

/// The engine's handles an [`api_full`] has.
#[derive(Default)]
pub(crate) struct Handles {
    pub(crate) alerts: Option<Alerts>,
    pub(crate) notify: Option<(Notify, Vault)>,
    pub(crate) rf: Option<Rf>,
    pub(crate) drift: Option<Drifts>,
    pub(crate) bans: Option<Bans>,
    pub(crate) blocklist: Option<uniwrt_engine::Blocklist>,
    pub(crate) feeds: Option<uniwrt_engine::FeedMirror>,
    pub(crate) wan_monitor: Option<uniwrt_engine::WanMonitorHandle>,
    pub(crate) asu: Option<uniwrt_firmware::Asu>,
    pub(crate) uploads: Option<uniwrt_firmware::Uploads>,
    pub(crate) github: Option<uniwrt_firmware::GitHub>,
    pub(crate) images: Option<uniwrt_firmware::ImageCache>,
    pub(crate) self_update: Option<crate::controller_update::Updater>,
    pub(crate) controller_backups: Option<crate::controller_backups::BackupConfig>,
    pub(crate) local_host: Option<uniwrt_jobs::LocalHost>,
    pub(crate) metrics_retention: Option<Retention>,
    pub(crate) firmware_deadline: Option<Duration>,
}

/// [`api_with`], with the alert engine's, the notifications', RF insight's, drift detection's
/// and the client bans' handles.
pub(crate) async fn api_full(
    store: Store,
    fleet: Arc<dyn Fleet>,
    clock: Arc<dyn Clock>,
    dial: Option<Arc<dyn Dial>>,
    handles: Handles,
) -> Api {
    let Handles {
        alerts,
        notify,
        rf,
        drift,
        bans,
        blocklist,
        feeds,
        wan_monitor,
        asu,
        uploads,
        github,
        images,
        self_update,
        controller_backups,
        local_host,
        metrics_retention,
        firmware_deadline,
    } = handles;
    let vault = match &notify {
        Some((_, vault)) => vault.clone(),
        None => Vault::open(&store, &MasterKey::generate().unwrap())
            .await
            .unwrap(),
    };
    let jobs = Jobs::start(JobsConfig {
        vault: vault.clone(),
        store: store.clone(),
        clock: Arc::clone(&clock),
        key: ControllerKey::generate().unwrap(),
        dial,
        watch: Arc::new(NoWatch),
        via: uniwrt_node::pkg::via::Via::default(),
        own_files: Vec::new(),
    })
    .await
    .unwrap();
    Api::new(ApiConfig {
        password_cost: PasswordCost::CHEAPEST,
        alerts,
        notify,
        rf,
        drift,
        bans,
        blocklist,
        feeds,
        wan_monitor,
        asu,
        uploads,
        github,
        images,
        self_update,
        controller_backups,
        local_host,
        metrics_retention: metrics_retention.unwrap_or_default(),
        firmware_deadline: firmware_deadline.unwrap_or(Duration::from_secs(10)),
        vault: Some(vault),
        ..ApiConfig::new(
            store,
            fleet,
            clock,
            BuildInfo {
                version: "1.2.3",
                commit: "abc",
                built_at: "2026-10-30T00:00:00Z",
            },
            Arc::new(FakeCertificate),
            jobs,
        )
    })
    .await
    .unwrap()
}

/// The simulated fleet (no reboots), adopted, watched, and an admin logged in.
pub(crate) struct Demo {
    _dir: tempfile::TempDir,
    pub(crate) store: Store,
    pub(crate) engine: Engine<SimLink>,
    _sim: SimFleet,
    pub(crate) api: Api,
    /// The admin's session cookie, `name=value`.
    pub(crate) cookie: String,
    /// The nodes' IDs: the gateway first.
    pub(crate) ids: Vec<NodeId>,
    /// Stores the nodes' logs, once started.
    logs: Option<LogRecorder>,
    /// Evaluates the alert rules (the API's alert routes go through it).
    _alerts: AlertEngine,
    _notifications: Notifications,
    /// Scans the simulated radios at once, one after another, busy or not.
    _rf: RfScanner,
    /// Watches for drift, reading what the store confirmed every 100 ms.
    _drift: DriftWatch,
    _bans: ClientBans,
    /// DNS filtering's lists and the feed mirror.
    _services: (uniwrt_engine::BlocklistSync, uniwrt_engine::FeedMirrorSync),
    /// Probes from the simulated gateway every 100 ms.
    _wan_monitor: uniwrt_engine::WanMonitor,
}

impl Demo {
    pub(crate) async fn start() -> Self {
        Self::start_with(true).await
    }

    /// Without `dial`: nothing is adopted or probed.
    pub(crate) async fn start_with(dial: bool) -> Self {
        Self::start_full(dial, None).await
    }

    /// With `asu` for firmware.
    pub(crate) async fn start_full(dial: bool, asu: Option<uniwrt_firmware::Asu>) -> Self {
        Self::start_firmware(dial, asu, None).await
    }

    /// With `asu` and `github` for firmware.
    pub(crate) async fn start_firmware(
        dial: bool,
        asu: Option<uniwrt_firmware::Asu>,
        github: Option<uniwrt_firmware::GitHub>,
    ) -> Self {
        Self::start_firmware_with_retention(dial, asu, github, None).await
    }

    /// With `asu`, `github` and a shorter firmware catalog deadline, for deadlock tests.
    pub(crate) async fn start_firmware_deadline(
        dial: bool,
        asu: Option<uniwrt_firmware::Asu>,
        github: Option<uniwrt_firmware::GitHub>,
        deadline: Duration,
    ) -> Self {
        Box::pin(Self::start_firmware_inner(
            dial,
            asu,
            github,
            None,
            Some(deadline),
        ))
        .await
    }

    /// With a configured metrics retention.
    pub(crate) async fn start_with_retention(dial: bool, retention: Retention) -> Self {
        Self::start_firmware_with_retention(dial, None, None, Some(retention)).await
    }

    async fn start_firmware_with_retention(
        dial: bool,
        asu: Option<uniwrt_firmware::Asu>,
        github: Option<uniwrt_firmware::GitHub>,
        metrics_retention: Option<Retention>,
    ) -> Self {
        // A boxed future keeps the future size small enough for clippy's large_futures lint
        // at every test call site, since this harness builds the whole stack.
        Box::pin(Self::start_firmware_inner(
            dial,
            asu,
            github,
            metrics_retention,
            None,
        ))
        .await
    }

    #[allow(clippy::too_many_lines)] // wires the whole demo stack together
    async fn start_firmware_inner(
        dial: bool,
        asu: Option<uniwrt_firmware::Asu>,
        github: Option<uniwrt_firmware::GitHub>,
        metrics_retention: Option<Retention>,
        firmware_deadline: Option<Duration>,
    ) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let clock: Arc<dyn Clock> = Arc::new(SystemClock);
        let store = Store::open(dir.path().join("uniwrt.db"), Arc::clone(&clock))
            .await
            .unwrap();
        let sim = SimFleet::spawn(
            &SimConfig {
                reboot_every: None,
                ..SimConfig::default()
            },
            clock.as_ref(),
        );
        let engine = Engine::new(EngineConfig::default(), Arc::clone(&clock));
        let mut ids = Vec::new();
        for (index, node) in sim.nodes().into_iter().enumerate() {
            let adopted = store
                .create_node(NewNode {
                    name: node.name,
                    mac: node.mac,
                    board_name: node.board_name,
                    host: node.host,
                    port: 22,
                    role: node.role,
                })
                .await
                .unwrap();
            engine
                .add(
                    adopted.id,
                    (&adopted).into(),
                    sim.link(index).unwrap(),
                    None,
                )
                .await;
            ids.push(adopted.id);
        }
        let fleet = Arc::new(engine.clone());
        let vault = Vault::open(&store, &MasterKey::generate().unwrap())
            .await
            .unwrap();
        let notifications = Notifications::start(
            &engine,
            store.clone(),
            vault.clone(),
            Sender::new("uniwrt/test").unwrap(),
            NotifyConfig::default(),
        )
        .await;
        let alerts =
            AlertEngine::start(&engine, store.clone(), None, AlertsConfig::default()).await;
        let (rf, drift) = scanners(&engine, &store).await;
        let bans = ClientBans::start(
            &engine,
            store.clone(),
            None,
            BansConfig {
                tick_every: Duration::from_millis(50),
                ..BansConfig::default()
            },
        );
        let (blocklist, feeds, wan_monitor) = services(&engine, &store, dir.path()).await;
        let handles = Handles {
            alerts: Some(alerts.handle()),
            notify: Some((notifications.handle(), vault)),
            rf: Some(rf.handle()),
            drift: Some(drift.handle()),
            bans: Some(bans.handle()),
            blocklist: Some(blocklist.handle()),
            feeds: Some(feeds.handle()),
            wan_monitor: Some(wan_monitor.handle()),
            asu,
            uploads: Some(uploads_in(dir.path()).await),
            github,
            images: Some(images_in(dir.path()).await),
            metrics_retention,
            firmware_deadline,
            ..Handles::default()
        };
        let api = api_full(store.clone(), fleet, clock, dial.then(ssh_dial), handles).await;
        api.create_admin("admin", PASSWORD).await.unwrap();
        let mut demo = Self {
            _dir: dir,
            store,
            engine,
            _sim: sim,
            api,
            cookie: String::new(),
            ids,
            logs: None,
            _alerts: alerts,
            _notifications: notifications,
            _rf: rf,
            _drift: drift,
            _bans: bans,
            _services: (blocklist, feeds),
            _wan_monitor: wan_monitor,
        };
        demo.cookie = login(&demo.api).await;
        demo
    }

    /// Stores the nodes' logs from now on (their agents follow them).
    pub(crate) async fn record_logs(&mut self) {
        let recorder = LogRecorder::start(
            &self.engine,
            self.store.clone(),
            None,
            LogsConfig::default(),
        )
        .await;
        self.logs = Some(recorder);
    }

    pub(crate) fn router(&self) -> Router {
        router(self.api.clone())
    }

    /// Sends a request through the router, as the HTTPS listener hands it over.
    pub(crate) async fn send(&self, request: Request) -> Response {
        router_send(&self.api, request).await
    }

    pub(crate) fn get(&self, uri: &str) -> Request {
        Request::get(uri)
            .header(header::COOKIE, &self.cookie)
            .body(Body::empty())
            .unwrap()
    }

    /// Serves the router on a loopback port, as the HTTPS listener would (without TLS).
    pub(crate) async fn serve(&self) -> SocketAddr {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = self
            .router()
            .layer(middleware::from_fn(|request: Request, next: Next| {
                next.run(with_client(request))
            }));
        tokio::spawn(async move { axum::serve(listener, app).await });
        addr
    }
}

/// RF insight scanning the simulated radios at once, one after another, busy or not; drift
/// detection reading what the store confirmed every 100 ms.
async fn scanners(engine: &Engine<SimLink>, store: &Store) -> (RfScanner, DriftWatch) {
    let rf_config = RfConfig {
        tick_every: Duration::from_millis(20),
        first_delay: Duration::ZERO,
        stagger: Duration::ZERO,
        gap: Duration::ZERO,
        idle_kbps: u64::MAX,
        rebuild_after: Duration::ZERO,
        ..RfConfig::default()
    };
    let rf = RfScanner::start(engine, store.clone(), rf_config).await;
    let drift_config = DriftConfig {
        tick_every: Duration::from_millis(100),
        ..DriftConfig::default()
    };
    let drift = DriftWatch::start(engine, store.clone(), None, drift_config)
        .await
        .unwrap();
    (rf, drift)
}

pub(crate) fn post(uri: &str, body: &Value, cookie: Option<&str>) -> Request {
    request(Method::POST, uri, Some(body), cookie)
}

/// A state-changing request, as the UI sends it, with a JSON body or none.
pub(crate) fn request(
    method: Method,
    uri: &str,
    body: Option<&Value>,
    cookie: Option<&str>,
) -> Request {
    let mut request = Request::builder()
        .method(method)
        .uri(uri)
        .header("x-uniwrt-csrf", "1")
        .header(header::ORIGIN, ORIGIN);
    if body.is_some() {
        request = request.header(header::CONTENT_TYPE, "application/json");
    }
    if let Some(cookie) = cookie {
        request = request.header(header::COOKIE, cookie);
    }
    let body = body.map_or_else(Body::empty, |body| Body::from(body.to_string()));
    request.body(body).unwrap()
}

pub(crate) fn with_client(mut request: Request) -> Request {
    request.extensions_mut().insert(Client {
        ip: "192.168.1.20".parse().unwrap(),
        secure: true,
        host: Some(HOST.into()),
    });
    request
}

pub(crate) async fn json(res: Response) -> Value {
    let bytes = body::to_bytes(res.into_body(), usize::MAX).await.unwrap();
    serde_json::from_slice(&bytes).unwrap()
}
