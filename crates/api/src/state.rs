//! [`Api`]: what the handlers share: the store, the vault, the engine, the alert engine, the
//! notifications, the clock, the build identity, the HTTPS certificate, the password hasher, the login limiter, the ZTP hello limiter, the setup window and the signal
//! that closes the WS connections.

use std::{fmt, sync::Arc, time::Duration};

use tokio::sync::watch;
use uniwrt_core::{Clock, NodeId, Timestamp};
use uniwrt_engine::{
    Alerts, Bans, Blocklist, DiagConfig, Diagnostics, Drifts, FeedMirror, Fleet, Notify, Rf,
    Starter, WanMonitorHandle,
};
use uniwrt_firmware::{Asu, GitHub, ImageCache, Uploads};
use uniwrt_jobs::{Jobs, RolloutTiming, Rollouts};
use uniwrt_metrics::Retention;
use uniwrt_model::user::{Role, User};
use uniwrt_store::{Store, UserRepo as _, Vault};
use zeroize::Zeroizing;

use crate::{
    ApiError, BuildInfo, Certificate, FirstSite, HealthState, PasswordCost, SETUP_WINDOW,
    auth::{limit::LoginLimiter, password, password::Passwords, setup::Setup},
};

/// What [`Api::new`] needs.
pub struct ApiConfig {
    pub store: Store,
    /// The engine, whatever its link type.
    pub fleet: Arc<dyn Fleet>,
    pub clock: Arc<dyn Clock>,
    pub build: BuildInfo,
    pub certificate: Arc<dyn Certificate>,
    /// The job runner: adoption.
    pub jobs: Jobs,
    /// The alert engine, when it runs.
    pub alerts: Option<Alerts>,
    /// The notifications, when they run, and the vault that keeps notifiers' secrets.
    pub notify: Option<(Notify, Vault)>,
    pub rf: Option<Rf>,
    /// Drift detection, when it runs.
    pub drift: Option<Drifts>,
    /// The client bans, when they run (kicks).
    pub bans: Option<Bans>,
    /// DNS filtering's lists, when they are kept; without them, `v1/services/blocklists`
    /// answers 503.
    pub blocklist: Option<Blocklist>,
    /// The package feed mirror (D-147), when it runs; without it, `v1/feeds` answers 503 and
    /// `/feeds/…` 404.
    pub feeds: Option<FeedMirror>,
    /// The WAN quality monitor, when it runs; without it, `v1/wan/monitor` answers 503.
    pub wan_monitor: Option<WanMonitorHandle>,
    /// The controller's own latest log lines, for the support bundle.
    pub log_tail: Option<crate::LogTail>,
    /// ASU, which builds zero-touch images; without it, the catalog and builds answer 503.
    pub asu: Option<Asu>,
    /// The uploaded firmware images; without them, uploads answer 503.
    pub uploads: Option<Uploads>,
    /// GitHub's API, whose releases are image sources (D-122); without it, they answer 503.
    pub github: Option<GitHub>,
    /// The images downloaded to flash (D-124); without it, installs answer 503.
    pub images: Option<ImageCache>,
    /// The controller's own install (D-123); without it, `v1/controller/update` answers 503.
    pub self_update: Option<crate::controller_update::Updater>,
    /// Controller backups and restores (D-129); without them, `v1/controller/backups` and
    /// `…/restore` answer 503.
    pub controller_backups: Option<crate::controller_backups::BackupConfig>,
    /// The vault that keeps the site's secrets; without it, saves that set one fail with 503.
    pub vault: Option<Vault>,
    /// The diagnostics runs' bounds, and where the controller's iperf3 server listens (D-142).
    pub diag: DiagConfig,
    /// The router this controller runs on, when it may run on one (D-166); `None` in demo
    /// mode and tests, where `v1/adopt/local` finds none.
    pub local_host: Option<uniwrt_jobs::LocalHost>,
    /// A new site's first revision instead of the defaults (demo mode's).
    pub first_site: Option<FirstSite>,
    /// How long the metrics tiers are kept, for query resolution and span checks.
    pub metrics_retention: Retention,
    /// The overall deadline of a firmware catalog read's outbound calls.
    pub firmware_deadline: Duration,
    /// Readiness state shared with the server's monitors and supervisors.
    pub health: HealthState,
    pub password_cost: PasswordCost,
    /// How long setup stays open after a start without users ([`SETUP_WINDOW`]).
    pub setup_window: Duration,
}

impl ApiConfig {
    /// The production settings.
    pub fn new(
        store: Store,
        fleet: Arc<dyn Fleet>,
        clock: Arc<dyn Clock>,
        build: BuildInfo,
        certificate: Arc<dyn Certificate>,
        jobs: Jobs,
    ) -> Self {
        Self {
            store,
            fleet,
            clock,
            build,
            certificate,
            jobs,
            alerts: None,
            notify: None,
            rf: None,
            drift: None,
            bans: None,
            blocklist: None,
            feeds: None,
            wan_monitor: None,
            log_tail: None,
            asu: None,
            uploads: None,
            github: None,
            images: None,
            self_update: None,
            controller_backups: None,
            vault: None,
            diag: DiagConfig::default(),
            local_host: None,
            first_site: None,
            metrics_retention: Retention::default(),
            firmware_deadline: Duration::from_secs(10),
            health: HealthState::default(),
            password_cost: PasswordCost::default(),
            setup_window: SETUP_WINDOW,
        }
    }
}

/// A link to the API that doesn't keep it alive (the rollout driver's, which the API holds).
pub(crate) struct WeakApi(std::sync::Weak<Inner>);

impl WeakApi {
    pub(crate) fn upgrade(&self) -> Option<Api> {
        self.0.upgrade().map(|inner| Api { inner })
    }
}

/// The API's shared state. Clones share it.
#[derive(Clone)]
pub struct Api {
    inner: Arc<Inner>,
}

struct Inner {
    store: Store,
    fleet: Arc<dyn Fleet>,
    clock: Arc<dyn Clock>,
    build: BuildInfo,
    certificate: Arc<dyn Certificate>,
    jobs: Jobs,
    /// Rolling firmware upgrades (D-125), driven while installs are on.
    rollouts: Rollouts,
    alerts: Option<Alerts>,
    notify: Option<(Notify, Vault)>,
    rf: Option<Rf>,
    drift: Option<Drifts>,
    bans: Option<Bans>,
    blocklist: Option<Blocklist>,
    feeds: Option<FeedMirror>,
    wan_monitor: Option<WanMonitorHandle>,
    log_tail: Option<crate::LogTail>,
    /// The diagnostics toolkit's runs (D-141).
    diag: Diagnostics,
    /// The open terminals (D-141).
    terminals: crate::terminal::Terminals,
    asu: Option<Asu>,
    uploads: Option<Uploads>,
    github: Option<GitHub>,
    images: Option<ImageCache>,
    self_update: Option<crate::controller_update::Updater>,
    controller_backups: Option<crate::controller_backups::Backups>,
    local_host: Option<uniwrt_jobs::LocalHost>,
    /// How long the metrics tiers are kept.
    metrics_retention: Retention,
    /// The overall deadline of a firmware catalog read's outbound calls.
    firmware_deadline: Duration,
    /// Readiness reported by the health route.
    health: HealthState,
    vault: Option<Vault>,
    passwords: Passwords,
    limiter: LoginLimiter,
    /// ZTP hellos per client (`ztp/hello.rs`).
    hellos: crate::ztp::hello::HelloLimiter,
    /// The one-liners (`ztp/one_liner.rs`).
    one_liners: crate::ztp::one_liner::OneLiners,
    /// Writes in flight, so shutdown can drain them before closing the store and jobs.
    writes: crate::finish::WriteTracker,
    setup: Setup,
    /// True once the server stops: the WS connections close.
    closing: watch::Sender<bool>,
    /// Bumped whenever a revision is committed ([`Api::config_changed`]).
    config: watch::Sender<u64>,
    /// A node whose record changed outside a job ([`Api::node_changed`]: its role).
    nodes: tokio::sync::broadcast::Sender<NodeId>,
    /// The dashboard projection shared by WS subscribers, keyed by the client-book event that
    /// produced it.
    dashboard: std::sync::Mutex<
        Option<(
            Arc<uniwrt_clients::Changes>,
            Arc<crate::ws::subs_dashboard::DashboardProjection>,
        )>,
    >,
    /// The newest import preview, until accepted (`import.rs`).
    imports: std::sync::Mutex<Option<crate::import::Held>>,
    /// The newest site file import's preview, until accepted (`site/file.rs`).
    site_imports: std::sync::Mutex<Option<crate::site::file::Held>>,
}

impl Api {
    /// Opens the setup window if the store has no users, and gives a new site its first
    /// revision (the defaults, or [`ApiConfig::first_site`]). Takes one password hash's time.
    pub async fn new(config: ApiConfig) -> Result<Self, ApiError> {
        let has_users = config.store.has_users().await?;
        let passwords = Passwords::new(config.password_cost)?;
        passwords.warm_up().await?;
        let first_site = config.first_site;
        let diag = {
            let fleet = Arc::clone(&config.fleet);
            let start: Starter = Arc::new(move |node, argv| {
                let fleet = Arc::clone(&fleet);
                Box::pin(async move { fleet.stream(node, argv).await })
            });
            Diagnostics::new(start, Arc::clone(&config.clock), config.diag)
        };
        let api = Self {
            inner: Arc::new(Inner {
                passwords,
                limiter: LoginLimiter::default(),
                hellos: crate::ztp::hello::HelloLimiter::default(),
                one_liners: crate::ztp::one_liner::OneLiners::default(),
                writes: crate::finish::WriteTracker::default(),
                setup: Setup::new(has_users, config.setup_window),
                store: config.store,
                fleet: config.fleet,
                closing: watch::Sender::new(false),
                config: watch::Sender::new(0),
                nodes: tokio::sync::broadcast::Sender::new(16),
                dashboard: std::sync::Mutex::default(),
                clock: config.clock,
                build: config.build,
                certificate: config.certificate,
                rollouts: Rollouts::new(config.jobs.clone(), RolloutTiming::default()),
                jobs: config.jobs,
                alerts: config.alerts,
                notify: config.notify,
                rf: config.rf,
                drift: config.drift,
                bans: config.bans,
                blocklist: config.blocklist,
                feeds: config.feeds,
                wan_monitor: config.wan_monitor,
                log_tail: config.log_tail,
                diag,
                terminals: crate::terminal::Terminals::default(),
                asu: config.asu,
                uploads: config.uploads,
                github: config.github,
                images: config.images,
                self_update: config.self_update,
                local_host: config.local_host,
                metrics_retention: config.metrics_retention,
                firmware_deadline: config.firmware_deadline,
                health: config.health,
                controller_backups: config
                    .controller_backups
                    .map(crate::controller_backups::Backups::new),
                vault: config.vault,
                imports: std::sync::Mutex::default(),
                site_imports: std::sync::Mutex::default(),
            }),
        };
        crate::site::ensure_first_revision(&api, first_site).await?;
        if api.inner.images.is_some() {
            let images =
                crate::firmware_rollout_images::ApiImages(WeakApi(Arc::downgrade(&api.inner)));
            api.inner.rollouts.start(Arc::new(images));
        }
        Ok(api)
    }

    /// Creates the first admin without setup or the password policy: demo mode's `demo` user.
    pub async fn create_admin(&self, username: &str, password: &str) -> Result<User, ApiError> {
        let username = password::username(username)?;
        let hash = self
            .passwords()
            .hash(Zeroizing::new(password.to_owned()))
            .await?;
        let user = self
            .store()
            .create_first_user(&username, Role::Admin, &hash)
            .await?;
        self.inner.setup.finish();
        Ok(user)
    }

    /// Whether first-run setup is still to be done (and its window open).
    pub fn awaiting_setup(&self) -> bool {
        self.inner.setup.state().0 == crate::auth::setup::SetupState::Open
    }

    /// Closes every WS connection (code 1001, going away), for a server that stops: it waits for
    /// HTTP requests, not for upgraded connections. The rollout driver stops too (the active
    /// rollout carries on at the next start, D-125).
    pub fn close_sockets(&self) {
        self.inner.closing.send_replace(true);
        self.inner.rollouts.stop();
    }

    /// Waits for the rollout driver cancelled by [`Self::close_sockets`] to finish, before
    /// the server stops the jobs and closes the store.
    pub async fn stop_rollouts(&self) {
        self.inner.rollouts.stop_and_join().await;
    }

    /// Waits up to `timeout` for detached state-changing handlers to finish; true when none is
    /// left in flight. The server calls this after its listeners drain and before it closes the
    /// store and stops the jobs.
    pub async fn drain_writes(&self, timeout: Duration) -> bool {
        self.inner.writes.drain(timeout).await
    }

    /// Like [`Self::drain_writes`], bounded by one absolute shutdown deadline.
    pub async fn drain_writes_until(&self, deadline: tokio::time::Instant) -> bool {
        self.inner.writes.drain_until(deadline).await
    }

    /// The writes currently in flight (after their client may have gone).
    pub fn writes_in_flight(&self) -> usize {
        self.inner.writes.in_flight()
    }

    pub(crate) fn write_tracker(&self) -> crate::finish::WriteTracker {
        self.inner.writes.clone()
    }

    /// Add to the [`Api`]'s readiness state from the health route.
    pub fn health_state(&self) -> HealthState {
        self.inner.health.clone()
    }

    pub(crate) fn store(&self) -> &Store {
        &self.inner.store
    }

    pub(crate) fn fleet(&self) -> &dyn Fleet {
        self.inner.fleet.as_ref()
    }

    pub(crate) fn closing(&self) -> watch::Receiver<bool> {
        self.inner.closing.subscribe()
    }

    /// Tells the WS hub's `fleet` and `node:<id>` topics that the node's record changed.
    pub(crate) fn node_changed(&self, node: NodeId) {
        // Nobody listening is fine.
        let _ = self.inner.nodes.send(node);
    }

    /// The nodes whose records change outside jobs, from now on.
    pub(crate) fn node_changes(&self) -> tokio::sync::broadcast::Receiver<NodeId> {
        self.inner.nodes.subscribe()
    }

    /// The dashboard projection for the client-book generation `changes`, computed once and
    /// shared by every subscriber that sees the same event. The cache keeps `changes` alive so
    /// its address cannot be reused while cached.
    pub(crate) fn dashboard_projection(
        &self,
        changes: &Arc<uniwrt_clients::Changes>,
        build: impl FnOnce() -> crate::ws::subs_dashboard::DashboardProjection,
    ) -> Arc<crate::ws::subs_dashboard::DashboardProjection> {
        let mut cache = self
            .inner
            .dashboard
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((key, projection)) = cache.as_ref()
            && Arc::ptr_eq(key, changes)
        {
            return Arc::clone(projection);
        }
        let projection = Arc::new(build());
        *cache = Some((Arc::clone(changes), Arc::clone(&projection)));
        projection
    }

    /// Tells the WS hub's `config` topics that a revision was committed (the API's saves, and
    /// the nightly RF optimizer's).
    pub fn config_changed(&self) {
        self.inner
            .config
            .send_modify(|count| *count = count.wrapping_add(1));
    }

    pub(crate) fn config_watch(&self) -> watch::Receiver<u64> {
        self.inner.config.subscribe()
    }

    pub(crate) fn diag(&self) -> &Diagnostics {
        &self.inner.diag
    }

    pub(crate) fn terminals(&self) -> &crate::terminal::Terminals {
        &self.inner.terminals
    }

    pub(crate) fn now(&self) -> Timestamp {
        self.inner.clock.now()
    }

    pub(crate) fn metrics_retention(&self) -> Retention {
        self.inner.metrics_retention
    }

    pub(crate) fn firmware_deadline(&self) -> Duration {
        self.inner.firmware_deadline
    }

    pub(crate) fn build(&self) -> BuildInfo {
        self.inner.build
    }

    pub(crate) fn certificate(&self) -> &dyn Certificate {
        self.inner.certificate.as_ref()
    }

    /// The alert engine, or why not.
    pub(crate) fn alerts(&self) -> Result<&Alerts, ApiError> {
        self.inner
            .alerts
            .as_ref()
            .ok_or_else(|| ApiError::Unavailable("The alert engine is not running".to_owned()))
    }

    /// The notifications and the vault, or why not.
    pub(crate) fn notify(&self) -> Result<(&Notify, &Vault), ApiError> {
        self.inner
            .notify
            .as_ref()
            .map(|(notify, vault)| (notify, vault))
            .ok_or_else(|| ApiError::Unavailable("Notifications are not running".to_owned()))
    }

    /// RF insight, or why not.
    /// The vault that keeps the site's secrets, or why not.
    pub(crate) fn vault(&self) -> Result<&Vault, ApiError> {
        self.inner
            .vault
            .as_ref()
            .ok_or_else(|| ApiError::Unavailable("The secrets vault is not open".to_owned()))
    }

    pub(crate) fn rf(&self) -> Result<&Rf, ApiError> {
        self.inner
            .rf
            .as_ref()
            .ok_or_else(|| ApiError::Unavailable("RF insight is not running".to_owned()))
    }

    pub(crate) fn drift(&self) -> Result<&Drifts, ApiError> {
        self.inner
            .drift
            .as_ref()
            .ok_or_else(|| ApiError::Unavailable("Drift detection is not running".to_owned()))
    }

    pub(crate) fn asu(&self) -> Result<&Asu, ApiError> {
        self.inner
            .asu
            .as_ref()
            .ok_or_else(|| ApiError::Unavailable("Image builds are off".to_owned()))
    }

    pub(crate) fn uploads(&self) -> Result<&Uploads, ApiError> {
        self.inner
            .uploads
            .as_ref()
            .ok_or_else(|| ApiError::Unavailable("Firmware uploads are off".to_owned()))
    }

    pub(crate) fn self_update(&self) -> Result<crate::controller_update::Updater, ApiError> {
        self.inner
            .self_update
            .clone()
            .ok_or_else(|| ApiError::Unavailable("The controller's updates are off".to_owned()))
    }

    pub(crate) fn controller_backups(
        &self,
    ) -> Result<&crate::controller_backups::Backups, ApiError> {
        self.inner
            .controller_backups
            .as_ref()
            .ok_or_else(|| ApiError::Unavailable("Controller backups are off".to_owned()))
    }

    pub(crate) fn github(&self) -> Result<&GitHub, ApiError> {
        self.inner
            .github
            .as_ref()
            .ok_or_else(|| ApiError::Unavailable("GitHub sources are off".to_owned()))
    }

    pub(crate) fn images(&self) -> Result<&ImageCache, ApiError> {
        self.inner
            .images
            .as_ref()
            .ok_or_else(|| ApiError::Unavailable("Firmware installs are off".to_owned()))
    }

    pub(crate) fn bans(&self) -> Result<&Bans, ApiError> {
        self.inner
            .bans
            .as_ref()
            .ok_or_else(|| ApiError::Unavailable("Client bans are not running".to_owned()))
    }

    pub(crate) fn blocklist(&self) -> Result<&Blocklist, ApiError> {
        self.inner
            .blocklist
            .as_ref()
            .ok_or_else(|| ApiError::Unavailable("DNS filtering is not running".to_owned()))
    }

    pub(crate) fn feeds(&self) -> Result<&FeedMirror, ApiError> {
        self.inner
            .feeds
            .as_ref()
            .ok_or_else(|| ApiError::Unavailable("The feed mirror is not running".to_owned()))
    }

    pub(crate) fn log_tail(&self) -> Option<&crate::LogTail> {
        self.inner.log_tail.as_ref()
    }

    pub(crate) fn wan_monitor(&self) -> Result<&WanMonitorHandle, ApiError> {
        self.inner
            .wan_monitor
            .as_ref()
            .ok_or_else(|| ApiError::Unavailable("The WAN monitor is not running".to_owned()))
    }

    /// Drift detection's handle, when it runs (the WS hub's `config` topic).
    pub(crate) fn drifts(&self) -> Option<&Drifts> {
        self.inner.drift.as_ref()
    }

    /// The held site file import's preview; a poisoned lock is recovered.
    pub(crate) fn site_imports(
        &self,
    ) -> std::sync::MutexGuard<'_, Option<crate::site::file::Held>> {
        self.inner
            .site_imports
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The held import preview; a poisoned lock is recovered (it holds no invariant).
    pub(crate) fn imports(&self) -> std::sync::MutexGuard<'_, Option<crate::import::Held>> {
        self.inner
            .imports
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(crate) fn jobs(&self) -> &Jobs {
        &self.inner.jobs
    }

    /// The router this controller may run on (D-166).
    pub(crate) fn local_host(&self) -> Option<&uniwrt_jobs::LocalHost> {
        self.inner.local_host.as_ref()
    }

    pub(crate) fn rollouts(&self) -> &Rollouts {
        &self.inner.rollouts
    }

    pub(crate) fn passwords(&self) -> &Passwords {
        &self.inner.passwords
    }

    pub(crate) fn limiter(&self) -> &LoginLimiter {
        &self.inner.limiter
    }

    pub(crate) fn hellos(&self) -> &crate::ztp::hello::HelloLimiter {
        &self.inner.hellos
    }

    pub(crate) fn one_liners(&self) -> &crate::ztp::one_liner::OneLiners {
        &self.inner.one_liners
    }

    pub(crate) fn setup(&self) -> &Setup {
        &self.inner.setup
    }
}

impl fmt::Debug for Api {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Api")
            .field("store", &self.inner.store)
            .finish_non_exhaustive()
    }
}
