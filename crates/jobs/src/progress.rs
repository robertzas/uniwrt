//! [`Progress`]: a running job's record, saved and announced at each change of a step.

use std::{sync::Arc, time::Duration};

use tracing::warn;
use uniwrt_core::{JobId, NodeId};
use uniwrt_model::job::{Job, JobError, JobNodeState, JobState, StepName, StepState};
use uniwrt_store::JobRepo as _;

use crate::runner::Shared;

pub(crate) struct Progress {
    job: Job,
    shared: Arc<Shared>,
}

impl Progress {
    pub(crate) fn new(job: Job, shared: Arc<Shared>) -> Self {
        Self { job, shared }
    }

    /// Starts a pending step. A step still running from a caller that skipped its end is
    /// finished as done first, so a job never has two running steps.
    pub(crate) async fn start(&mut self, name: StepName) {
        if let Some(running) = self.running()
            && running != name
        {
            warn!(
                job_id = %self.job.id,
                ?running,
                ?name,
                "a job started a step while another was running"
            );
            self.finish_running(StepState::Done, None);
        }
        let now = self.shared.clock.now();
        if let Some(step) = self.step(name) {
            step.state = StepState::Running;
            step.started_at = Some(now);
        }
        self.save().await;
    }

    /// Tells what the running step is doing now, as its detail (a step made of others, such as
    /// the port adoption's Prepare).
    pub(crate) async fn note(&mut self, detail: impl Into<String>) {
        if let Some(step) = self
            .job
            .steps
            .iter_mut()
            .find(|step| step.state == StepState::Running)
        {
            step.detail = Some(detail.into());
        }
        self.save().await;
    }

    /// Finishes the running step.
    pub(crate) async fn done(&mut self, detail: Option<String>) {
        self.finish_running(StepState::Done, detail);
        self.save().await;
    }

    /// Fails the running step with what went wrong, and goes on: the job may still succeed.
    pub(crate) async fn fail(&mut self, detail: impl Into<String>) {
        self.finish_running(StepState::Failed, Some(detail.into()));
        self.save().await;
    }

    /// Skips a step: the running one, or a pending one.
    pub(crate) async fn skip(&mut self, name: StepName, detail: impl Into<String>) {
        let now = self.shared.clock.now();
        if let Some(step) = self.step(name) {
            step.state = StepState::Skipped;
            step.detail = Some(detail.into());
            step.started_at.get_or_insert(now);
            step.finished_at = Some(now);
        }
        self.save().await;
    }

    /// The step running now, if one is: a resumed job's, left running by the stop.
    pub(crate) fn running(&self) -> Option<StepName> {
        self.job
            .steps
            .iter()
            .find(|step| step.state == StepState::Running)
            .map(|step| step.name)
    }

    /// Where a step of the job stands, when it has one.
    pub(crate) fn state(&self, name: StepName) -> Option<StepState> {
        self.job
            .steps
            .iter()
            .find(|step| step.name == name)
            .map(|step| step.state)
    }

    pub(crate) fn job_id(&self) -> JobId {
        self.job.id
    }

    pub(crate) fn created_by(&self) -> Option<uniwrt_core::UserId> {
        self.job.created_by
    }

    /// Moves a node of a job on several to `state`, with what happened.
    pub(crate) async fn node(
        &mut self,
        node: NodeId,
        state: JobNodeState,
        detail: impl Into<String>,
    ) {
        if let Some(entry) = self.job.nodes.iter_mut().find(|entry| entry.node == node) {
            entry.state = state;
            entry.detail = Some(detail.into());
        }
        self.save().await;
    }

    pub(crate) fn node_state(&self, node: NodeId) -> Option<JobNodeState> {
        self.job
            .nodes
            .iter()
            .find(|entry| entry.node == node)
            .map(|entry| entry.state)
    }

    pub(crate) fn set_node(&mut self, node: NodeId) {
        self.job.node = Some(node);
    }

    /// Ends the job: failed with `error` (and its running step with it), or succeeded. The
    /// terminal save is retried so a transient store error cannot leave a finished job `running`
    /// in the database (where a restart might resume it), and the target is always released.
    pub(crate) async fn finish(mut self, error: Option<JobError>) {
        self.complete(error).await;
    }

    /// Finishes a job whose own work panicked, failing it with the panic so a claimed job cannot
    /// be left `running` when it runs inside another job's task; returns the panic to resume.
    pub(crate) async fn finish_panicked(
        mut self,
        panic: Box<dyn std::any::Any + Send>,
    ) -> Box<dyn std::any::Any + Send> {
        let error = crate::runner::panic_error(panic.as_ref());
        warn!(
            job_id = %self.job.id,
            panic = %error.message,
            "a job's work panicked"
        );
        self.complete(Some(error)).await;
        panic
    }

    async fn complete(&mut self, error: Option<JobError>) {
        let failed = error.is_some();
        self.job.state = if failed {
            JobState::Failed
        } else {
            JobState::Succeeded
        };
        // A failed job fails its running step; a succeeded one must never leave one failed or
        // still running (a stale step from a crash would otherwise shift every later detail).
        if failed {
            self.finish_running(StepState::Failed, None);
        } else {
            self.finish_running(StepState::Done, None);
        }
        self.job.error = error;
        self.job.finished_at = Some(self.shared.clock.now());
        let mut saved = Ok(());
        for attempt in 0..3u32 {
            match self.shared.store.update_job(&self.job).await {
                Ok(()) => {
                    saved = Ok(());
                    break;
                }
                Err(err) => {
                    saved = Err(err);
                    if attempt < 2 {
                        tokio::time::sleep(Duration::from_millis(10 << attempt)).await;
                    }
                }
            }
        }
        if let Err(err) = saved {
            warn!(
                job_id = %self.job.id,
                %err,
                "cannot save the finished job; it will be marked interrupted at the next start"
            );
        }
        self.shared.announce(&self.job);
        self.shared.finished(self.job.id);
    }

    fn step(&mut self, name: StepName) -> Option<&mut uniwrt_model::job::Step> {
        self.job.steps.iter_mut().find(|step| step.name == name)
    }

    fn finish_running(&mut self, state: StepState, detail: Option<String>) {
        let now = self.shared.clock.now();
        if let Some(step) = self
            .job
            .steps
            .iter_mut()
            .find(|step| step.state == StepState::Running)
        {
            step.state = state;
            step.finished_at = Some(now);
            if detail.is_some() {
                step.detail = detail;
            }
        }
    }

    /// Saves the job, then announces it: a reader who hears of a change finds it stored.
    async fn save(&mut self) {
        if let Err(err) = self.shared.store.update_job(&self.job).await {
            warn!(job_id = %self.job.id, %err, "cannot save the job's progress");
        }
        self.shared.announce(&self.job);
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use uniwrt_core::NodeId;
    use uniwrt_model::job::{JobErrorCode, JobKind, JobState, NewJob, StepName, StepState};
    use uniwrt_store::JobRepo as _;

    use crate::testing::setup;

    #[tokio::test]
    async fn starting_a_step_finishes_a_running_one_and_success_never_fails_a_step() {
        let setup = setup(false).await;
        let new = NewJob {
            kind: JobKind::Manage,
            target: "test".to_owned(),
            node: None,
            revision: None,
            created_by: None,
            steps: vec![StepName::Check, StepName::Connect],
            nodes: Vec::new(),
        };
        let (mut progress, _release) = setup
            .jobs
            .shared
            .claim(vec!["test".to_owned()], new)
            .await
            .unwrap();
        let id = progress.job_id();
        progress.start(StepName::Check).await;
        progress.start(StepName::Connect).await;
        progress.start(StepName::Connect).await;
        progress.finish(None).await;
        let job = setup.store.job(id).await.unwrap().unwrap();
        assert_eq!(job.state, JobState::Succeeded);
        assert_eq!(
            job.steps
                .iter()
                .map(|step| (step.name, step.state))
                .collect::<Vec<_>>(),
            [
                (StepName::Check, StepState::Done),
                (StepName::Connect, StepState::Done)
            ]
        );
    }

    #[tokio::test]
    async fn a_panicking_job_is_marked_failed_announced_and_releases_its_target() {
        let setup = setup(false).await;
        let new = NewJob {
            kind: JobKind::Manage,
            target: "test".to_owned(),
            node: Some(NodeId::new(1)),
            revision: None,
            created_by: None,
            steps: vec![StepName::Connect],
            nodes: Vec::new(),
        };
        let mut updates = setup.jobs.subscribe();
        let job = setup
            .jobs
            .spawn(vec!["test".to_owned()], new, |_, mut progress| async move {
                progress.start(StepName::Connect).await;
                panic!("the handler panicked");
            })
            .await
            .unwrap();
        let failed = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let update = updates.recv().await.unwrap();
                if update.id == job.id && update.state == JobState::Failed {
                    return update;
                }
            }
        })
        .await
        .expect("the panicked job is failed");
        let error = failed.error.as_ref().unwrap();
        assert_eq!(error.code, JobErrorCode::Internal);
        assert!(error.message.contains("panicked"), "{}", error.message);
        let step = failed
            .steps
            .iter()
            .find(|step| step.name == StepName::Connect)
            .unwrap();
        assert_eq!(step.state, StepState::Failed);
        assert!(step.finished_at.is_some());
        assert_eq!(
            setup.store.job(job.id).await.unwrap().as_ref(),
            Some(&*failed)
        );
        for _ in 0..500 {
            if !setup.jobs.shared.busy("test") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(!setup.jobs.shared.busy("test"));
    }

    #[tokio::test]
    async fn finishing_with_a_failing_save_still_announces_and_releases_the_target() {
        let setup = setup(true).await;
        let new = NewJob {
            kind: JobKind::Manage,
            target: "test".to_owned(),
            node: None,
            revision: None,
            created_by: None,
            steps: vec![StepName::Connect],
            nodes: Vec::new(),
        };
        let (progress, _release) = setup
            .jobs
            .shared
            .claim(vec!["test".to_owned()], new)
            .await
            .unwrap();
        setup.store.close().await;
        progress.finish(None).await;
        assert!(!setup.jobs.shared.busy("test"));
    }

    #[tokio::test]
    async fn a_panicking_claimed_job_is_marked_failed_announced_and_releases_its_target() {
        let setup = setup(false).await;
        let new = NewJob {
            kind: JobKind::Manage,
            target: "test".to_owned(),
            node: Some(NodeId::new(1)),
            revision: None,
            created_by: None,
            steps: vec![StepName::Connect],
            nodes: Vec::new(),
        };
        let mut updates = setup.jobs.subscribe();
        let (progress, _release) = setup
            .jobs
            .shared
            .claim(vec!["test".to_owned()], new)
            .await
            .unwrap();
        let job = progress.job_id();
        let panicked = crate::runner::catch_panic(async {
            panic!("the claimed work panicked");
        })
        .await;
        let panic = panicked.expect_err("the claimed work panicked");
        let _ = progress.finish_panicked(panic).await;
        let failed = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let update = updates.recv().await.unwrap();
                if update.id == job && update.state == JobState::Failed {
                    return update;
                }
            }
        })
        .await
        .expect("the panicked claimed job is failed");
        let error = failed.error.as_ref().unwrap();
        assert_eq!(error.code, JobErrorCode::Internal);
        assert!(error.message.contains("panicked"), "{}", error.message);
        assert_eq!(setup.store.job(job).await.unwrap().as_ref(), Some(&*failed));
        assert!(!setup.jobs.shared.busy("test"));
    }
}
