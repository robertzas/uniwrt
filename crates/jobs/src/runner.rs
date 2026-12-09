//! [`Jobs`]: starts jobs, one at a time per target, runs each in its own task, and keeps their
//! history in the store.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use tokio::{
    sync::{Semaphore, broadcast},
    task::AbortHandle,
};
use tracing::{Instrument as _, info, info_span, warn};
use uniwrt_core::{BackupId, Clock, JobId, NodeId, RevisionId, UserId};
use uniwrt_model::{
    apply::ApplyPlan,
    discovery::DiscoveryReport,
    facts::NodeFacts,
    inventory::BackupReason,
    job::{Job, JobError, JobErrorCode, JobKind, JobResume, NewJob},
    node::Node,
};
use uniwrt_node::{ControllerKey, HostKey, Target, pkg::via::Via};
use uniwrt_store::{
    BackupRepo as _, FactsRepo as _, JobRepo as _, NodeRepo as _, RevisionRepo as _, Store, Vault,
    ZtpRepo as _,
};

use crate::{
    AdoptRequest, BoxFuture, Dial, Error, ImportDraft, ImportScope, Result,
    adopt::{self, STEPS},
    apply, backup,
    discovery::Discovery,
    manage,
    progress::Progress,
    restart, upgrade, wpad,
};

/// How many job updates a slow subscriber may fall behind before it lags.
const UPDATES: usize = 64;
/// Adoptions running at once; more wait for a slot. Each holds a login and its backup (up to
/// 32 MiB) in memory.
const ADOPTIONS: usize = 4;

/// Starts watching nodes as they are adopted: the engine, as the server composes it.
pub trait Watch: Send + Sync + 'static {
    /// Watches a node just adopted, which shows `facts` until fresh ones arrive.
    fn watch(&self, node: Node, host_key: HostKey, facts: NodeFacts) -> BoxFuture<'_, ()>;

    /// Watches a node at its new address (`node.host`), which an apply moved it to.
    fn moved(&self, node: Node, host_key: HostKey) -> BoxFuture<'_, ()>;

    /// Stops watching a node that leaves the site (D-131), before its footprint goes; done once
    /// its link is closed.
    fn unwatch(&self, node: NodeId) -> BoxFuture<'_, ()>;
}

/// What [`Jobs::start`] needs.
pub struct JobsConfig {
    pub store: Store,
    pub vault: Vault,
    pub clock: Arc<dyn Clock>,
    /// The key that adopted nodes trust.
    pub key: ControllerKey,
    /// How to reach nodes; `None` where nothing can be adopted (some tests).
    pub dial: Option<Arc<dyn Dial>>,
    pub watch: Arc<dyn Watch>,
    /// How nodes fetch packages through the controller's feed mirror (D-147); the default never
    /// does.
    pub via: Via,
    /// The controller's own files that a firmware upgrade of the router it runs on must keep (its
    /// database, master key file and binary; D-166), when it runs from the OpenWrt package;
    /// empty otherwise, which refuses that upgrade.
    pub own_files: Vec<std::path::PathBuf>,
}

/// The job runner. Clones share it.
#[derive(Clone)]
pub struct Jobs {
    pub(crate) shared: Arc<Shared>,
}

pub(crate) struct Shared {
    pub(crate) store: Store,
    pub(crate) vault: Vault,
    pub(crate) clock: Arc<dyn Clock>,
    pub(crate) key: ControllerKey,
    pub(crate) dial: Option<Arc<dyn Dial>>,
    pub(crate) watch: Arc<dyn Watch>,
    pub(crate) via: Via,
    pub(crate) own_files: Vec<std::path::PathBuf>,
    pub(crate) adoptions: Semaphore,
    pub(crate) timing: apply::ApplyTiming,
    discovery: Discovery,
    updates: broadcast::Sender<Arc<Job>>,
    running: Mutex<Running>,
}

/// The jobs running now and the targets they hold.
#[derive(Default)]
struct Running {
    /// Each job's targets, and its task unless it runs in another job's (a child, [`Shared::claim`]).
    tasks: BTreeMap<JobId, (Vec<String>, Option<AbortHandle>)>,
    targets: BTreeSet<String>,
}

impl Shared {
    /// Announces a job's new state; nobody listening is fine.
    pub(crate) fn announce(&self, job: &Job) {
        let _ = self.updates.send(Arc::new(job.clone()));
    }

    /// Releases a finished job's target.
    pub(crate) fn finished(&self, id: JobId) {
        let mut running = self.running();
        if let Some((keys, _)) = running.tasks.remove(&id) {
            for key in keys {
                running.targets.remove(&key);
            }
        }
    }

    fn running(&self) -> MutexGuard<'_, Running> {
        self.running.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Records a job that runs inside the calling job's task (an apply an adoption starts,
    /// D-107), holding `keys` meanwhile; they are released when it finishes or the guard drops.
    pub(crate) async fn claim(
        self: &Arc<Self>,
        keys: Vec<String>,
        new: NewJob,
    ) -> Result<(Progress, Release)> {
        let job = self.create(&keys, new).await?;
        self.running().tasks.insert(job.id, (keys, None));
        let release = Release(Arc::clone(self), job.id);
        Ok((Progress::new(job, Arc::clone(self)), release))
    }

    /// Holds `keys` and records the job, or fails busy when another job holds one.
    async fn create(&self, keys: &[String], new: NewJob) -> Result<Job> {
        {
            let mut running = self.running();
            if keys.iter().any(|key| running.targets.contains(key)) {
                return Err(Error::Busy { target: new.target });
            }
            running.targets.extend(keys.iter().cloned());
        }
        let job = match self.store.create_job(new).await {
            Ok(job) => job,
            Err(err) => {
                let mut running = self.running();
                for key in keys {
                    running.targets.remove(key);
                }
                return Err(err.into());
            }
        };
        info!(job_id = %job.id, kind = ?job.kind, target = %job.target, "starting a job");
        self.announce(&job);
        Ok(job)
    }

    /// Whether a job holds `target`.
    pub(crate) fn busy(&self, target: &str) -> bool {
        self.running().targets.contains(target)
    }
}

impl Jobs {
    /// Fails the jobs that a stop interrupted, then accepts new ones.
    pub async fn start(config: JobsConfig) -> Result<Self> {
        Self::start_with(config, apply::ApplyTiming::default()).await
    }

    /// [`start`](Self::start) with the apply's `timing`, for tests that can't wait
    /// production's timers.
    pub async fn start_with(config: JobsConfig, timing: apply::ApplyTiming) -> Result<Self> {
        let resumable = config.store.resumable_jobs().await?;
        let interrupted = config.store.interrupt_jobs(interrupted()).await?;
        if interrupted > 0 {
            warn!(interrupted, "jobs were interrupted by the last stop");
        }
        let jobs = Self {
            shared: Arc::new(Shared {
                store: config.store,
                vault: config.vault,
                discovery: Discovery::new(config.dial.clone(), Arc::clone(&config.clock)),
                clock: config.clock,
                key: config.key,
                dial: config.dial,
                watch: config.watch,
                via: config.via,
                own_files: config.own_files,
                adoptions: Semaphore::new(ADOPTIONS),
                timing,
                updates: broadcast::channel(UPDATES).0,
                running: Mutex::default(),
            }),
        };
        for (job, resume) in resumable {
            jobs.resume(&job, resume);
        }
        Ok(jobs)
    }

    /// Goes on with a job the last stop left running with a resume record (D-166).
    fn resume(&self, job: &Job, resume: JobResume) {
        info!(job_id = %job.id, kind = ?job.kind, "resuming a job after the controller's restart");
        match resume {
            JobResume::Reboot { node, boot_id } => {
                let keys = job.nodes.iter().map(|n| manage::target(n.node)).collect();
                let names = job.nodes.len();
                self.run_job(keys, job, move |shared, progress| {
                    crate::reboot::resume(shared, node, boot_id, names, progress)
                });
            }
            JobResume::Upgrade {
                node,
                boot_id,
                after,
            } => {
                let keys = vec![manage::target(node)];
                self.run_job(keys, job, move |shared, progress| {
                    upgrade::local::resume(shared, node, boot_id, after, progress)
                });
            }
        }
    }

    /// Whether a job holds `node` now (one job at a time per node).
    pub fn holds(&self, node: NodeId) -> bool {
        self.shared.busy(&manage::target(node))
    }

    /// Whether nodes can be adopted here: not without a dial.
    pub fn can_adopt(&self) -> bool {
        self.shared.dial.is_some()
    }

    /// Reads a node's host key for the user to confirm (trust on first use).
    pub async fn probe(&self, target: &Target) -> Result<HostKey> {
        let dial = self.shared.dial.as_ref().ok_or(Error::Unavailable)?;
        Ok(dial.probe(target).await?)
    }

    /// Starts adopting a node, and returns the job as it starts; [`subscribe`](Self::subscribe)
    /// or [`job`](Self::job) follow it. One job at a time per target.
    pub async fn adopt(&self, request: AdoptRequest, by: Option<UserId>) -> Result<Job> {
        if self.shared.dial.is_none() {
            return Err(Error::Unavailable);
        }
        let target = request.target.to_string();
        let mut keys = vec![target.to_lowercase()];
        let steps = match &request.port {
            // The lend changes the gateway's network: no other job there meanwhile.
            Some(path) => {
                keys.push(manage::target(path.gateway));
                adopt::PORT_STEPS.to_vec()
            }
            None => STEPS.to_vec(),
        };
        let job = NewJob {
            kind: JobKind::Adopt,
            target,
            node: None,
            revision: None,
            created_by: by,
            steps,
            nodes: Vec::new(),
        };
        self.spawn(keys, job, |shared, progress| {
            adopt::run(shared, request, progress)
        })
        .await
    }

    /// Starts enabling management on a node (`enable`), or turning it off, and returns the job
    /// as it starts. One job at a time per node.
    pub async fn manage(&self, node: NodeId, enable: bool, by: Option<UserId>) -> Result<Job> {
        if self.shared.dial.is_none() {
            return Err(Error::Unavailable);
        }
        let node = self
            .shared
            .store
            .node(node)
            .await?
            .ok_or(Error::NoNode(node))?;
        let job = manage::job(&node, enable, by);
        self.spawn(
            vec![manage::target(node.id)],
            job,
            move |shared, progress| manage::run(shared, node, enable, progress),
        )
        .await
    }

    /// Starts backing up `nodes` (observe mode too: nothing changes on them) for `reason`
    /// (D-126) and returns the job as it starts. It holds each node like any job on it.
    pub async fn back_up(
        &self,
        nodes: &[NodeId],
        reason: BackupReason,
        by: Option<UserId>,
    ) -> Result<Job> {
        if self.shared.dial.is_none() {
            return Err(Error::Unavailable);
        }
        if nodes.is_empty() {
            return Err(Error::Failed("no node to back up".to_owned()));
        }
        let mut found = Vec::with_capacity(nodes.len());
        for &id in nodes {
            found.push(self.shared.store.node(id).await?.ok_or(Error::NoNode(id))?);
        }
        let job = backup::job(&found, by);
        let keys = found.iter().map(|node| manage::target(node.id)).collect();
        self.spawn(keys, job, move |shared, progress| {
            backup::run(shared, found, reason, progress)
        })
        .await
    }

    /// Starts restoring `backup`'s configuration onto its managed node as a transaction
    /// (D-126) and returns the job as it starts. On the gateway this controller runs on, the
    /// admin's `browser` may prove its LAN (D-166).
    pub async fn restore(
        &self,
        node: NodeId,
        backup: BackupId,
        browser: Option<std::net::IpAddr>,
        by: Option<UserId>,
    ) -> Result<Job> {
        if self.shared.dial.is_none() {
            return Err(Error::Unavailable);
        }
        let found = self
            .shared
            .store
            .node(node)
            .await?
            .ok_or(Error::NoNode(node))?;
        let kept = self
            .shared
            .store
            .backups(node)
            .await?
            .into_iter()
            .find(|kept| kept.id == backup)
            .ok_or(Error::NoBackup(node, backup))?;
        if found.mode != uniwrt_model::node::NodeMode::Managed {
            return Err(Error::Observed(found.id));
        }
        let job = backup::restore::job(&found, &kept, by);
        self.spawn(
            vec![manage::target(found.id)],
            job,
            move |shared, progress| backup::restore::run(shared, found, backup, browser, progress),
        )
        .await
    }

    /// Starts swapping a managed node's basic wpad for the full one (D-089) and returns the job
    /// as it starts. One job at a time per node.
    pub async fn wpad(&self, node: NodeId, by: Option<UserId>) -> Result<Job> {
        if self.shared.dial.is_none() {
            return Err(Error::Unavailable);
        }
        let node = self
            .shared
            .store
            .node(node)
            .await?
            .ok_or(Error::NoNode(node))?;
        if node.mode != uniwrt_model::node::NodeMode::Managed {
            return Err(Error::Observed(node.id));
        }
        let job = wpad::job(&node, by);
        self.spawn(
            vec![manage::target(node.id)],
            job,
            move |shared, progress| wpad::run(shared, node, progress),
        )
        .await
    }

    /// Starts restarting the radios still catching up after a channel switch on `nodes`, one
    /// node at a time (D-116; the nightly window's), and returns the job as it starts. Every
    /// node must be managed; it holds each of them like any job on it.
    pub async fn restart_radios(&self, nodes: &[NodeId]) -> Result<Job> {
        if self.shared.dial.is_none() {
            return Err(Error::Unavailable);
        }
        if nodes.is_empty() {
            return Err(Error::Failed("no node to restart radios on".to_owned()));
        }
        let mut found = Vec::with_capacity(nodes.len());
        for &id in nodes {
            let node = self.shared.store.node(id).await?.ok_or(Error::NoNode(id))?;
            if node.mode != uniwrt_model::node::NodeMode::Managed {
                return Err(Error::Observed(node.id));
            }
            found.push(node);
        }
        let job = restart::job(&found);
        let keys = found.iter().map(|node| manage::target(node.id)).collect();
        self.spawn(keys, job, move |shared, progress| {
            restart::run(shared, found, progress)
        })
        .await
    }

    /// Starts restarting `nodes`, one at a time as an apply orders them (farthest from the
    /// gateway first, the gateway last; D-137), and returns the job as it starts. Every node
    /// must be managed; it holds each of them like any job on it.
    pub async fn reboot(&self, nodes: &[NodeId], by: Option<UserId>) -> Result<Job> {
        if self.shared.dial.is_none() {
            return Err(Error::Unavailable);
        }
        if nodes.is_empty() {
            return Err(Error::Failed("no node to restart".to_owned()));
        }
        let mut adopted = Vec::new();
        for node in self.shared.store.nodes().await? {
            let facts = self.shared.store.latest_facts(node.id).await?;
            adopted.push((node, facts));
        }
        let mut chosen = Vec::with_capacity(nodes.len());
        for &id in nodes {
            let (node, _) = adopted
                .iter()
                .find(|(node, _)| node.id == id)
                .ok_or(Error::NoNode(id))?;
            if node.mode != uniwrt_model::node::NodeMode::Managed {
                return Err(Error::Observed(id));
            }
            if !chosen.contains(&id) {
                chosen.push(id);
            }
        }
        let mut order =
            crate::rollout::order::sort(&adopted, &chosen, None).map_err(Error::Refused)?;
        // The router this controller runs on goes last: the controller stops with it, and
        // resumes the job once it is back (D-166).
        order.sort_by_key(|id| {
            adopted
                .iter()
                .any(|(node, _)| node.id == *id && node.is_local())
        });
        let found: Vec<_> = order
            .iter()
            .filter_map(|id| adopted.iter().find(|(node, _)| node.id == *id))
            .map(|(node, _)| node.clone())
            .collect();
        let job = crate::reboot::job(&found, by);
        let keys = found.iter().map(|node| manage::target(node.id)).collect();
        self.spawn(keys, job, move |shared, progress| {
            crate::reboot::run(shared, found, progress)
        })
        .await
    }

    /// Starts upgrading a managed node's firmware with `request`'s image (D-124) and returns
    /// the job as it starts. One job at a time per node.
    pub async fn upgrade(&self, request: crate::UpgradeRequest, by: Option<UserId>) -> Result<Job> {
        if self.shared.dial.is_none() {
            return Err(Error::Unavailable);
        }
        let node = self
            .shared
            .store
            .node(request.node)
            .await?
            .ok_or(Error::NoNode(request.node))?;
        if node.mode != uniwrt_model::node::NodeMode::Managed {
            return Err(Error::Observed(node.id));
        }
        upgrade::local::packaged(&self.shared, &node)?;
        if request.images.is_empty() {
            return Err(Error::Failed("the upgrade has no image".to_owned()));
        }
        let job = upgrade::job(&node, &request, by);
        self.spawn(
            vec![manage::target(node.id)],
            job,
            move |shared, progress| upgrade::run(shared, node, request, progress),
        )
        .await
    }

    /// The plan of applying the site's latest revision now: what each node would get, read
    /// fresh from the nodes. Nothing changes on them.
    pub async fn plan(&self) -> Result<ApplyPlan> {
        self.plan_for(None).await
    }

    /// [`Self::plan`] for an admin whose browser is at `browser`: on the gateway this
    /// controller runs on, an address that may prove its LAN after a change (D-166).
    pub async fn plan_for(&self, browser: Option<std::net::IpAddr>) -> Result<ApplyPlan> {
        if self.shared.dial.is_none() {
            return Err(Error::Unavailable);
        }
        let revision = self
            .shared
            .store
            .head_revision()
            .await?
            .ok_or(Error::NoRevision)?;
        let nodes = self.shared.store.nodes().await?;
        apply::plan(&self.shared, &revision, nodes, browser)
            .await
            .map_err(|err| Error::Failed(err.message))
    }

    /// The draft of importing what every adopted node holds into the site's latest revision
    /// (brownfield import, D-072): read fresh from the nodes, its secrets sealed, for the
    /// caller to show and commit. Nothing changes on the nodes; not while an apply runs. With a
    /// `scope`, only that drift is imported ([`ImportScope`]).
    pub async fn import(&self, scope: Option<&ImportScope>) -> Result<ImportDraft> {
        if self.shared.dial.is_none() {
            return Err(Error::Unavailable);
        }
        if self.shared.running().targets.contains(apply::TARGET) {
            return Err(Error::Busy {
                target: "the configuration".to_owned(),
            });
        }
        let head = self
            .shared
            .store
            .head_revision()
            .await?
            .ok_or(Error::NoRevision)?;
        let nodes = self.shared.store.nodes().await?;
        crate::import::draft(&self.shared, &head, nodes, scope).await
    }

    /// Starts applying the site's latest revision, which must be `revision` (the one the user
    /// reviewed), to every managed node, and returns the job as it starts. One apply at a
    /// time, and none while another job runs on a managed node.
    pub async fn apply(&self, revision: RevisionId, by: Option<UserId>) -> Result<Job> {
        self.apply_for(revision, by, None).await
    }

    /// [`Self::apply`] for an admin whose browser is at `browser`, which may prove the LAN of
    /// the gateway this controller runs on after the change (D-166).
    pub async fn apply_for(
        &self,
        revision: RevisionId,
        by: Option<UserId>,
        browser: Option<std::net::IpAddr>,
    ) -> Result<Job> {
        if self.shared.dial.is_none() {
            return Err(Error::Unavailable);
        }
        let head = self
            .shared
            .store
            .head_revision()
            .await?
            .ok_or(Error::NoRevision)?;
        if head.meta.id != revision {
            return Err(Error::Stale {
                revision,
                head: head.meta.id,
            });
        }
        let nodes = self.shared.store.nodes().await?;
        let job = apply::job(&head, &nodes, by);
        let keys = std::iter::once(apply::TARGET.to_owned())
            .chain(
                nodes
                    .iter()
                    .filter(|node| node.mode == uniwrt_model::node::NodeMode::Managed)
                    .map(|node| manage::target(node.id)),
            )
            .collect();
        self.spawn(keys, job, move |shared, progress| {
            apply::run(shared, head, nodes, browser, progress)
        })
        .await
    }

    /// Starts trying `test`'s WAN on the gateway, which must be managed, and returns the job as
    /// it starts (D-075). It holds the configuration, as an apply does: one at a time, never
    /// while one runs.
    pub async fn test_wan(&self, test: crate::WanTest, by: Option<UserId>) -> Result<Job> {
        if self.shared.dial.is_none() {
            return Err(Error::Unavailable);
        }
        let head = self
            .shared
            .store
            .head_revision()
            .await?
            .ok_or(Error::NoRevision)?;
        let gateway = self
            .shared
            .store
            .nodes()
            .await?
            .into_iter()
            .find(|node| node.role == uniwrt_model::node::NodeRole::Gateway)
            .ok_or(Error::NoGateway)?;
        if gateway.mode != uniwrt_model::node::NodeMode::Managed {
            return Err(Error::Observed(gateway.id));
        }
        let job = crate::wan_test::job(&gateway, &test, by);
        let keys = vec![apply::TARGET.to_owned(), manage::target(gateway.id)];
        self.spawn(keys, job, move |shared, progress| {
            crate::wan_test::run(shared, head, gateway, test, progress)
        })
        .await
    }

    /// Starts a speed test from the gateway (D-076) and returns the job as it starts. Observe
    /// mode is fine, but stopping SQM (`bypass_sqm`) needs a managed gateway. None runs while
    /// an apply or a WAN test does.
    pub async fn speed_test(
        &self,
        request: crate::SpeedTestRequest,
        by: Option<UserId>,
    ) -> Result<Job> {
        if self.shared.dial.is_none() {
            return Err(Error::Unavailable);
        }
        let gateway = self
            .shared
            .store
            .nodes()
            .await?
            .into_iter()
            .find(|node| node.role == uniwrt_model::node::NodeRole::Gateway)
            .ok_or(Error::NoGateway)?;
        if request.bypass_sqm && gateway.mode != uniwrt_model::node::NodeMode::Managed {
            return Err(Error::Observed(gateway.id));
        }
        let job = crate::speed_test::job(&gateway, by);
        let keys = vec![
            crate::speed_test::TARGET.to_owned(),
            apply::TARGET.to_owned(),
            manage::target(gateway.id),
        ];
        self.spawn(keys, job, move |shared, progress| {
            crate::speed_test::run(shared, gateway, request, progress)
        })
        .await
    }

    /// Records a new job and runs it in its own task, holding `keys` (its targets) meanwhile.
    pub(crate) async fn spawn<F, Fut>(&self, keys: Vec<String>, new: NewJob, run: F) -> Result<Job>
    where
        F: FnOnce(Arc<Shared>, Progress) -> Fut,
        Fut: Future<Output = ()> + Send + 'static,
    {
        let job = self.shared.create(&keys, new).await?;
        self.run_job(keys, &job, run);
        Ok(job)
    }

    /// Runs the recorded `job` in its own task, holding `keys` (its targets) meanwhile.
    fn run_job<F, Fut>(&self, keys: Vec<String>, job: &Job, run: F)
    where
        F: FnOnce(Arc<Shared>, Progress) -> Fut,
        Fut: Future<Output = ()> + Send + 'static,
    {
        self.shared.running().targets.extend(keys.iter().cloned());
        let progress = Progress::new(job.clone(), Arc::clone(&self.shared));
        let work = run(Arc::clone(&self.shared), progress);
        let span = info_span!("job", job_id = %job.id);
        // Locked while spawning, so that the task finds itself registered when it finishes.
        let release = Release(Arc::clone(&self.shared), job.id);
        let mut running = self.shared.running();
        let task = tokio::spawn(
            async move {
                let _release = release;
                work.await;
            }
            .instrument(span),
        );
        running
            .tasks
            .insert(job.id, (keys, Some(task.abort_handle())));
    }

    /// The OpenWrt devices that the `adopted` nodes (each with its latest facts) see and that
    /// are not adopted, after waiting up to `wait` for the probes of new ones.
    pub async fn discover(
        &self,
        adopted: &[(Node, Option<Arc<NodeFacts>>)],
        wait: Duration,
    ) -> DiscoveryReport {
        // A node reset to its defaults is offline, and its device is to be found again.
        let awaiting = self
            .shared
            .store
            .awaiting_nodes()
            .await
            .unwrap_or_else(|err| {
                tracing::warn!(%err, "cannot read the nodes awaiting their devices");
                Vec::new()
            });
        if awaiting.is_empty() {
            return self.shared.discovery.scan(adopted, wait).await;
        }
        let watching: Vec<_> = adopted
            .iter()
            .filter(|(node, _)| !awaiting.contains(&node.id))
            .cloned()
            .collect();
        self.shared.discovery.scan(&watching, wait).await
    }

    /// Reads `node`'s packages again from its package manager's database and keeps them as
    /// its inventory (D-121): nothing changes on the node, so observe mode allows it.
    pub async fn read_packages(
        &self,
        node: NodeId,
        manager: uniwrt_model::facts::PackageManager,
    ) -> Result<uniwrt_model::inventory::Inventory> {
        if self.shared.dial.is_none() {
            return Err(Error::Unavailable);
        }
        let node = self
            .shared
            .store
            .node(node)
            .await?
            .ok_or(Error::NoNode(node))?;
        crate::firmware::packages(&self.shared, &node, manager)
            .await
            .map_err(|err| Error::Failed(err.message))
    }

    /// Starts changing a managed node's packages (D-139): `changes`' installs, removals and
    /// upgrades, checked by a dry run first; returns the job as it starts. One job at a time
    /// per node.
    pub async fn packages(
        &self,
        node: NodeId,
        changes: uniwrt_model::packages::PackageChanges,
        by: Option<UserId>,
    ) -> Result<Job> {
        if self.shared.dial.is_none() {
            return Err(Error::Unavailable);
        }
        if changes.is_empty() {
            return Err(Error::Refused("Name the packages to change".to_owned()));
        }
        if let Some(name) = changes
            .names()
            .find(|name| !uniwrt_model::packages::valid_name(name))
        {
            return Err(Error::Refused(format!("{name:?} isn't a package name")));
        }
        let node = self
            .shared
            .store
            .node(node)
            .await?
            .ok_or(Error::NoNode(node))?;
        if node.mode != uniwrt_model::node::NodeMode::Managed {
            return Err(Error::Observed(node.id));
        }
        let job = crate::packages::job(&node, by);
        self.spawn(
            vec![manage::target(node.id)],
            job,
            move |shared, progress| crate::packages::run(shared, node, changes, progress),
        )
        .await
    }

    /// A node's installed packages as last read, each with its lock (D-139): what the latest
    /// revision requires on it, as render writes it from the stored facts, and what is
    /// essential to it. Nothing is read from the node.
    pub async fn installed_packages(
        &self,
        node: NodeId,
    ) -> Result<uniwrt_model::packages::NodePackages> {
        use uniwrt_store::{FactsRepo as _, InventoryRepo as _, RevisionRepo as _};
        let store = &self.shared.store;
        let node = store.node(node).await?.ok_or(Error::NoNode(node))?;
        let inventory = store.inventory(node.id).await?;
        let facts = store.latest_facts(node.id).await?;
        let site = store.head_revision().await?.map(|revision| revision.config);
        let required = match &facts {
            Some(facts) => {
                let current = std::collections::BTreeMap::new();
                crate::packages::locks::required(
                    &self.shared,
                    &node,
                    site.as_ref(),
                    facts,
                    &current,
                )
                .await
            }
            None => {
                Err("Its facts aren't read yet, so which packages it needs is unknown".to_owned())
            }
        };
        let facts = facts.unwrap_or_default();
        let needs = crate::packages::locks::needs(&node, &facts, site.as_ref());
        let (required, unknown) = match required {
            Ok(required) => (required, None),
            Err(why) => (std::collections::BTreeSet::new(), Some(why)),
        };
        let packages = inventory
            .as_ref()
            .map_or(&[][..], |inventory| inventory.packages.as_slice())
            .iter()
            .map(|package| uniwrt_model::packages::InstalledPackage {
                lock: crate::packages::locks::lock(&package.name, needs, &required),
                with_firmware: uniwrt_model::packages::with_firmware(&package.name),
                name: package.name.clone(),
                version: package.version.clone(),
                explicit: package.explicit,
            })
            .collect();
        Ok(uniwrt_model::packages::NodePackages {
            taken_at: inventory.map(|inventory| inventory.taken_at),
            packages,
            required_unknown: unknown,
        })
    }

    /// What a managed node's feeds offer (D-139): its index refreshed, then the packages and
    /// the upgrades of those installed. Only the index changes on the node.
    pub async fn package_catalog(
        &self,
        node: NodeId,
    ) -> Result<uniwrt_model::packages::PackageCatalog> {
        use uniwrt_store::{FactsRepo as _, InventoryRepo as _};
        if self.shared.dial.is_none() {
            return Err(Error::Unavailable);
        }
        let store = &self.shared.store;
        let node = store.node(node).await?.ok_or(Error::NoNode(node))?;
        if node.mode != uniwrt_model::node::NodeMode::Managed {
            return Err(Error::Observed(node.id));
        }
        let manager = store
            .latest_facts(node.id)
            .await?
            .and_then(|facts| facts.capabilities.package_manager)
            .ok_or_else(|| {
                Error::Refused(
                    "The device has neither apk nor opkg to install packages with".to_owned(),
                )
            })?;
        let installed = store
            .inventory(node.id)
            .await?
            .map_or_else(Vec::new, |inventory| inventory.packages);
        let remote = manage::login(&self.shared, &node)
            .await
            .map_err(|err| Error::Failed(err.message))?;
        let read = crate::packages::catalog(
            remote.as_ref(),
            &self.shared.via,
            manager,
            &installed,
            self.shared.clock.now(),
        )
        .await;
        remote.close().await;
        read.map_err(|err| Error::Failed(err.message))
    }

    /// The routers at `hosts` ([`bootstrap::candidates`](crate::bootstrap::candidates)) that
    /// could be the gateway to set up: dropbear answers, with whether root has no password and,
    /// if so, the model and release. Nothing changes on them.
    pub async fn find_gateways(
        &self,
        hosts: &[std::net::Ipv4Addr],
    ) -> Result<Vec<crate::bootstrap::FoundGateway>> {
        if self.shared.dial.is_none() {
            return Err(Error::Unavailable);
        }
        Ok(crate::bootstrap::find(&self.shared, hosts).await)
    }

    /// The router this controller runs on (D-166), when it runs on OpenWrt, and the node
    /// adopted over loopback, if one is.
    pub async fn local_gateway(
        &self,
        host: &adopt::local::LocalHost,
    ) -> Result<Option<(adopt::local::LocalGateway, Option<NodeId>)>> {
        let Some(found) = host.read().await else {
            return Ok(None);
        };
        let adopted = self.shared.store.nodes().await?;
        let adopted = adopted
            .iter()
            .find(|node| node.is_local())
            .map(|node| node.id);
        Ok(Some((found, adopted)))
    }

    /// Adopts the router this controller runs on as the gateway, over loopback (D-166): its key
    /// installed in the router's files unless root has no password (the job then logs in
    /// without one, installs it and sets a random password), and the host key loopback
    /// presents trusted.
    pub async fn adopt_local(
        &self,
        host: &adopt::local::LocalHost,
        allow_unsupported_release: bool,
        by: Option<UserId>,
    ) -> Result<Job> {
        let dial = self.shared.dial.as_ref().ok_or(Error::Unavailable)?;
        let found = host.read().await.ok_or_else(|| {
            Error::Refused("This controller doesn't run on an OpenWrt router".to_owned())
        })?;
        if let Some(why) = found.unreachable {
            return Err(Error::Refused(why));
        }
        let host_key = dial.probe(&found.target).await?;
        let password = if found.blank {
            Some(zeroize::Zeroizing::new(String::new()))
        } else {
            let line = self.shared.key.authorized_key().map_err(|err| {
                Error::Failed(format!("cannot encode the controller's key: {err}"))
            })?;
            host.install_key(&line).await.map_err(|err| {
                Error::Failed(format!(
                    "cannot add the controller's key to /etc/dropbear/authorized_keys: {err}"
                ))
            })?;
            None
        };
        let request = AdoptRequest {
            target: found.target,
            host_key,
            password,
            remember_password: false,
            allow_unsupported_release,
            name: None,
            role: Some(uniwrt_model::node::NodeRole::Gateway),
            ztp: None,
            port: None,
            replace: None,
        };
        self.adopt(request, by).await
    }

    pub async fn job(&self, id: JobId) -> Result<Option<Job>> {
        Ok(self.shared.store.job(id).await?)
    }

    /// The latest `limit` jobs, newest first.
    pub async fn jobs(&self, limit: usize) -> Result<Vec<Job>> {
        Ok(self.shared.store.jobs(limit).await?)
    }

    /// Every change to a job from now on, saved before it is announced.
    pub fn subscribe(&self) -> broadcast::Receiver<Arc<Job>> {
        self.shared.updates.subscribe()
    }

    /// Stops the running jobs and records them as interrupted.
    pub async fn shutdown(&self) {
        let tasks = std::mem::take(&mut self.shared.running().tasks);
        for task in tasks.values().filter_map(|(_, task)| task.as_ref()) {
            task.abort();
        }
        if !tasks.is_empty()
            && let Err(err) = self.shared.store.interrupt_jobs(interrupted()).await
        {
            warn!(%err, "cannot record the interrupted jobs");
        }
    }
}

/// Releases a job's target when its task ends, even by a panic.
pub(crate) struct Release(Arc<Shared>, JobId);

impl Drop for Release {
    fn drop(&mut self) {
        self.0.finished(self.1);
    }
}

fn interrupted() -> JobError {
    JobError {
        code: JobErrorCode::Interrupted,
        message: "The controller stopped while the job ran".to_owned(),
    }
}

/// Refuses what `node` can't take while this controller runs on it (D-166), saying `why`.
pub(crate) fn not_local(node: &uniwrt_model::node::Node, why: &str) -> Result<()> {
    if node.is_local() {
        return Err(Error::Refused(format!(
            "{} runs this controller: {why}",
            node.name
        )));
    }
    Ok(())
}
