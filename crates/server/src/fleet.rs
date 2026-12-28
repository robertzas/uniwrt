//! The fleet at startup: an SSH link per adopted node, handed to the engine with the node's
//! latest snapshot, the snapshot writer, the topology's history, the metrics recorder, the
//! clients' recorder (which restores the clients first) and the log recorder (with the syslog
//! receiver, when it listens); the event recorder, the notifications, the alert engine and RF
//! insight's scanner join them once the job runner is up ([`Fleet::record_events`]; demo mode
//! scans sooner and busy or not). In demo mode the nodes are simulated
//! instead,
//! adopted into the demo's own database but for the last access point, which waits to be
//! adopted over [`DemoDial`]. The job runner hands nodes adopted later to the engine
//! ([`Watcher`]).

use std::{path::Path, sync::Arc, time::Duration};

use anyhow::Context as _;
use tracing::warn;
use uniwrt_core::Clock;
use uniwrt_engine::{
    AlertEngine, Alerts, AlertsConfig, Bans, BansConfig, Blocklist, BlocklistConfig, BlocklistSync,
    ClientBans, ClientRecorder, ClientSteering, DriftConfig, DriftWatch, Drifts, Engine,
    EngineConfig, EventRecorder, FeedMirror, FeedMirrorConfig, FeedMirrorSync, HistoryConfig,
    LedSchedule, LedScheduleConfig, LogRecorder, MetricsRecorder, NeighborReports, NeighborsConfig,
    Notifications, Notify, NotifyConfig, Rf, RfConfig, RfScanner, SchedulesConfig, Snapshots,
    SteeringConfig, TailscaleConfig, TailscaleSync, TopologyHistory, WanMonitor, WanMonitorConfig,
    WanMonitorHandle, WlanSchedules,
};
use uniwrt_jobs::{BoxFuture, Dial, Jobs, JobsConfig, SshDial, Watch};
use uniwrt_model::{
    facts::NodeFacts,
    node::{NewNode, Node},
};
use uniwrt_node::{
    AgentLaunch, ControllerKey, Credential, HostKey, LinkConfig, SshLink, Target, pkg::via::Via,
};
use uniwrt_sim::{SimConfig, SimFleet};
use uniwrt_store::{FactsRepo, HostKeyRepo, NodeRepo, Store, Vault};
use uniwrt_syslog::{Receiver, ReceiverConfig};

use crate::{demo::DemoDial, fleet_link::FleetLink, retention::RetentionConfig, supervisor};

/// How often each node's facts are saved: recent enough for a restart to show them, rarely
/// enough to spare the disk (D-037).
const SNAPSHOT_INTERVAL: Duration = Duration::from_secs(300);
/// How long stopping waits for the links to disconnect.
const DISCONNECT_TIMEOUT: Duration = Duration::from_secs(2);
/// The simulated nodes left for the user to adopt, the last ones.
const DEMO_UNADOPTED: usize = 1;

pub(crate) struct Fleet {
    pub(crate) engine: Engine<FleetLink>,
    snapshots: Snapshots,
    history: TopologyHistory,
    clients: ClientRecorder,
    metrics: MetricsRecorder,
    logs: LogRecorder,
    events: Option<EventRecorder>,
    alerts: Option<AlertEngine>,
    /// The notifications, and the vault that keeps notifiers' secrets.
    notifications: Option<(Notifications, Vault)>,
    /// RF insight's scanner.
    rf: Option<RfScanner>,
    /// Drift detection.
    drift: Option<DriftWatch>,
    schedules: Option<WlanSchedules>,
    /// The LEDs schedule (D-138).
    leds: Option<LedSchedule>,
    wan_monitor: Option<WanMonitor>,
    tailscale: Option<TailscaleSync>,
    bans: Option<ClientBans>,
    /// DNS filtering's lists and the gateway's copy (D-133).
    blocklist: Option<BlocklistSync>,
    /// The package feed mirror (D-147).
    feeds: Option<FeedMirrorSync>,
    neighbors: Option<NeighborReports>,
    steering: Option<ClientSteering>,
    syslog: Option<Receiver>,
    /// Demo mode's world, which runs while it lives, and the dial that reaches its nodes.
    sim: Option<(SimFleet, Arc<DemoDial>)>,
    /// The simulated nodes demo mode adopted, in the sim's order.
    demo_adopted: Vec<uniwrt_core::NodeId>,
    /// How nodes fetch packages through the feed mirror (D-147).
    via: Via,
    /// What a firmware upgrade of the router this controller runs on must keep (D-166).
    own_files: Vec<std::path::PathBuf>,
    /// The catalog the feed mirror reads the upgrades on offer from.
    asu: Option<uniwrt_firmware::Asu>,
    /// Retention settings for logs, events, metrics and clients.
    retention: RetentionConfig,
}

impl Fleet {
    /// Connects to every adopted node. A node that cannot be connected to is skipped with a
    /// warning; the others are not held up by it. Syslog is received at `syslog` when given.
    pub(crate) async fn start(
        store: &Store,
        key: &ControllerKey,
        clock: Arc<dyn Clock>,
        syslog: Option<std::net::SocketAddr>,
        retention: RetentionConfig,
    ) -> anyhow::Result<Self> {
        let syslog = receive_syslog(syslog, &clock).await?;
        let mut engine_config = EngineConfig::default();
        engine_config.clients.forget_after = retention.client_retention;
        let engine = Engine::new(engine_config, Arc::clone(&clock));
        let clients = ClientRecorder::start(&engine, store.clone(), retention.clients()).await;
        for node in store.nodes().await.context("cannot read the nodes")? {
            let id = node.id;
            match link(store, &node, key, &clock).await {
                Ok(link) => {
                    let last = store.latest_facts(id).await.unwrap_or_else(|err| {
                        warn!(node_id = %id, %err, "cannot read the node's last facts");
                        None
                    });
                    let last = last.map(stamp_legacy_system);
                    engine
                        .add(id, (&node).into(), FleetLink::Ssh(link), last)
                        .await;
                }
                Err(err) => warn!(node_id = %id, "not watching the node: {err:#}"),
            }
        }
        let snapshots = Snapshots::spawn(&engine, store.clone(), SNAPSHOT_INTERVAL);
        let history = TopologyHistory::spawn(&engine, store.clone(), HistoryConfig::default());
        let metrics = MetricsRecorder::spawn(&engine, store.clone(), retention.metrics());
        let (syslog, received) = syslog.unzip();
        let logs = LogRecorder::start(&engine, store.clone(), received, retention.logs()).await;
        Ok(Self {
            engine,
            snapshots,
            history,
            clients,
            metrics,
            logs,
            events: None,
            alerts: None,
            notifications: None,
            rf: None,
            drift: None,
            schedules: None,
            leds: None,
            wan_monitor: None,
            tailscale: None,
            bans: None,
            blocklist: None,
            feeds: None,
            neighbors: None,
            steering: None,
            syslog,
            sim: None,
            demo_adopted: Vec::new(),
            via: Via::default(),
            own_files: Vec::new(),
            asu: None,
            retention,
        })
    }

    /// Simulates the fleet `config` describes, adopting all its nodes but the last (none of a
    /// factory-default gateway's fleet) into
    /// `store`, which should be empty (the demo's own), as adoption would: their host keys
    /// pinned and `controller_key` authorized on them, so management and applies reach them.
    /// Syslog is received at `syslog` when given.
    pub(crate) async fn demo(
        store: &Store,
        config: &SimConfig,
        controller_key: &ControllerKey,
        clock: Arc<dyn Clock>,
        syslog: Option<std::net::SocketAddr>,
        retention: RetentionConfig,
    ) -> anyhow::Result<Self> {
        let syslog = receive_syslog(syslog, &clock).await?;
        let sim = SimFleet::spawn(config, clock.as_ref());
        let dial = Arc::new(DemoDial::new(&sim).context("cannot make the demo's host keys")?);
        let mut engine_config = EngineConfig::default();
        engine_config.clients.forget_after = retention.client_retention;
        let engine = Engine::new(engine_config, Arc::clone(&clock));
        let clients = ClientRecorder::start(&engine, store.clone(), retention.clients()).await;
        let nodes = sim.nodes();
        // A factory-default gateway waits for the first-run wizard.
        let adopted = if config.factory {
            0
        } else {
            nodes.len().saturating_sub(DEMO_UNADOPTED).max(1)
        };
        let mut demo_adopted = Vec::with_capacity(adopted);
        for (index, node) in nodes.into_iter().enumerate().take(adopted) {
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
                .context("cannot adopt a simulated node")?;
            let link = sim.link(index).context("a simulated node has no link")?;
            let host_key = dial
                .host_key(&adopted.host)
                .context("a simulated node has no host key")?;
            store
                .pin_host_key(adopted.id, host_key.pin(clock.now()))
                .await
                .context("cannot pin a simulated node's host key")?;
            link.authorize(&controller_key.authorized_key()?);
            demo_adopted.push(adopted.id);
            engine
                .add(adopted.id, (&adopted).into(), FleetLink::Sim(link), None)
                .await;
        }
        let snapshots = Snapshots::spawn(&engine, store.clone(), SNAPSHOT_INTERVAL);
        let history = TopologyHistory::spawn(&engine, store.clone(), HistoryConfig::default());
        let metrics = MetricsRecorder::spawn(&engine, store.clone(), retention.metrics());
        let (syslog, received) = syslog.unzip();
        let logs = LogRecorder::start(&engine, store.clone(), received, retention.logs()).await;
        Ok(Self {
            engine,
            snapshots,
            history,
            clients,
            metrics,
            logs,
            events: None,
            alerts: None,
            notifications: None,
            rf: None,
            drift: None,
            schedules: None,
            leds: None,
            wan_monitor: None,
            tailscale: None,
            bans: None,
            blocklist: None,
            feeds: None,
            neighbors: None,
            steering: None,
            syslog,
            sim: Some((sim, dial)),
            demo_adopted,
            via: Via::default(),
            own_files: Vec::new(),
            asu: None,
            retention,
        })
    }

    /// A probe following whether metrics collection has degraded.
    pub(crate) fn metrics_degraded_probe(&self) -> impl Fn() -> bool + Send + Sync + 'static {
        self.metrics.degraded_probe()
    }

    /// Demo mode's first revision: the import of the simulated nodes it adopted (`None` outside
    /// demo mode, and when it adopted none).
    pub(crate) fn first_site(&self) -> anyhow::Result<Option<uniwrt_api::FirstSite>> {
        self.sim
            .as_ref()
            .filter(|_| !self.demo_adopted.is_empty())
            .map(|(sim, _)| crate::demo_site::first_site(&sim.brownfield(), &self.demo_adopted))
            .transpose()
    }

    /// The simulated node at `host`, in demo mode.
    #[cfg(test)]
    pub(crate) fn sim_link(&self, host: &str) -> Option<uniwrt_sim::SimLink> {
        self.sim.as_ref()?.1.link(host)
    }

    /// Stops the actors, saves the last snapshots and disconnects, within `deadline`: a stuck
    /// service cannot keep the controller from closing the store before the stop grace period.
    pub(crate) async fn stop_by(self, deadline: tokio::time::Instant) {
        if tokio::time::timeout_at(deadline, self.stop())
            .await
            .is_err()
        {
            warn!("fleet services still stopping at the shutdown deadline; closing anyway");
        }
    }

    /// Stops the actors, saves the last snapshots and disconnects.
    pub(crate) async fn stop(self) {
        let links: Vec<_> = self
            .engine
            .all()
            .into_iter()
            .filter_map(|(id, _)| self.engine.link(id))
            .collect();
        if let Some(syslog) = self.syslog {
            syslog.stop().await;
        }
        self.engine.shutdown().await;
        if let Some(events) = self.events {
            events.stop().await;
        }
        if let Some(alerts) = self.alerts {
            alerts.stop().await;
        }
        if let Some((notifications, _)) = self.notifications {
            notifications.stop().await;
        }
        if let Some(rf) = self.rf {
            rf.stop().await;
        }
        if let Some(schedules) = self.schedules {
            schedules.stop().await;
        }
        if let Some(leds) = self.leds {
            leds.stop().await;
        }
        if let Some(monitor) = self.wan_monitor {
            monitor.stop().await;
        }
        if let Some(tailscale) = self.tailscale {
            tailscale.stop().await;
        }
        if let Some(bans) = self.bans {
            bans.stop().await;
        }
        if let Some(blocklist) = self.blocklist {
            blocklist.stop().await;
        }
        if let Some(feeds) = self.feeds {
            feeds.stop().await;
        }
        if let Some(steering) = self.steering {
            steering.stop().await;
        }
        if let Some(neighbors) = self.neighbors {
            neighbors.stop().await;
        }
        if let Some(drift) = self.drift {
            drift.stop().await;
        }
        self.logs.stop().await;
        self.snapshots.stop().await;
        self.history.stop().await;
        self.clients.stop().await;
        self.metrics.stop().await;
        drop(self.sim);
        let disconnect = async {
            for link in &links {
                link.shutdown().await;
            }
        };
        if tokio::time::timeout(DISCONNECT_TIMEOUT, disconnect)
            .await
            .is_err()
        {
            warn!("links still connected after {DISCONNECT_TIMEOUT:?}");
        }
    }

    /// Starts recording events, from the engine and from `jobs` (the controller's start is the
    /// first), evaluating alerts over them, and notifying of the alerts (started first, so it
    /// hears of what the alert engine stores at its start); then the engine's other services,
    /// DNS filtering's lists among them, kept in `state_dir`.
    pub(crate) async fn record_events(
        &mut self,
        store: &Store,
        vault: &Vault,
        jobs: &Jobs,
        state_dir: &Path,
    ) {
        let mut config = self.retention.events();
        config.started = Some(crate::build_info::VERSION.to_owned());
        let recorder =
            EventRecorder::start(&self.engine, store.clone(), Some(jobs.subscribe()), config).await;
        self.events = Some(recorder);
        match uniwrt_notify::Sender::new(&format!("uniwrt/{}", crate::build_info::VERSION)) {
            Ok(sender) => {
                let notifications = Notifications::start(
                    &self.engine,
                    store.clone(),
                    vault.clone(),
                    sender,
                    NotifyConfig::default(),
                )
                .await;
                self.notifications = Some((notifications, vault.clone()));
            }
            Err(err) => warn!(%err, "notifications cannot start"),
        }
        let alerts = AlertEngine::start(
            &self.engine,
            store.clone(),
            Some(jobs.subscribe()),
            AlertsConfig::default(),
        )
        .await;
        self.alerts = Some(alerts);
        let rf = if self.sim.is_some() {
            // The demo shows RF insight within its first minute; its traffic never pauses.
            RfConfig {
                first_delay: Duration::from_secs(5),
                stagger: Duration::from_secs(3),
                gap: Duration::from_secs(2),
                idle_kbps: u64::MAX,
                ..RfConfig::default()
            }
        } else {
            RfConfig::default()
        };
        self.rf = Some(RfScanner::start(&self.engine, store.clone(), rf).await);
        match DriftWatch::start(
            &self.engine,
            store.clone(),
            Some(jobs.subscribe()),
            DriftConfig::default(),
        )
        .await
        {
            Ok(drift) => self.drift = Some(drift),
            Err(err) => warn!(%err, "drift detection cannot start"),
        }
        self.schedules = Some(WlanSchedules::start(
            &self.engine,
            store.clone(),
            Some(jobs.subscribe()),
            SchedulesConfig::default(),
        ));
        self.leds = Some(LedSchedule::start(
            &self.engine,
            store.clone(),
            Some(jobs.subscribe()),
            LedScheduleConfig::default(),
        ));
        self.tailscale = Some(TailscaleSync::start(
            &self.engine,
            store.clone(),
            Some(vault.clone()),
            Some(jobs.subscribe()),
            TailscaleConfig::default(),
        ));
        self.bans = Some(ClientBans::start(
            &self.engine,
            store.clone(),
            Some(jobs.subscribe()),
            BansConfig::default(),
        ));
        tokio::spawn(crate::recollect::after_swaps(
            self.engine.clone(),
            jobs.subscribe(),
        ));
        let neighbors = NeighborReports::start(
            &self.engine,
            store.clone(),
            Some(jobs.subscribe()),
            NeighborsConfig::default(),
        );
        self.steering = Some(ClientSteering::start(
            &self.engine,
            store.clone(),
            Some(jobs.subscribe()),
            neighbors.own_reports(),
            SteeringConfig::default(),
        ));
        self.neighbors = Some(neighbors);
        self.filter_dns(store, jobs, state_dir).await;
        self.mirror_feeds(store, state_dir).await;
    }

    /// Keeps the package feed mirror in `state_dir` (made up in demo mode); without its
    /// directory it doesn't run, with a warning.
    async fn mirror_feeds(&mut self, store: &Store, state_dir: &Path) {
        match crate::feeds::open(state_dir, self.sim.is_some()).await {
            Ok(mirror) => {
                // Demo mode's feeds are made up: no next release of theirs exists.
                let next = self.asu.clone().filter(|_| self.sim.is_none()).map(|asu| {
                    uniwrt_engine::NextSource(Arc::new(crate::feeds_next::OfficialNext {
                        asu,
                        store: store.clone(),
                    }))
                });
                let config = FeedMirrorConfig {
                    via: self.via.clone(),
                    next,
                    ..FeedMirrorConfig::default()
                };
                self.feeds = Some(FeedMirrorSync::start(
                    &self.engine,
                    store.clone(),
                    mirror,
                    config,
                ));
            }
            Err(err) => warn!("The feed mirror cannot start: {err:#}"),
        }
    }

    /// Nodes fetch their packages through the feed mirror on the HTTPS listener's `port`
    /// (D-147), while it runs with its setting on. Before [`Fleet::jobs`] and
    /// [`Fleet::record_events`].
    pub(crate) fn fetch_packages_through(&mut self, port: u16) {
        self.via = Via::new(port);
    }

    /// The controller's own files, which a firmware upgrade of the router it runs on must keep
    /// (D-166; empty unless it runs from the OpenWrt package). Before [`Fleet::jobs`].
    pub(crate) fn keep_own_files(&mut self, files: Vec<std::path::PathBuf>) {
        self.own_files = files;
    }

    /// The feed mirror keeps what the upgrades `asu` offers would need (D-147). Before
    /// [`Fleet::record_events`].
    pub(crate) fn keep_upgrades_from(&mut self, asu: Option<uniwrt_firmware::Asu>) {
        self.asu = asu;
    }

    /// The feed mirror's handle, once [`Fleet::mirror_feeds`] started it.
    pub(crate) fn feeds(&self) -> Option<FeedMirror> {
        self.feeds.as_ref().map(FeedMirrorSync::handle)
    }

    /// Drift detection's handle, once [`Fleet::record_events`] started it.
    pub(crate) fn drift(&self) -> Option<Drifts> {
        self.drift.as_ref().map(DriftWatch::handle)
    }

    /// Keeps DNS filtering's lists in `state_dir` (made up in demo mode) and the gateway's copy
    /// of them; without the lists' directory it doesn't run, with a warning.
    async fn filter_dns(&mut self, store: &Store, jobs: &Jobs, state_dir: &Path) {
        match crate::blocklists::open(state_dir, self.sim.is_some()).await {
            Ok(lists) => {
                self.blocklist = Some(BlocklistSync::start(
                    &self.engine,
                    store.clone(),
                    lists,
                    Some(jobs.subscribe()),
                    BlocklistConfig::default(),
                ));
            }
            Err(err) => warn!("DNS filtering cannot start: {err:#}"),
        }
    }

    /// DNS filtering's handle, once [`Fleet::filter_dns`] started it.
    pub(crate) fn blocklist(&self) -> Option<Blocklist> {
        self.blocklist.as_ref().map(BlocklistSync::handle)
    }

    /// Starts the WAN quality monitor (D-144).
    pub(crate) fn monitor_wan(&mut self, store: &Store) {
        let config = WanMonitorConfig::default();
        self.wan_monitor = Some(WanMonitor::start(&self.engine, store.clone(), config));
    }

    /// The WAN quality monitor's handle, once [`Fleet::monitor_wan`] started it.
    pub(crate) fn wan_monitor(&self) -> Option<WanMonitorHandle> {
        self.wan_monitor.as_ref().map(WanMonitor::handle)
    }

    /// The client bans' handle, once [`Fleet::record_events`] started them.
    pub(crate) fn bans(&self) -> Option<Bans> {
        self.bans.as_ref().map(ClientBans::handle)
    }

    /// RF insight's handle, once [`Fleet::record_events`] started it.
    pub(crate) fn rf(&self) -> Option<Rf> {
        self.rf.as_ref().map(RfScanner::handle)
    }

    /// The alert engine's handle, once [`Fleet::record_events`] started it.
    pub(crate) fn alerts(&self) -> Option<Alerts> {
        self.alerts.as_ref().map(AlertEngine::handle)
    }

    /// The notifications' handle and the vault, once [`Fleet::record_events`] started them.
    pub(crate) fn notify(&self) -> Option<(Notify, Vault)> {
        self.notifications
            .as_ref()
            .map(|(notifications, vault)| (notifications.handle(), vault.clone()))
    }

    /// The job runner over this fleet: the nodes it adopts join the engine. Demo mode adopts
    /// the simulated nodes.
    pub(crate) async fn jobs(
        &self,
        store: &Store,
        vault: Vault,
        key: &ControllerKey,
        clock: Arc<dyn Clock>,
    ) -> anyhow::Result<Jobs> {
        let demo = self.sim.as_ref().map(|(_, dial)| Arc::clone(dial));
        let dial = match &demo {
            Some(demo) => Arc::clone(demo) as Arc<dyn Dial>,
            None => Arc::new(SshDial::default()),
        };
        Jobs::start(JobsConfig {
            store: store.clone(),
            vault,
            clock: Arc::clone(&clock),
            key: key.clone(),
            dial: Some(dial),
            watch: Arc::new(Watcher {
                engine: self.engine.clone(),
                key: key.clone(),
                clock,
                demo,
            }),
            via: self.via.clone(),
            own_files: self.own_files.clone(),
        })
        .await
        .context("cannot start the jobs")
    }
}

/// Gives stored facts from before `SystemFacts::collected_at` existed that timestamp from the
/// whole snapshot, so a later partial refresh of another set cannot make stale uptime look fresh.
fn stamp_legacy_system(mut facts: NodeFacts) -> NodeFacts {
    if facts.system.collected_at.is_none() {
        facts.system.collected_at = Some(facts.collected_at);
    }
    facts
}

/// Watches whether the metrics recorder has degraded, failing readiness (`/api/v1/health`)
/// when one of its tasks panicked or stopped so metrics collection is no longer running.
pub(crate) fn watch_metrics<F>(
    health: &uniwrt_api::HealthState,
    degraded: F,
) -> supervisor::Supervised
where
    F: Fn() -> bool + Send + Sync + 'static,
{
    let task_health = health.clone();
    let degraded = Arc::new(degraded);
    supervisor::spawn_observed("metrics", health, false, move |mut stopped| {
        let health = task_health.clone();
        let degraded = Arc::clone(&degraded);
        async move {
            let mut check = tokio::time::interval(Duration::from_secs(1));
            check.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            let mut pulse = supervisor::pulse();
            loop {
                if degraded() {
                    return;
                }
                tokio::select! {
                    _ = check.tick() => {
                        if degraded() {
                            return;
                        }
                    }
                    _ = pulse.tick() => {
                        if degraded() {
                            return;
                        }
                        health.beat("metrics");
                    }
                    () = supervisor::wait_stopped(&mut stopped) => return,
                }
            }
        }
    })
}

/// The syslog receiver on UDP and TCP at `addr`, when given.
async fn receive_syslog(
    addr: Option<std::net::SocketAddr>,
    clock: &Arc<dyn Clock>,
) -> anyhow::Result<
    Option<(
        Receiver,
        tokio::sync::mpsc::Receiver<uniwrt_syslog::Received>,
    )>,
> {
    let Some(addr) = addr else {
        return Ok(None);
    };
    let config = ReceiverConfig {
        udp: Some(addr),
        tcp: Some(addr),
        ..ReceiverConfig::default()
    };
    let receiver = Receiver::bind(&config, Arc::clone(clock))
        .await
        .with_context(|| format!("cannot listen for syslog on {addr}"))?;
    tracing::info!(%addr, "receiving syslog over UDP and TCP");
    Ok(Some(receiver))
}

/// Watches each node the job runner adopts over an SSH link, as [`Fleet::start`] does with the
/// nodes adopted before; in demo mode, over the simulated node's link.
pub(crate) struct Watcher {
    pub(crate) engine: Engine<FleetLink>,
    pub(crate) key: ControllerKey,
    pub(crate) clock: Arc<dyn Clock>,
    pub(crate) demo: Option<Arc<DemoDial>>,
}

impl Watcher {
    fn link(&self, node: &Node, host_key: HostKey) -> FleetLink {
        match self.demo.as_ref().and_then(|demo| demo.link(&node.host)) {
            Some(link) => FleetLink::Sim(link),
            None => FleetLink::Ssh(ssh_link(node, host_key, &self.key, &self.clock)),
        }
    }
}

impl Watch for Watcher {
    fn watch(&self, node: Node, host_key: HostKey, facts: NodeFacts) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            let link = self.link(&node, host_key);
            self.engine
                .add(node.id, (&node).into(), link, Some(facts))
                .await;
        })
    }

    fn moved(&self, node: Node, host_key: HostKey) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            let link = self.link(&node, host_key);
            self.engine.add(node.id, (&node).into(), link, None).await;
        })
    }

    fn unwatch(&self, node: uniwrt_core::NodeId) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            self.engine.remove(node).await;
        })
    }
}

async fn link(
    store: &Store,
    node: &Node,
    key: &ControllerKey,
    clock: &Arc<dyn Clock>,
) -> anyhow::Result<SshLink> {
    let pin = store
        .host_key(node.id)
        .await?
        .context("no host key is pinned for it")?;
    let host_key = HostKey::from_pin(&pin).context("its pinned host key is invalid")?;
    Ok(ssh_link(node, host_key, key, clock))
}

/// A link to the node with the controller's key, which runs the agent's bundle.
fn ssh_link(
    node: &Node,
    host_key: HostKey,
    key: &ControllerKey,
    clock: &Arc<dyn Clock>,
) -> SshLink {
    let mut config = LinkConfig::new(
        Target::new(node.host.clone(), node.port),
        host_key,
        Credential::Key(key.clone()),
    );
    config.agent = Some(AgentLaunch::Bundle);
    SshLink::spawn(config, Arc::clone(clock))
}

#[cfg(test)]
mod tests {
    use std::{sync::Arc, time::Duration};

    use tokio::net::TcpListener;
    use uniwrt_core::{MacAddr, SystemClock};
    use uniwrt_model::{
        node::{NewNode, NodeRole},
        status::NodeState,
    };
    use uniwrt_node::{ControllerKey, HostKey};
    use uniwrt_store::{HostKeyRepo, NodeRepo, Store};

    use super::{Fleet, stamp_legacy_system};
    use crate::retention::RetentionConfig;

    #[test]
    fn legacy_stored_facts_get_their_system_collection_time() {
        let at = uniwrt_core::Timestamp::from_unix_secs(1_700_000_000);
        let mut legacy = uniwrt_model::facts::NodeFacts {
            collected_at: at,
            ..Default::default()
        };
        legacy.system.collected_at = None;
        let stamped = stamp_legacy_system(legacy);
        assert_eq!(stamped.system.collected_at, Some(at));
        let later = uniwrt_core::Timestamp::from_unix_secs(1_700_000_100);
        let mut current = stamped;
        current.system.collected_at = Some(later);
        current.collected_at = later;
        assert_eq!(
            stamp_legacy_system(current).system.collected_at,
            Some(later)
        );
    }

    fn new_node(last_octet: u8, port: u16) -> NewNode {
        NewNode {
            name: format!("ap{last_octet}"),
            mac: MacAddr::new([2, 0, 0, 0, 0, last_octet]),
            board_name: "hwsim".to_owned(),
            host: "127.0.0.1".to_owned(),
            port,
            role: NodeRole::Ap,
        }
    }

    #[tokio::test]
    async fn pinned_nodes_are_watched_and_unpinned_ones_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let clock = Arc::new(SystemClock);
        let store = Store::open(dir.path().join("uniwrt.db"), clock.clone())
            .await
            .unwrap();
        // Nothing listens on the port: the node stays offline.
        let port = TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let key = ControllerKey::generate().unwrap();
        let pinned = store.create_node(new_node(1, port)).await.unwrap();
        let host_key =
            HostKey::parse(&ControllerKey::generate().unwrap().authorized_key().unwrap()).unwrap();
        store
            .pin_host_key(pinned.id, host_key.pin(pinned.created_at))
            .await
            .unwrap();
        let unpinned = store.create_node(new_node(2, port)).await.unwrap();

        let fleet = Fleet::start(&store, &key, clock, None, RetentionConfig::default())
            .await
            .unwrap();
        let view = fleet.engine.node(pinned.id).unwrap();
        assert_eq!(view.status.state, NodeState::Offline);
        assert!(fleet.engine.node(unpinned.id).is_none());
        tokio::time::timeout(Duration::from_secs(5), fleet.stop())
            .await
            .unwrap();
        store.close().await;
    }

    #[tokio::test]
    async fn the_demo_adopts_and_watches_all_simulated_nodes_but_the_last() {
        let dir = tempfile::tempdir().unwrap();
        let clock = Arc::new(SystemClock);
        let store = Store::open(dir.path().join("uniwrt.db"), clock.clone())
            .await
            .unwrap();
        // Syslog on a free port of loopback.
        let syslog = "127.0.0.1:0".parse().ok();
        let key = ControllerKey::generate().unwrap();
        let fleet = Fleet::demo(
            &store,
            &uniwrt_sim::SimConfig::default(),
            &key,
            clock,
            syslog,
            RetentionConfig::default(),
        )
        .await
        .unwrap();
        assert!(
            fleet
                .syslog
                .as_ref()
                .and_then(uniwrt_syslog::Receiver::udp_addr)
                .is_some()
        );
        // The last access point waits to be adopted (`demo::tests`).
        let nodes = store.nodes().await.unwrap();
        assert_eq!(nodes.len(), 3);
        assert_eq!(nodes[0].role, NodeRole::Gateway);
        let online = || {
            nodes.iter().all(|node| {
                fleet.engine.node(node.id).map(|view| view.status.state) == Some(NodeState::Online)
            })
        };
        tokio::time::timeout(Duration::from_secs(5), async {
            while !online() {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("the simulated nodes come online");
        tokio::time::timeout(Duration::from_secs(5), fleet.stop())
            .await
            .unwrap();
        store.close().await;
    }

    #[tokio::test]
    async fn a_degraded_metrics_recorder_fails_readiness_and_a_clean_stop_does_not() {
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };

        use uniwrt_api::HealthState;

        let health = HealthState::default();
        let degraded = Arc::new(AtomicBool::new(false));
        let task = crate::fleet::watch_metrics(&health, {
            let degraded = Arc::clone(&degraded);
            move || degraded.load(Ordering::Relaxed)
        });
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if health
                    .snapshot()
                    .checks
                    .iter()
                    .any(|check| check.name == "metrics" && check.ok)
                {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the metrics task reports healthy at start");
        assert!(health.snapshot().ready);

        degraded.store(true, Ordering::Relaxed);
        tokio::time::timeout(Duration::from_secs(5), async {
            while health.snapshot().ready {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("a degraded recorder fails readiness");
        let snapshot = health.snapshot();
        assert!(snapshot.checks.contains(&uniwrt_api::HealthCheck {
            name: "metrics",
            ok: false,
        }));
        task.stop().await;

        // A clean stop does not leave readiness failed.
        let health = HealthState::default();
        let task = crate::fleet::watch_metrics(&health, || false);
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if health
                    .snapshot()
                    .checks
                    .iter()
                    .any(|check| check.name == "metrics")
                {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the metrics task registers");
        task.stop().await;
        assert!(health.snapshot().ready);
    }
}
