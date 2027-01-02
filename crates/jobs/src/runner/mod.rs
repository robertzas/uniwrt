//! [`Jobs`]: starts jobs, one at a time per target, runs each in its own task, and keeps their
//! history in the store. The jobs on nodes are in [`nodes`], those of the site's configuration
//! and its line in [`site`], and what only reads in [`reads`].

mod nodes;
mod reads;
mod site;

use std::{
    any::Any,
    collections::{BTreeMap, BTreeSet},
    panic::{self, AssertUnwindSafe},
    path::PathBuf,
    pin::Pin,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    task::{Context as TaskContext, Poll},
    time::Duration,
};

use tokio::{
    sync::{Semaphore, broadcast},
    task::JoinHandle,
};
use tracing::{Instrument as _, error, info, info_span, warn};
use uniwrt_core::{Clock, JobId, NodeId};
use uniwrt_model::{
    facts::NodeFacts,
    job::{Job, JobError, JobErrorCode, JobResume, NewJob},
    node::{Node, NodeMode},
};
use uniwrt_node::{ControllerKey, HostKey, pkg::via::Via};
use uniwrt_store::{AuditRepo as _, JobRepo as _, NodeRepo as _, RevisionRepo as _, Store, Vault};

use crate::{
    BoxFuture, Dial, Error, Result, apply, discovery::Discovery, manage, progress::Progress,
    reboot, upgrade,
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
    pub own_files: Vec<PathBuf>,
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
    pub(crate) own_files: Vec<PathBuf>,
    pub(crate) adoptions: Semaphore,
    pub(crate) timing: apply::ApplyTiming,
    discovery: Discovery,
    updates: broadcast::Sender<Arc<Job>>,
    running: Mutex<Running>,
    /// Jobs ready to resume once the controller finished starting up (D-166).
    pending_resume: Mutex<Vec<(Job, JobResume)>>,
    /// Background bounded-retention task, stopped with the runner.
    retention: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

/// The jobs running now and the targets they hold.
#[derive(Default)]
struct Running {
    /// Each job's targets, and its task unless it runs in another job's (a child, [`Shared::claim`]).
    tasks: BTreeMap<JobId, (Vec<String>, Option<JoinHandle<()>>)>,
    /// Every target some job holds.
    targets: BTreeSet<String>,
    /// Which jobs hold each target: normally one, or a parent and its child apply.
    holders: BTreeMap<String, BTreeSet<JobId>>,
}

impl Shared {
    /// Announces a job's new state; nobody listening is fine.
    pub(crate) fn announce(&self, job: &Job) {
        let _ = self.updates.send(Arc::new(job.clone()));
    }

    /// Releases a finished job's target (keeping it held while another job still shares it).
    pub(crate) fn finished(&self, id: JobId) {
        let mut running = self.running();
        if let Some((keys, _)) = running.tasks.remove(&id) {
            for key in keys {
                let empty = running.holders.get_mut(&key).is_none_or(|holders| {
                    holders.remove(&id);
                    holders.is_empty()
                });
                if empty {
                    running.holders.remove(&key);
                    running.targets.remove(&key);
                }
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
        self.claim_with(None, keys, new).await
    }

    /// [`Self::claim`] for a job started by the parent job's own task: keys the parent holds
    /// are shared with the child (still busy to every other job), and keys nobody holds are
    /// claimed as usual. The parent keeps its hold until it finishes.
    pub(crate) async fn claim_child(
        self: &Arc<Self>,
        parent: JobId,
        keys: Vec<String>,
        new: NewJob,
    ) -> Result<(Progress, Release)> {
        self.claim_with(Some(parent), keys, new).await
    }

    async fn claim_with(
        self: &Arc<Self>,
        parent: Option<JobId>,
        keys: Vec<String>,
        new: NewJob,
    ) -> Result<(Progress, Release)> {
        let job = self.create_with(parent, &keys, new).await?;
        self.running().tasks.insert(job.id, (keys, None));
        let release = Release(Arc::clone(self), job.id);
        Ok((Progress::new(job, Arc::clone(self)), release))
    }

    /// Holds `keys` and records the job, or fails busy when another job holds one.
    async fn create(&self, keys: &[String], new: NewJob) -> Result<Job> {
        self.create_with(None, keys, new).await
    }

    async fn create_with(
        &self,
        parent: Option<JobId>,
        keys: &[String],
        new: NewJob,
    ) -> Result<Job> {
        let mut reserved = Vec::new();
        {
            let mut running = self.running();
            if let Some(parent) = parent {
                let parent_keys = running
                    .tasks
                    .get(&parent)
                    .map(|(owned, _)| owned.clone())
                    .ok_or_else(|| {
                        Error::Failed(
                            "the job that started this one is no longer running".to_owned(),
                        )
                    })?;
                for key in keys {
                    if !running.targets.contains(key) {
                        continue;
                    }
                    let shared_with_parent = parent_keys.contains(key)
                        && running
                            .holders
                            .get(key)
                            .is_some_and(|holders| holders.iter().all(|id| *id == parent));
                    if !shared_with_parent {
                        return Err(Error::Busy { target: new.target });
                    }
                }
            } else if keys.iter().any(|key| running.targets.contains(key)) {
                return Err(Error::Busy { target: new.target });
            }
            for key in keys {
                if !running.targets.contains(key) {
                    running.targets.insert(key.clone());
                    reserved.push(key.clone());
                }
            }
        }
        let job = match self.store.create_job(new).await {
            Ok(job) => job,
            Err(err) => {
                let mut running = self.running();
                for key in &reserved {
                    running.targets.remove(key);
                }
                return Err(err.into());
            }
        };
        {
            let mut running = self.running();
            for key in keys {
                running
                    .holders
                    .entry(key.clone())
                    .or_default()
                    .insert(job.id);
            }
        }
        info!(job_id = %job.id, kind = ?job.kind, target = %job.target, "starting a job");
        self.announce(&job);
        Ok(job)
    }

    /// Whether a job holds `target`.
    pub(crate) fn busy(&self, target: &str) -> bool {
        self.running().targets.contains(target)
    }

    /// Claims extra `keys` for the running job `job`, failing busy when another job holds one.
    /// Used when adoption learns during its check that the device belongs to a record awaiting
    /// it (a reset node), before anything on the device or in the record changes.
    pub(crate) fn claim_targets(&self, job: JobId, keys: &[String]) -> Result<()> {
        let mut running = self.running();
        if !running.tasks.contains_key(&job) {
            return Err(Error::Failed(
                "the job is no longer running on the controller".to_owned(),
            ));
        }
        let new_keys: Vec<String> = {
            let Some((owned, _)) = running.tasks.get(&job) else {
                return Err(Error::Failed(
                    "the job is no longer running on the controller".to_owned(),
                ));
            };
            keys.iter()
                .filter(|key| !owned.contains(key))
                .cloned()
                .collect()
        };
        if let Some(target) = new_keys.iter().find(|key| running.targets.contains(*key)) {
            return Err(Error::Busy {
                target: target.clone(),
            });
        }
        for key in &new_keys {
            running.targets.insert(key.clone());
        }
        for key in &new_keys {
            running.holders.entry(key.clone()).or_default().insert(job);
        }
        if let Some((owned, _)) = running.tasks.get_mut(&job) {
            owned.extend(new_keys);
        }
        Ok(())
    }
}

/// Bounded retention of history: keeps revisions, the audit log and finished jobs bounded (the
/// defaults are [`uniwrt_store::REVISIONS_KEPT`], [`uniwrt_store::AUDIT_KEPT`] and
/// [`uniwrt_store::JOBS_KEPT`]).
async fn prune_history(store: &Store) {
    for (what, deleted) in [
        (
            "revisions",
            store.prune_revisions(uniwrt_store::REVISIONS_KEPT).await,
        ),
        (
            "audit entries",
            store.prune_audit(uniwrt_store::AUDIT_KEPT).await,
        ),
        (
            "finished jobs",
            store.prune_jobs(uniwrt_store::JOBS_KEPT).await,
        ),
    ] {
        match deleted {
            Ok(0) => {}
            Ok(deleted) => info!(deleted, "pruned old {what}"),
            Err(err) => warn!(%err, "cannot prune old {what}"),
        }
    }
}

impl Jobs {
    /// Fails the jobs that a stop interrupted, then accepts new ones.
    pub async fn start(config: JobsConfig) -> Result<Self> {
        let jobs = Self::start_deferred_with(config, apply::ApplyTiming::default()).await?;
        jobs.resume_pending();
        Ok(jobs)
    }

    /// [`start`](Self::start) with the apply's `timing`, for tests that can't wait
    /// production's timers.
    pub async fn start_with(config: JobsConfig, timing: apply::ApplyTiming) -> Result<Self> {
        let jobs = Self::start_deferred_with(config, timing).await?;
        jobs.resume_pending();
        Ok(jobs)
    }

    /// [`start`](Self::start) without resuming the jobs whose resume records were kept:
    /// the caller runs [`Jobs::resume_pending`] once all remaining startup steps succeeded.
    pub async fn start_deferred(config: JobsConfig) -> Result<Self> {
        Self::start_deferred_with(config, apply::ApplyTiming::default()).await
    }

    /// [`start_deferred`](Self::start_deferred) with the apply's `timing`.
    pub async fn start_deferred_with(
        config: JobsConfig,
        timing: apply::ApplyTiming,
    ) -> Result<Self> {
        crate::backup::restore::reconcile(&config.store).await;
        let resumable = config.store.resumable_jobs().await?;
        let interrupted = config.store.interrupt_jobs(interrupted()).await?;
        if interrupted > 0 {
            warn!(interrupted, "jobs were interrupted by the last stop");
        }
        prune_history(&config.store).await;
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
                pending_resume: Mutex::new(resumable),
                retention: Mutex::default(),
            }),
        };
        let store = jobs.shared.store.clone();
        let task = tokio::spawn(async move {
            let period = Duration::from_hours(1);
            let mut tick = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tick.tick().await;
                prune_history(&store).await;
            }
        });
        if let Ok(mut slot) = jobs.shared.retention.lock() {
            *slot = Some(task);
        }
        Ok(jobs)
    }

    /// Resumes the jobs whose resume records were kept at start, once startup finished.
    pub fn resume_pending(&self) {
        let resumable = std::mem::take(
            &mut *self
                .shared
                .pending_resume
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        );
        for (job, resume) in resumable {
            self.resume(&job, resume);
        }
    }

    /// Goes on with a job the last stop left running with a resume record (D-166).
    fn resume(&self, job: &Job, resume: JobResume) {
        info!(job_id = %job.id, kind = ?job.kind, "resuming a job after the controller's restart");
        match resume {
            JobResume::Reboot { node, boot_id } => {
                let keys = job.nodes.iter().map(|n| manage::target(n.node)).collect();
                let names = job.nodes.len();
                self.run_job(keys, job, move |shared, progress| {
                    reboot::resume(shared, node, boot_id, names, progress)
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

    /// Fails where nodes can't be reached: there is no dial (some tests).
    fn reaches_nodes(&self) -> Result<()> {
        self.shared
            .dial
            .is_some()
            .then_some(())
            .ok_or(Error::Unavailable)
    }

    async fn node(&self, id: NodeId) -> Result<Node> {
        self.shared.store.node(id).await?.ok_or(Error::NoNode(id))
    }

    /// Records a new job and runs it in its own task, holding `keys` (its targets) meanwhile.
    pub(crate) async fn spawn<F, Fut>(&self, keys: Vec<String>, new: NewJob, run: F) -> Result<Job>
    where
        F: FnOnce(Arc<Shared>, Progress) -> Fut + Send + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        let job = self.shared.create(&keys, new).await?;
        self.run_job(keys, &job, run);
        Ok(job)
    }

    /// Runs the recorded `job` in its own task, holding `keys` (its targets) meanwhile.
    fn run_job<F, Fut>(&self, keys: Vec<String>, job: &Job, run: F)
    where
        F: FnOnce(Arc<Shared>, Progress) -> Fut + Send + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        {
            let mut running = self.shared.running();
            for key in &keys {
                running.targets.insert(key.clone());
                running
                    .holders
                    .entry(key.clone())
                    .or_default()
                    .insert(job.id);
            }
        }
        let progress = Progress::new(job.clone(), Arc::clone(&self.shared));
        let span = info_span!("job", job_id = %job.id);
        let job_id = job.id;
        let snapshot = job.clone();
        let shared = Arc::clone(&self.shared);
        // Locked while spawning, so that the task finds itself registered when it finishes.
        let release = Release(Arc::clone(&self.shared), job.id);
        let mut running = self.shared.running();
        let task = tokio::spawn(
            async move {
                let _release = release;
                // A panic must not leave the job Running and its targets held: catch it around
                // the whole work future (including building it), then fail the stored job and
                // announce it like any other failure.
                let work_shared = Arc::clone(&shared);
                let panicked = CatchUnwind(Box::pin(async move {
                    let work = run(work_shared, progress);
                    work.await;
                }))
                .await;
                if let Err(panic) = panicked {
                    let message = panic_message(panic.as_ref()).to_owned();
                    error!(job_id = %job_id, panic = %message, "a job's task panicked");
                    let job = match shared.store.job(job_id).await {
                        Ok(Some(job)) => job,
                        Ok(None) => snapshot,
                        Err(err) => {
                            warn!(
                                job_id = %job_id,
                                %err,
                                "cannot read the panicked job; failing its last known state"
                            );
                            snapshot
                        }
                    };
                    Progress::new(job, Arc::clone(&shared))
                        .finish(Some(panic_error(panic.as_ref())))
                        .await;
                }
            }
            .instrument(span),
        );
        running.tasks.insert(job.id, (keys, Some(task)));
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

    /// Stops the running jobs and records them as interrupted, releasing the targets they held
    /// so a restart or a later job does not find them stuck busy.
    pub async fn shutdown(&self) {
        if let Ok(mut retention) = self.shared.retention.lock()
            && let Some(task) = retention.take()
        {
            task.abort();
        }
        let tasks = {
            let mut running = self.shared.running();
            running.targets.clear();
            running.holders.clear();
            std::mem::take(&mut running.tasks)
        };
        for task in tasks.values().filter_map(|(_, task)| task.as_ref()) {
            task.abort();
        }
        let had_tasks = !tasks.is_empty();
        for (_, task) in tasks.into_values() {
            if let Some(task) = task {
                let _ = task.await;
            }
        }
        if had_tasks && let Err(err) = self.shared.store.interrupt_jobs(interrupted()).await {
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

/// Runs `future`, ending with its panic if it panics, so a claimed job's work can fail its
/// record before the panic continues to the parent job.
pub(crate) async fn catch_panic<F: Future>(future: F) -> Result<F::Output, Box<dyn Any + Send>> {
    CatchUnwind(Box::pin(future)).await
}

/// The failure a panicked job is finished with.
pub(crate) fn panic_error(panic: &(dyn Any + Send)) -> JobError {
    JobError {
        code: JobErrorCode::Internal,
        message: format!(
            "The controller failed: a job task panicked ({})",
            panic_message(panic)
        ),
    }
}

/// A future that ends with its panic, if it panics.
struct CatchUnwind<F>(Pin<Box<F>>);

impl<F: Future> Future for CatchUnwind<F> {
    type Output = Result<F::Output, Box<dyn Any + Send>>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<Self::Output> {
        let inner = self.0.as_mut();
        match panic::catch_unwind(AssertUnwindSafe(|| inner.poll(cx))) {
            Ok(Poll::Pending) => Poll::Pending,
            Ok(Poll::Ready(output)) => Poll::Ready(Ok(output)),
            Err(panic) => Poll::Ready(Err(panic)),
        }
    }
}

fn panic_message(panic: &(dyn Any + Send)) -> &str {
    panic
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| panic.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("(no message)")
}

fn interrupted() -> JobError {
    JobError {
        code: JobErrorCode::Interrupted,
        message: "The controller stopped while the job ran".to_owned(),
    }
}

/// `node`, if management is on there.
fn managed(node: Node) -> Result<Node> {
    if node.mode == NodeMode::Managed {
        Ok(node)
    } else {
        Err(Error::Observed(node.id))
    }
}

/// Refuses what `node` can't take while this controller runs on it (D-166), saying `why`.
pub(crate) fn not_local(node: &Node, why: &str) -> Result<()> {
    if node.is_local() {
        return Err(Error::Refused(format!(
            "{} runs this controller: {why}",
            node.name
        )));
    }
    Ok(())
}
