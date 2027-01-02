//! `uniwrt serve`: starts the runtime, opens the database and the vault, binds the HTTP and
//! HTTPS listeners and serves until SIGTERM or SIGINT, or until an install of a new release asks
//! for a restart (exit code [`launcher::RESTART`]; D-123).
//!
//! Shutdown is graceful: stop accepting, let in-flight requests finish for up to `DRAIN_TIMEOUT`
//! (inside Docker's default 10 s stop grace period), then close what is left. A second signal
//! closes everything at once. Every stage shares one absolute deadline set when the stop signal
//! arrives (with room left for the store to commit its queued writes), then the engine stops and
//! saves the nodes' last facts, and the database closes last.
//!
//! With `--demo` the nodes are simulated, and the database lives in a `demo-*` directory
//! inside the data directory (a scratch image has no /tmp), deleted at exit; its master key
//! exists only in memory.

use std::{
    future::IntoFuture as _,
    io,
    net::SocketAddr,
    path::{Path, PathBuf},
    pin::Pin,
    sync::Arc,
    time::Duration,
};

use anyhow::Context as _;
use axum::Router;
use tokio::{
    net::TcpListener,
    signal::unix::{SignalKind, signal},
    sync::{mpsc, watch},
    task::JoinSet,
};
use tracing::{info, warn};
use uniwrt_api::{Api, ApiConfig, Certificate as _, HealthState};
use uniwrt_core::{Clock, SystemClock};
use uniwrt_node::ControllerKey;
use uniwrt_sim::SimConfig;
use uniwrt_store::{Store, Vault, controller_backup::ControllerBackups};

use crate::own_files::own_files;
use crate::{
    auto_update::AutoUpdate,
    build_info,
    cli::ServeArgs,
    controller_backups::NightlyBackups,
    controller_key,
    fleet::Fleet,
    http,
    launcher::{self, Restart, Updater},
    logging,
    master_key::{self, Source as KeySource},
    nightly::NightlyOptimizer,
    retention::RetentionConfig,
    scheduled_backups::ScheduledBackups,
    scheduled_reboots::ScheduledReboots,
    storage::StorageMonitor,
    supervisor,
    tls::{
        self,
        listener::{Peer, PlainListener, TlsListener},
        slots::Slots,
    },
    ui::{self, Source},
};

const DRAIN_TIMEOUT: Duration = Duration::from_secs(5);
/// The whole graceful shutdown from a stop request: draining connections, stopping tasks,
/// draining detached writes, stopping jobs and the fleet (Docker's default stop grace is 10 s,
/// so the last ~2 s are left for the store to commit queued writes and close).
const SHUTDOWN_BUDGET: Duration = Duration::from_secs(8);
/// The database file inside the data directory.
pub(crate) const DATABASE: &str = "uniwrt.db";
/// The master key file inside the data directory, unless configured elsewhere.
const MASTER_KEY: &str = "master.key";
/// The controller backups' directory in the data dir (D-129).
const BACKUPS: &str = "backups";
/// Demo mode's admin: its database is thrown away at exit, and its nodes are simulated.
const DEMO_USER: &str = "demo";
const DEMO_PASSWORD: &str = "demo";

/// At most this many async workers (D-149, M9.2d): each holds its own allocator pages, so one per
/// core cost a 16-core host ~10 MB more at idle than 4 for the same work.
const MAX_WORKERS: usize = 4;
/// tokio's own override of the number of workers, which then applies uncapped.
const WORKERS_ENV: &str = "TOKIO_WORKER_THREADS";

/// One worker per core, at most [`MAX_WORKERS`].
fn workers() -> usize {
    std::thread::available_parallelism()
        .map_or(1, std::num::NonZero::get)
        .min(MAX_WORKERS)
}

/// One listener's server, running until its drain signal and its connections end.
type Server = Pin<Box<dyn Future<Output = io::Result<()>> + Send>>;

/// Serves; returns the exit code: 0, or [`launcher::RESTART`] when an install asked for it.
pub(crate) fn run(args: ServeArgs) -> anyhow::Result<u8> {
    logging::init(&args.log)?;
    launcher::follow_launcher()?;
    #[cfg(feature = "profiling")]
    let profile = crate::profiling::start(args.profile_cpu.clone())?;
    let mut runtime = tokio::runtime::Builder::new_multi_thread();
    if std::env::var_os(WORKERS_ENV).is_none() {
        runtime.worker_threads(workers());
    }
    let runtime = runtime
        .enable_all()
        .build()
        .context("cannot start the async runtime")?;
    let result = runtime.block_on(serve(args));
    runtime.shutdown_timeout(Duration::from_secs(1));
    #[cfg(feature = "profiling")]
    if let Some(profile) = profile {
        profile.finish()?;
    }
    result.map(|restart| {
        if restart {
            u8::try_from(launcher::RESTART).unwrap_or(1)
        } else {
            0
        }
    })
}

/// What [`run_serving`] needs once the store is open.
struct Serving<'a> {
    args: &'a ServeArgs,
    data_dir: &'a Path,
    state_dir: &'a Path,
    key_file: &'a Path,
    store: &'a Store,
    clock: &'a Arc<dyn Clock>,
    health: &'a HealthState,
    retention: RetentionConfig,
    restart: &'a Restart,
    stop: mpsc::Receiver<&'static str>,
}

/// Serves until a stop request; true when it was an install's restart.
async fn serve(args: ServeArgs) -> anyhow::Result<bool> {
    let data_dir = crate::private::data_dir(&args.data_dir).await?;
    // Registered before binding, so an early signal is not lost.
    let (stopping, stop) = mpsc::channel(2);
    forward_signals(stopping.clone()).context("cannot install signal handlers")?;
    let restart = Restart::new(stopping);
    let demo_dir = args
        .demo
        .then(|| {
            tempfile::Builder::new()
                .prefix("demo-")
                .tempdir_in(&data_dir)
        })
        .transpose()
        .context("cannot create the demo's directory")?;
    let state_dir = demo_dir
        .as_ref()
        .map_or_else(|| data_dir.clone(), |dir| dir.path().to_owned());
    let clock: Arc<dyn Clock> = Arc::new(SystemClock);
    let health = HealthState::default();
    let retention = RetentionConfig::from_args(&args);
    let key_file = restore_staged(&args, &data_dir).await?;
    let store = Store::open(state_dir.join(DATABASE), Arc::clone(&clock))
        .await
        .context("cannot open the database")?;
    let served = Box::pin(run_serving(Serving {
        args: &args,
        data_dir: &data_dir,
        state_dir: &state_dir,
        key_file: &key_file,
        store: &store,
        clock: &clock,
        health: &health,
        retention,
        restart: &restart,
        stop,
    }))
    .await;
    store.close().await;
    if let Some(dir) = demo_dir
        && let Err(err) = dir.close()
    {
        warn!(%err, "cannot delete the demo's directory");
    }
    served?;
    Ok(stopped(restart.asked()))
}

/// Runs the secured controller until it stops and its services have shut down.
#[expect(
    clippy::too_many_lines,
    reason = "the serving wiring and shutdown order read best in one place"
)]
async fn run_serving(ctx: Serving<'_>) -> anyhow::Result<()> {
    let Serving {
        args,
        data_dir,
        state_dir,
        key_file,
        store,
        clock,
        health,
        retention,
        restart,
        stop,
    } = ctx;
    let Secured {
        vault,
        controller_key,
        tls,
        renewer,
    } = secure(args, key_file, store, clock).await?;
    let controller_backups = backup_dirs(args, state_dir);
    let backup_key = if args.demo {
        state_dir.join(MASTER_KEY)
    } else {
        key_file.to_path_buf()
    };
    let backup_api = backup_api(
        &controller_backups,
        state_dir,
        restart,
        &backup_key,
        args.master_key_file.is_some() && !args.demo,
    );
    let http = bind(args.http_listen).await?;
    let https = bind(args.https_listen).await?;
    log_start(&http, &https, state_dir, &controller_key)?;
    info!(names = ?tls.info().names, ca_sha256 = %tls.info().ca_sha256, "HTTPS certificate");
    let asu = asu(&args.asu_url, state_dir)?;
    let github = github()?;
    let updater = Updater::new(github.clone(), data_dir, args, restart.clone());
    let mut fleet = start_fleet(args, store, &controller_key, clock, retention).await?;
    let metrics_health = crate::fleet::watch_metrics(health, fleet.metrics_degraded_probe());
    fleet.fetch_packages_through(args.https_listen.port());
    fleet.keep_upgrades_from(asu.clone());
    fleet.keep_own_files(own_files(data_dir, key_file, args.demo));
    let jobs = match fleet
        .jobs_deferred(store, vault.clone(), &controller_key, Arc::clone(clock))
        .await
    {
        Ok(jobs) => jobs,
        Err(err) => {
            let deadline = tokio::time::Instant::now() + SHUTDOWN_BUDGET;
            stop_within(deadline, "metrics", metrics_health.stop()).await;
            fleet.stop_by(deadline).await;
            return Err(err);
        }
    };
    fleet.record_events(store, &vault, &jobs, state_dir).await;
    fleet.monitor_wan(store);
    let api = match start_api(
        args,
        store,
        &vault,
        &fleet,
        clock,
        &tls,
        (
            &jobs, state_dir, &github, &updater, backup_api, asu, health, retention,
        ),
    )
    .await
    {
        Ok(api) => api,
        Err(err) => {
            let deadline = tokio::time::Instant::now() + SHUTDOWN_BUDGET;
            stop_within(deadline, "jobs", jobs.shutdown()).await;
            stop_within(deadline, "metrics", metrics_health.stop()).await;
            fleet.stop_by(deadline).await;
            return Err(err);
        }
    };
    let port_watch =
        crate::adoption_port::PortWatch::start(store.clone(), jobs.clone(), &fleet.engine, health);
    let autotune = crate::autotune::Autotune::start(
        store.clone(),
        jobs.clone(),
        fleet.engine.clone(),
        Arc::clone(clock),
        health,
    );
    jobs.resume_pending();
    let storage_monitor = StorageMonitor::start(data_dir, store, &fleet.engine, health, clock);
    let schedules = Schedules(
        NightlyOptimizer::start(&fleet, store, &jobs, &api, clock, health),
        AutoUpdate::start(updater, github, store, &jobs, clock, health),
        ScheduledBackups::start(&fleet, store, &jobs, clock, health),
        ScheduledReboots::start(&fleet, store, &jobs, clock, health),
        NightlyBackups::start(
            &controller_backups,
            store,
            &vault,
            clock,
            &fleet.engine,
            health,
        ),
    );
    let renewal_health = health.clone();
    let renewal = supervisor::spawn_observed("tls-renewer", health, true, move |stopped| {
        let renewer = renewer.clone();
        let health = renewal_health.clone();
        async move { renewer.run_until(stopped, health).await }
    });
    let shutdown = ShutdownDeadline::default();
    let served = listen(
        args,
        api.clone(),
        &tls,
        (http, https),
        stop,
        shutdown.clone(),
    )
    .await;
    api.close_sockets();
    let deadline = shutdown.deadline().unwrap_or_else(|| shutdown.start());
    stop_within(deadline, "rollouts", api.stop_rollouts()).await;
    stop_within(deadline, "background tasks", async {
        tokio::join!(
            renewal.stop(),
            storage_monitor.stop(),
            metrics_health.stop(),
            autotune.stop(),
            schedules.stop(),
            port_watch.stop()
        );
    })
    .await;
    if !api.drain_writes_until(deadline).await {
        warn!("detached writes are still running after the shutdown deadline; closing anyway");
    }
    // Both stop their tasks or records and are bounded by the shared deadline: a hung task or
    // store write must not keep the store from closing before the container's stop grace ends.
    stop_within(deadline, "jobs", jobs.shutdown()).await;
    fleet.stop_by(deadline).await;
    served?;
    anyhow::Ok(())
}

/// Runs a shutdown stage until it ends or the shared deadline passes, warning when it didn't.
async fn stop_within<F>(deadline: tokio::time::Instant, what: &str, stop: F)
where
    F: std::future::Future<Output = ()>,
{
    if tokio::time::timeout_at(deadline, stop).await.is_err() {
        warn!(
            what,
            "still stopping at the shutdown deadline; closing anyway"
        );
        // Dropping the stop future aborts the tasks its handles own; give the runtime a
        // bounded turn to finish cancelling them before the caller closes the store.
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// One absolute deadline for the whole graceful shutdown, set when the stop signal arrives.
#[derive(Clone)]
struct ShutdownDeadline {
    at: Arc<std::sync::OnceLock<tokio::time::Instant>>,
    budget: Duration,
}

impl Default for ShutdownDeadline {
    fn default() -> Self {
        Self::new(SHUTDOWN_BUDGET)
    }
}

impl ShutdownDeadline {
    fn new(budget: Duration) -> Self {
        Self {
            at: Arc::new(std::sync::OnceLock::new()),
            budget,
        }
    }

    /// The deadline, fixed at the first call (the stop signal).
    fn start(&self) -> tokio::time::Instant {
        *self
            .at
            .get_or_init(|| tokio::time::Instant::now() + self.budget)
    }

    fn deadline(&self) -> Option<tokio::time::Instant> {
        self.at.get().copied()
    }
}

/// Logs the stop; answers whether the controller restarts.
fn stopped(restart: bool) -> bool {
    if restart {
        info!("uniwrt stopped; restarting");
    } else {
        info!("uniwrt stopped");
    }
    restart
}

/// GitHub's API, for firmware sources and the controller's own releases.
fn github() -> anyhow::Result<uniwrt_firmware::GitHub> {
    uniwrt_firmware::GitHub::new(
        uniwrt_firmware::GitHub::PUBLIC,
        &format!("uniwrt/{}", build_info::VERSION),
    )
    .context("cannot use GitHub's API")
}

/// The nightly tasks.
struct Schedules(
    NightlyOptimizer,
    AutoUpdate,
    ScheduledBackups,
    ScheduledReboots,
    NightlyBackups,
);

impl Schedules {
    async fn stop(self) {
        tokio::join!(
            self.0.stop(),
            self.1.stop(),
            self.2.stop(),
            self.3.stop(),
            self.4.stop()
        );
    }
}

/// The controller backups' directories: a demo's stay in its directory, deleted at exit.
fn backup_dirs(args: &ServeArgs, state_dir: &Path) -> ControllerBackups {
    ControllerBackups::new(
        state_dir.join(BACKUPS),
        args.backup_dir.clone().filter(|_| !args.demo),
    )
}

/// What the API needs of controller backups: a restore is staged in `state_dir` and applied by
/// the restart it asks for.
fn backup_api(
    backups: &ControllerBackups,
    state_dir: &Path,
    restart: &Restart,
    key_file: &Path,
    key_named: bool,
) -> uniwrt_api::controller_backups::BackupConfig {
    let restart = restart.clone();
    uniwrt_api::controller_backups::BackupConfig {
        backups: backups.clone(),
        staging: uniwrt_store::controller_backup::Staging::new_with_key(
            state_dir,
            uniwrt_store::controller_backup::HostKeySource::new(key_file, key_named),
        ),
        restart: Arc::new(move || restart.ask_because("restarting to restore a backup")),
        free_bytes: Some(Arc::new(|path| {
            crate::controller_backups::free_bytes(path).ok()
        })),
    }
}

/// The master key's file; first, outside demo mode, puts a staged controller backup in place
/// (D-129).
async fn restore_staged(args: &ServeArgs, data_dir: &Path) -> anyhow::Result<PathBuf> {
    let key_file = args
        .master_key_file
        .clone()
        .unwrap_or_else(|| data_dir.join(MASTER_KEY));
    if !args.demo {
        let key = crate::restore::KeyFile {
            path: &key_file,
            named: args.master_key_file.is_some(),
        };
        crate::restore::apply_staged(data_dir, &key)
            .await
            .context("cannot restore the staged controller backup")?;
    }
    Ok(key_file)
}

/// Serves the API and the UI on both listeners until a stop request ([`serve_until`]).
async fn listen(
    args: &ServeArgs,
    api: Api,
    tls: &crate::tls::Tls,
    (http, https): (TcpListener, TcpListener),
    stop: mpsc::Receiver<&'static str>,
    shutdown: ShutdownDeadline,
) -> anyhow::Result<()> {
    let app = http::router(&ui::EMBEDDED, api.clone());
    let plain = http::plain::router(
        app.clone(),
        args.https_listen.port(),
        args.trusted_proxies.clone(),
    );
    let slots = Slots::new(args.trusted_proxies.clone());
    let (drain, draining) = watch::channel(false);
    let servers = vec![
        https_server(
            TlsListener::new(https, tls.server_config()?, slots.clone())?,
            http::https(app),
            draining.clone(),
        ),
        http_server(PlainListener(http, slots), plain, draining),
    ];
    Ok(
        serve_until(servers, &drain, stop, DRAIN_TIMEOUT, &shutdown, || {
            api.close_sockets();
        })
        .await?,
    )
}

/// The uploaded firmware images' directory in the data dir (D-122).
const UPLOADS: &str = "firmware";
/// The images downloaded to flash (D-124), in the state directory.
const IMAGES: &str = "images";

/// The catalog ASU answered last (D-147), in the state directory.
const CATALOG: &str = "catalog";

/// ASU at `url`, unless it is `off`, its catalog kept in `state_dir`.
fn asu(url: &str, state_dir: &Path) -> anyhow::Result<Option<uniwrt_firmware::Asu>> {
    if url.eq_ignore_ascii_case("off") {
        return Ok(None);
    }
    let client = format!("uniwrt/{}", build_info::VERSION);
    uniwrt_firmware::Asu::new(url, &client)
        .map(|asu| Some(asu.keeping_catalog_in(state_dir.join(CATALOG))))
        .with_context(|| format!("cannot use the ASU at {url}"))
}

/// The API over the running fleet; demo mode's admin, or a reminder to finish setup.
async fn start_api(
    args: &ServeArgs,
    store: &Store,
    vault: &Vault,
    fleet: &Fleet,
    clock: &Arc<dyn Clock>,
    tls: &crate::tls::Tls,
    (jobs, state_dir, github, updater, controller_backups, asu, health, retention): (
        &uniwrt_jobs::Jobs,
        &Path,
        &uniwrt_firmware::GitHub,
        &Updater,
        uniwrt_api::controller_backups::BackupConfig,
        Option<uniwrt_firmware::Asu>,
        &HealthState,
        RetentionConfig,
    ),
) -> anyhow::Result<Api> {
    let uploads = uniwrt_firmware::Uploads::open(state_dir.join(UPLOADS))
        .await
        .context("cannot open the uploaded firmware images")?
        .with_free_bytes(Arc::new(|path| {
            crate::controller_backups::free_bytes(path).ok()
        }));
    let client = format!("uniwrt/{}", build_info::VERSION);
    let images = uniwrt_firmware::ImageCache::open(state_dir.join(IMAGES), &client)
        .await
        .context("cannot open the firmware images' cache")?
        .with_free_bytes(Arc::new(|path| {
            crate::controller_backups::free_bytes(path).ok()
        }));
    let api = Api::new(ApiConfig {
        uploads: Some(uploads),
        images: Some(images),
        alerts: fleet.alerts(),
        notify: fleet.notify(),
        rf: fleet.rf(),
        drift: fleet.drift(),
        bans: fleet.bans(),
        blocklist: fleet.blocklist(),
        feeds: fleet.feeds(),
        wan_monitor: fleet.wan_monitor(),
        log_tail: crate::logging::tail(),
        vault: Some(vault.clone()),
        first_site: fleet.first_site()?,
        asu,
        github: Some(github.clone()),
        self_update: Some(Arc::new(updater.clone())),
        controller_backups: Some(controller_backups),
        // Demo mode's nodes are simulated: the host's own router is none of them.
        local_host: (!args.demo).then(uniwrt_jobs::LocalHost::system),
        metrics_retention: retention.metrics().retention,
        health: (*health).clone(),
        diag: uniwrt_engine::DiagConfig {
            iperf3_listen: args.iperf3_listen.0,
            ..uniwrt_engine::DiagConfig::default()
        },
        ..ApiConfig::new(
            store.clone(),
            Arc::new(fleet.engine.clone()),
            Arc::clone(clock),
            build_info::API,
            Arc::new(tls.clone()),
            jobs.clone(),
        )
    })
    .await
    .context("cannot start the API")?;
    if args.demo_factory {
        info!(
            "demo mode: a factory-default gateway waits at 192.168.1.1; create the admin in the \
             web UI, then set the router up"
        );
    } else if args.demo {
        api.create_admin(DEMO_USER, DEMO_PASSWORD).await?;
        info!(
            "demo mode: log in as {DEMO_USER}, password {DEMO_PASSWORD}; the last access point \
             waits to be adopted, with root password {}, and a factory-default one is plugged \
             into the gateway's adoption port (lan4) a little after the start",
            crate::demo::ROOT_PASSWORD
        );
    } else if api.awaiting_setup() {
        warn!(
            "no users yet: create the admin in the web UI within 10 minutes (a restart reopens setup)"
        );
    }
    Ok(api)
}

async fn start_fleet(
    args: &ServeArgs,
    store: &Store,
    controller_key: &ControllerKey,
    clock: &Arc<dyn Clock>,
    retention: RetentionConfig,
) -> anyhow::Result<Fleet> {
    if args.demo {
        let mut config = if args.demo_factory {
            SimConfig::factory(args.demo_seed)
        } else {
            SimConfig {
                seed: args.demo_seed,
                // A factory-default access point on the gateway's adoption port.
                bench: true,
                ..SimConfig::default()
            }
        };
        if let Some(access_points) = args.demo_access_points {
            config.access_points = access_points.into();
        }
        if let Some(clients) = args.demo_clients {
            config.clients = clients.into();
        }
        info!(
            seed = config.seed,
            "demo mode: simulating {} access points and {} clients; its data is deleted at exit",
            config.access_points,
            config.clients
        );
        Fleet::demo(
            store,
            &config,
            controller_key,
            Arc::clone(clock),
            args.syslog_addr(),
            retention,
        )
        .await
    } else {
        Fleet::start(
            store,
            controller_key,
            Arc::clone(clock),
            args.syslog_addr(),
            retention,
        )
        .await
    }
}

/// The vault, and what it holds and serves: the controller's SSH key and HTTPS.
struct Secured {
    vault: Vault,
    controller_key: ControllerKey,
    tls: tls::Tls,
    renewer: tls::Renewer,
}

async fn secure(
    args: &ServeArgs,
    key_file: &Path,
    store: &Store,
    clock: &Arc<dyn Clock>,
) -> anyhow::Result<Secured> {
    let key_source = if args.demo {
        KeySource::Ephemeral
    } else {
        KeySource::Configured(key_file)
    };
    let vault = master_key::open_vault(store, key_source).await?;
    // Nodes trust this key; the engine connects with it.
    let controller_key = controller_key::load_or_generate(&vault).await?;
    let (tls, renewer) = tls::start(
        vault.clone(),
        Arc::clone(clock),
        args.tls_names.clone(),
        vec![args.https_listen],
    )
    .await
    .context("cannot set up HTTPS")?;
    Ok(Secured {
        vault,
        controller_key,
        tls,
        renewer,
    })
}

async fn bind(addr: SocketAddr) -> anyhow::Result<TcpListener> {
    TcpListener::bind(addr)
        .await
        .with_context(|| format!("cannot listen on {addr}"))
}

fn log_start(
    http: &TcpListener,
    https: &TcpListener,
    data_dir: &Path,
    key: &ControllerKey,
) -> io::Result<()> {
    info!(
        version = build_info::VERSION,
        commit = build_info::COMMIT,
        https = %https.local_addr()?,
        http = %http.local_addr()?,
        data_dir = %data_dir.display(),
        controller_key = %key.fingerprint(),
        "uniwrt is serving"
    );
    if ui::EMBEDDED.source == Source::Placeholder {
        warn!("this build has no web UI; serving a placeholder page");
    }
    Ok(())
}

/// Forwards SIGTERM and SIGINT, by name, to `tx` for as long as its receiver lives.
fn forward_signals(tx: mpsc::Sender<&'static str>) -> io::Result<()> {
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    tokio::spawn(async move {
        loop {
            let name = tokio::select! {
                _ = terminate.recv() => "SIGTERM",
                _ = interrupt.recv() => "SIGINT",
            };
            if tx.send(name).await.is_err() {
                break;
            }
        }
    });
    Ok(())
}

/// Resolves once `draining` turns true (or its sender is gone).
async fn drained(mut draining: watch::Receiver<bool>) {
    let _ = draining.wait_for(|draining| *draining).await;
}

fn https_server(listener: TlsListener, app: Router, draining: watch::Receiver<bool>) -> Server {
    let service = app.into_make_service_with_connect_info::<Peer>();
    Box::pin(
        axum::serve(listener, service)
            .with_graceful_shutdown(drained(draining))
            .into_future(),
    )
}

fn http_server(listener: PlainListener, app: Router, draining: watch::Receiver<bool>) -> Server {
    let service = app.into_make_service_with_connect_info::<Peer>();
    Box::pin(
        axum::serve(listener, service)
            .with_graceful_shutdown(drained(draining))
            .into_future(),
    )
}

/// Runs `servers` until the first stop request, then tells them to drain (through `drain`, which
/// their graceful shutdown waits on) for up to `drain_time`, also capped by the shared
/// `shutdown` deadline; a second request, or the end of the drain time, closes the remaining
/// connections. A server that fails ends them all.
async fn serve_until<F>(
    servers: Vec<Server>,
    drain: &watch::Sender<bool>,
    mut stop: mpsc::Receiver<&'static str>,
    drain_time: Duration,
    shutdown: &ShutdownDeadline,
    close: F,
) -> io::Result<()>
where
    F: Fn(),
{
    let mut running = JoinSet::new();
    for server in servers {
        running.spawn(server);
    }
    let ended = |joined: Result<io::Result<()>, tokio::task::JoinError>| {
        joined.unwrap_or_else(|err| Err(io::Error::other(err)))
    };
    let deadline = tokio::select! {
        Some(joined) = running.join_next() => {
            close();
            return ended(joined);
        }
        Some(reason) = stop.recv() => {
            info!(reason, "shutting down: draining connections");
            close();
            shutdown.start()
        }
    };
    drain.send_replace(true);
    let all = async {
        while let Some(joined) = running.join_next().await {
            ended(joined)?;
        }
        io::Result::Ok(())
    };
    let drain_until = (tokio::time::Instant::now() + drain_time).min(deadline);
    tokio::select! {
        result = all => result?,
        () = tokio::time::sleep_until(drain_until) => warn!(?drain_time, "connections still open after the drain time; closing them"),
        Some(reason) = stop.recv() => warn!(reason, "second stop request; closing connections now"),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{
        net::SocketAddr,
        sync::Arc,
        time::{Duration, Instant},
    };

    use axum::{Router, routing::get};
    use tokio::{
        io::{AsyncReadExt as _, AsyncWriteExt as _},
        net::{TcpListener, TcpStream},
        sync::{Notify, mpsc, watch},
        task::JoinHandle,
        time::timeout,
    };

    use super::{ShutdownDeadline, http_server, https_server, serve_until, stop_within};
    use crate::{
        http::{self, test_api},
        tls::{
            Tls,
            listener::{PlainListener, TlsListener},
            slots::Slots,
        },
        ui::EMBEDDED,
    };

    async fn start(
        app: Router,
        drain: Duration,
    ) -> (
        SocketAddr,
        mpsc::Sender<&'static str>,
        JoinHandle<std::io::Result<()>>,
    ) {
        start_with(app, drain, ShutdownDeadline::default()).await
    }

    async fn start_with(
        app: Router,
        drain: Duration,
        shutdown: ShutdownDeadline,
    ) -> (
        SocketAddr,
        mpsc::Sender<&'static str>,
        JoinHandle<std::io::Result<()>>,
    ) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = mpsc::channel(2);
        let (drain_tx, draining) = watch::channel(false);
        let listener = PlainListener(listener, Slots::new(Vec::new()));
        let servers = vec![http_server(listener, app, draining)];
        let server = tokio::spawn(async move {
            serve_until(servers, &drain_tx, rx, drain, &shutdown, || {}).await
        });
        (addr, tx, server)
    }

    async fn fetch(addr: SocketAddr, path: &str) -> String {
        let mut stream = TcpStream::connect(addr).await.unwrap();
        let request =
            format!("GET {path} HTTP/1.1\r\nHost: uniwrt.lan:8080\r\nConnection: close\r\n\r\n");
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).await.unwrap();
        response
    }

    /// Starts a server whose only route never answers, with one request stuck inside it.
    async fn start_stuck(
        drain: Duration,
    ) -> (
        TcpStream,
        mpsc::Sender<&'static str>,
        JoinHandle<std::io::Result<()>>,
    ) {
        start_stuck_with(drain, ShutdownDeadline::default()).await
    }

    async fn start_stuck_with(
        drain: Duration,
        shutdown: ShutdownDeadline,
    ) -> (
        TcpStream,
        mpsc::Sender<&'static str>,
        JoinHandle<std::io::Result<()>>,
    ) {
        let entered = Arc::new(Notify::new());
        let handler = {
            let entered = Arc::clone(&entered);
            move || {
                entered.notify_one();
                std::future::pending::<&'static str>()
            }
        };
        let (addr, stop, server) =
            start_with(Router::new().route("/stuck", get(handler)), drain, shutdown).await;
        let mut stream = TcpStream::connect(addr).await.unwrap();
        stream
            .write_all(b"GET /stuck HTTP/1.1\r\nHost: test\r\n\r\n")
            .await
            .unwrap();
        entered.notified().await;
        (stream, stop, server)
    }

    #[tokio::test]
    async fn serves_then_stops_on_request() {
        let (_dir, api) = test_api().await;
        let (addr, stop, server) =
            start(http::router(&EMBEDDED, api), Duration::from_secs(5)).await;
        let response = fetch(addr, "/api/v1/health").await;
        assert!(response.starts_with("HTTP/1.1 200 OK\r\n"), "{response}");

        stop.send("test").await.unwrap();
        timeout(Duration::from_secs(2), server)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn https_and_the_redirecting_http_listener_stop_together() {
        let tls = Tls::for_tests();
        let https = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let http = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let http_addr = http.local_addr().unwrap();
        let (_dir, api) = test_api().await;
        let app = http::router(&EMBEDDED, api);
        let plain = http::plain::router(app.clone(), 8443, Vec::new());
        let slots = Slots::new(Vec::new());
        let (drain_tx, draining) = watch::channel(false);
        let servers = vec![
            https_server(
                TlsListener::new(https, tls.server_config().unwrap(), slots.clone()).unwrap(),
                http::https(app),
                draining.clone(),
            ),
            http_server(PlainListener(http, slots), plain, draining),
        ];
        let (stop, rx) = mpsc::channel(2);
        let shutdown = ShutdownDeadline::default();
        let server = tokio::spawn(async move {
            serve_until(
                servers,
                &drain_tx,
                rx,
                Duration::from_secs(5),
                &shutdown,
                || {},
            )
            .await
        });

        let response = fetch(http_addr, "/nodes").await;
        assert!(
            response.starts_with("HTTP/1.1 307 Temporary Redirect\r\n"),
            "{response}"
        );
        assert!(
            response.contains("location: https://uniwrt.lan:8443/nodes\r\n"),
            "{response}"
        );
        let response = fetch(http_addr, "/api/v1/health").await;
        assert!(response.starts_with("HTTP/1.1 200 OK\r\n"), "{response}");

        stop.send("test").await.unwrap();
        timeout(Duration::from_secs(2), server)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn a_failing_listener_closes_sockets_before_returning() {
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };
        let closed = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&closed);
        let servers: Vec<super::Server> = vec![
            Box::pin(async { Err(std::io::Error::other("listener failed")) }),
            Box::pin(std::future::pending()),
        ];
        let (drain_tx, _draining) = watch::channel(false);
        let (stop, rx) = mpsc::channel(2);
        let shutdown = ShutdownDeadline::default();
        let result = serve_until(
            servers,
            &drain_tx,
            rx,
            Duration::from_secs(5),
            &shutdown,
            || flag.store(true, Ordering::SeqCst),
        )
        .await;
        assert!(result.is_err());
        assert!(closed.load(Ordering::SeqCst));
        drop(stop);
    }

    #[tokio::test]
    async fn stuck_requests_are_cut_off_after_the_drain_time() {
        let (_stream, stop, server) = start_stuck(Duration::from_millis(100)).await;
        let started = Instant::now();
        stop.send("test").await.unwrap();
        timeout(Duration::from_secs(2), server)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(started.elapsed() >= Duration::from_millis(100));
    }

    #[tokio::test]
    async fn a_second_stop_request_closes_at_once() {
        let (_stream, stop, server) = start_stuck(Duration::from_secs(60)).await;
        stop.send("first").await.unwrap();
        stop.send("second").await.unwrap();
        timeout(Duration::from_secs(2), server)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn connections_cannot_outlast_the_shared_shutdown_deadline() {
        let (_stream, stop, server) = start_stuck_with(
            Duration::from_secs(60),
            ShutdownDeadline::new(Duration::from_millis(150)),
        )
        .await;
        let started = Instant::now();
        stop.send("test").await.unwrap();
        timeout(Duration::from_secs(2), server)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(started.elapsed() >= Duration::from_millis(150));
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[tokio::test]
    async fn stop_within_times_out_by_aborting_supervised_children() {
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };
        let health = uniwrt_api::HealthState::default();
        let dropped = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&dropped);
        let task = crate::supervisor::spawn_observed("stuck", &health, false, move |_| {
            let flag = Arc::clone(&flag);
            async move {
                struct Guard(Arc<AtomicBool>);
                impl Drop for Guard {
                    fn drop(&mut self) {
                        self.0.store(true, Ordering::SeqCst);
                    }
                }
                let _guard = Guard(flag);
                std::future::pending::<()>().await;
            }
        });
        tokio::time::sleep(Duration::from_millis(5)).await;
        let deadline = tokio::time::Instant::now() + Duration::from_millis(20);
        stop_within(deadline, "stuck", task.stop()).await;
        tokio::time::timeout(Duration::from_secs(1), async {
            while !dropped.load(Ordering::SeqCst) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the supervised child was aborted when the stop future was cancelled");
    }

    #[tokio::test]
    async fn hung_tasks_and_writes_cannot_stretch_past_one_shared_deadline() {
        let deadline = tokio::time::Instant::now() + Duration::from_millis(120);
        let started = Instant::now();
        // A hung task stop uses the deadline...
        stop_within(deadline, "task", std::future::pending::<()>()).await;
        let after_task = started.elapsed();
        assert!(after_task >= Duration::from_millis(100), "{after_task:?}");
        // ...and a hung write drain shares the same absolute deadline, so it gets no new slice.
        stop_within(deadline, "write", std::future::pending::<()>()).await;
        assert!(
            started.elapsed() < after_task + Duration::from_millis(100),
            "the second stage waited past the shared deadline: {:?}",
            started.elapsed()
        );
        assert!(tokio::time::Instant::now() >= deadline);
    }
}
