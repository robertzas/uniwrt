//! [`Progress`]: a running job's record, saved and announced at each change of a step.

use std::sync::Arc;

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

    /// Starts a pending step.
    pub(crate) async fn start(&mut self, name: StepName) {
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

    /// Ends the job: failed with `error` (and its running step with it), or succeeded.
    pub(crate) async fn finish(mut self, error: Option<JobError>) {
        self.job.state = if error.is_some() {
            JobState::Failed
        } else {
            JobState::Succeeded
        };
        self.finish_running(StepState::Failed, None);
        self.job.error = error;
        self.job.finished_at = Some(self.shared.clock.now());
        self.save().await;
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
