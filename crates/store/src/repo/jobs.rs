//! [`JobRepo`] on SQLite: the `jobs` table, each job's steps and error as JSON.

use rusqlite::{Connection, OptionalExtension as _, Row, params};
use serde::{Serialize, de::DeserializeOwned};
use tracing::warn;
use uniwrt_core::{JobId, NodeId, RevisionId, Timestamp, UserId};
use uniwrt_model::job::{
    Job, JobError, JobKind, JobNodeState, JobResume, JobState, NewJob, Step, StepState,
};

use super::JobRepo;
use crate::{
    Error, Result, Store,
    codec::{enum_column, enum_text, timestamp_column},
};

const COLUMNS: &str = "id, kind, state, target, node_id, created_by, started_at, finished_at, \
     steps, error, revision_id, nodes";

fn job_from_row(row: &Row<'_>) -> rusqlite::Result<Job> {
    Ok(Job {
        id: JobId::new(row.get(0)?),
        kind: enum_column(row, 1)?,
        state: enum_column(row, 2)?,
        target: row.get(3)?,
        node: row.get::<_, Option<i64>>(4)?.map(NodeId::new),
        created_by: row.get::<_, Option<i64>>(5)?.map(UserId::new),
        started_at: timestamp_column(row, 6)?,
        finished_at: row.get::<_, Option<i64>>(7)?.map(Timestamp::from_unix_ms),
        steps: json_column(row, 8)?,
        error: row
            .get::<_, Option<String>>(9)?
            .map(|text| decode(9, &text))
            .transpose()?,
        revision: row.get::<_, Option<i64>>(10)?.map(RevisionId::new),
        nodes: json_column(row, 11)?,
    })
}

fn json_column<T: DeserializeOwned>(row: &Row<'_>, index: usize) -> rusqlite::Result<T> {
    decode(index, &row.get::<_, String>(index)?)
}

fn decode<T: DeserializeOwned>(index: usize, text: &str) -> rusqlite::Result<T> {
    serde_json::from_str(text).map_err(|err| {
        rusqlite::Error::FromSqlConversionFailure(index, rusqlite::types::Type::Text, Box::new(err))
    })
}

fn encode(what: &'static str, value: &impl Serialize) -> Result<String> {
    serde_json::to_string(value).map_err(|source| Error::Encode { what, source })
}

impl Store {
    /// Whether any job is still running, found with an existence query (not limited to the
    /// newest page of jobs).
    pub async fn any_job_running(&self) -> Result<bool> {
        self.read(|conn| {
            Ok(conn
                .prepare_cached("SELECT EXISTS(SELECT 1 FROM jobs WHERE state = 'running')")?
                .query_row([], |row| row.get::<_, i64>(0))?
                != 0)
        })
        .await
    }
}

impl JobRepo for Store {
    async fn create_job(&self, job: NewJob) -> Result<Job> {
        let now = self.now().as_unix_ms();
        let steps: Vec<Step> = job.steps.into_iter().map(Step::pending).collect();
        let steps = encode("job steps", &steps)?;
        let nodes = encode("job nodes", &job.nodes)?;
        self.write(move |conn| {
            Ok(conn
                .prepare_cached(&format!(
                    "INSERT INTO jobs (kind, state, target, node_id, created_by, started_at, steps,
                     revision_id, nodes)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9) RETURNING {COLUMNS}"
                ))?
                .query_row(
                    params![
                        enum_text(job.kind),
                        enum_text(JobState::Running),
                        job.target,
                        job.node.map(NodeId::get),
                        job.created_by.map(UserId::get),
                        now,
                        steps,
                        job.revision.map(RevisionId::get),
                        nodes,
                    ],
                    job_from_row,
                )?)
        })
        .await
    }

    async fn update_job(&self, job: &Job) -> Result<()> {
        let steps = encode("job steps", &job.steps)?;
        let error = job
            .error
            .as_ref()
            .map(|error| encode("job error", error))
            .transpose()?;
        let nodes = encode("job nodes", &job.nodes)?;
        let (id, state, node) = (job.id, enum_text(job.state), job.node.map(NodeId::get));
        let finished_at = job.finished_at.map(Timestamp::as_unix_ms);
        self.write(move |conn| {
            let updated = conn
                .prepare_cached(
                    "UPDATE jobs SET state = ?2, node_id = ?3, finished_at = ?4, steps = ?5,
                     error = ?6, nodes = ?7,
                     resume = CASE WHEN ?2 = 'running' THEN resume ELSE NULL END
                     WHERE id = ?1",
                )?
                .execute(params![
                    id.get(),
                    state,
                    node,
                    finished_at,
                    steps,
                    error,
                    nodes
                ])?;
            if updated == 0 {
                return Err(Error::NotFound {
                    what: "job",
                    key: id.to_string(),
                });
            }
            Ok(())
        })
        .await
    }

    async fn job(&self, id: JobId) -> Result<Option<Job>> {
        self.read(move |conn| {
            Ok(conn
                .prepare_cached(&format!("SELECT {COLUMNS} FROM jobs WHERE id = ?1"))?
                .query_row([id.get()], job_from_row)
                .optional()?)
        })
        .await
    }

    async fn jobs(&self, limit: usize) -> Result<Vec<Job>> {
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        self.read(move |conn| {
            Ok(conn
                .prepare_cached(&format!(
                    "SELECT {COLUMNS} FROM jobs ORDER BY id DESC LIMIT ?1"
                ))?
                .query_map([limit], job_from_row)?
                .collect::<rusqlite::Result<_>>()?)
        })
        .await
    }

    async fn interrupt_jobs(&self, error: JobError) -> Result<usize> {
        let now = self.now();
        self.write(move |conn| interrupt(conn, now, &error)).await
    }

    async fn set_job_resume(&self, id: JobId, resume: Option<JobResume>) -> Result<()> {
        let resume = resume
            .as_ref()
            .map(|resume| encode("job resume", resume))
            .transpose()?;
        self.write(move |conn| {
            let updated = conn
                .prepare_cached("UPDATE jobs SET resume = ?2 WHERE id = ?1 AND state = 'running'")?
                .execute(params![id.get(), resume])?;
            if updated == 0 {
                return Err(Error::NotFound {
                    what: "running job",
                    key: id.to_string(),
                });
            }
            Ok(())
        })
        .await
    }

    async fn resumable_jobs(&self) -> Result<Vec<(Job, JobResume)>> {
        self.write(|conn| {
            let found: Vec<(Job, String)> = conn
                .prepare_cached(&format!(
                    "SELECT {COLUMNS}, resume FROM jobs
                     WHERE state = 'running' AND resume IS NOT NULL ORDER BY id"
                ))?
                .query_map([], |row| Ok((job_from_row(row)?, row.get(12)?)))?
                .collect::<rusqlite::Result<_>>()?;
            let mut resumable = Vec::with_capacity(found.len());
            for (job, text) in found {
                match serde_json::from_str(&text) {
                    Ok(resume) => resumable.push((job, resume)),
                    Err(err) => {
                        warn!(job_id = %job.id, %err, "cannot read the job's resume record");
                        conn.prepare_cached("UPDATE jobs SET resume = NULL WHERE id = ?1")?
                            .execute([job.id.get()])?;
                    }
                }
            }
            Ok(resumable)
        })
        .await
    }

    async fn prune_jobs(&self, keep_finished: usize) -> Result<usize> {
        let keep = i64::try_from(keep_finished).unwrap_or(i64::MAX);
        self.write(move |conn| {
            // Job ids a retained rollout still names for a node's upgrade; pruning them makes
            // resuming that rollout halt with "its upgrade job is gone".
            let mut referenced = std::collections::HashSet::new();
            let mut rollouts = conn.prepare_cached("SELECT nodes FROM rollouts")?;
            let nodes: Vec<String> = rollouts
                .query_map([], |row| row.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            for text in nodes {
                if let Ok(serde_json::Value::Array(items)) =
                    serde_json::from_str::<serde_json::Value>(&text)
                {
                    for item in items {
                        if let Some(id) = item.get("job").and_then(serde_json::Value::as_i64) {
                            referenced.insert(id);
                        }
                    }
                }
            }
            let Some(cutoff): Option<i64> = conn
                .query_row(
                    "SELECT id FROM jobs WHERE state <> 'running' ORDER BY id DESC LIMIT 1 OFFSET ?1",
                    [keep],
                    |row| row.get(0),
                )
                .optional()?
            else {
                return Ok(0);
            };
            let candidates: Vec<i64> = conn
                .prepare_cached(
                    "SELECT id FROM jobs
                     WHERE state <> 'running' AND resume IS NULL
                       AND id NOT IN (SELECT job_id FROM speed_tests)
                       AND id <= ?1",
                )?
                .query_map([cutoff], |row| row.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            let mut delete = conn.prepare_cached("DELETE FROM jobs WHERE id = ?1")?;
            let mut deleted = 0usize;
            for id in candidates {
                if referenced.contains(&id) {
                    continue;
                }
                deleted += delete.execute([id])?;
            }
            Ok(deleted)
        })
        .await
    }
}

/// Fails every running job, and its running step, with `error`.
fn interrupt(conn: &Connection, now: Timestamp, error: &JobError) -> Result<usize> {
    let running: Vec<Job> = conn
        .prepare_cached(&format!(
            "SELECT {COLUMNS} FROM jobs WHERE state = 'running' AND resume IS NULL"
        ))?
        .query_map([], job_from_row)?
        .collect::<rusqlite::Result<_>>()?;
    let error_json = encode("job error", error)?;
    for job in &running {
        let mut steps = job.steps.clone();
        for step in &mut steps {
            if step.state == StepState::Running {
                step.state = StepState::Failed;
                step.finished_at = Some(now);
            }
        }
        // An apply's unconfirmed nodes roll back by themselves (D-042, D-069); another job's
        // pending nodes simply failed with the interrupted job.
        let mut nodes = job.nodes.clone();
        for node in &mut nodes {
            if matches!(
                node.state,
                JobNodeState::Pending
                    | JobNodeState::Staged
                    | JobNodeState::Applied
                    | JobNodeState::Verified
            ) {
                if job.kind == JobKind::Apply {
                    let applied =
                        matches!(node.state, JobNodeState::Applied | JobNodeState::Verified);
                    node.state = JobNodeState::RolledBack;
                    node.detail = Some(if applied {
                        "Not confirmed: it rolls back by itself".to_owned()
                    } else {
                        "Not applied: the controller stopped".to_owned()
                    });
                } else {
                    node.state = JobNodeState::Failed;
                    node.detail =
                        Some("Interrupted: the controller stopped while the job ran".to_owned());
                }
            }
        }
        conn.prepare_cached(
            "UPDATE jobs SET state = ?2, finished_at = ?3, steps = ?4, error = ?5, nodes = ?6
             WHERE id = ?1",
        )?
        .execute(params![
            job.id.get(),
            enum_text(JobState::Failed),
            now.as_unix_ms(),
            encode("job steps", &steps)?,
            error_json,
            encode("job nodes", &nodes)?,
        ])?;
    }
    Ok(running.len())
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use uniwrt_core::{Clock as _, JobId, NodeId, RevisionId, UserId};
    use uniwrt_model::job::{
        JobError, JobErrorCode, JobKind, JobNode, JobNodeState, JobResume, JobState, NewJob,
        StepName, StepState,
    };

    use crate::{JobRepo as _, testing};

    fn new_job(target: &str) -> NewJob {
        NewJob {
            node: None,
            kind: JobKind::Adopt,
            target: target.to_owned(),
            revision: None,
            created_by: Some(UserId::new(1)),
            steps: vec![StepName::Connect, StepName::Check],
            nodes: Vec::new(),
        }
    }

    fn job_node(id: i64, state: JobNodeState) -> JobNode {
        JobNode {
            node: NodeId::new(id),
            name: format!("ap-{id}"),
            state,
            detail: None,
        }
    }

    #[tokio::test]
    async fn jobs_start_running_with_pending_steps_and_save_their_progress() {
        let (_dir, store, clock) = testing::open().await;
        let mut job = store.create_job(new_job("10.0.0.2:22")).await.unwrap();
        assert_eq!(job.state, JobState::Running);
        assert_eq!(job.started_at, testing::START);
        assert!(
            job.steps
                .iter()
                .all(|step| step.state == StepState::Pending)
        );
        assert_eq!(store.job(job.id).await.unwrap().as_ref(), Some(&job));

        clock.advance(Duration::from_secs(3));
        job.steps[0].state = StepState::Done;
        job.steps[1].state = StepState::Failed;
        job.state = JobState::Failed;
        job.node = Some(NodeId::new(7));
        job.nodes = vec![job_node(7, JobNodeState::Failed)];
        job.finished_at = Some(clock.now());
        job.error = Some(JobError {
            code: JobErrorCode::Unsupported,
            message: "OpenWrt 23.05 is too old".to_owned(),
        });
        store.update_job(&job).await.unwrap();
        assert_eq!(store.job(job.id).await.unwrap(), Some(job));
        assert!(store.job(JobId::new(99)).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn the_list_is_newest_first_and_limited() {
        let (_dir, store, _clock) = testing::open().await;
        for octet in 1..=3 {
            store
                .create_job(new_job(&format!("10.0.0.{octet}:22")))
                .await
                .unwrap();
        }
        let targets: Vec<_> = store
            .jobs(2)
            .await
            .unwrap()
            .into_iter()
            .map(|job| job.target)
            .collect();
        assert_eq!(targets, ["10.0.0.3:22", "10.0.0.2:22"]);
    }

    #[tokio::test]
    async fn interrupted_jobs_fail_with_their_running_step() {
        let (_dir, store, clock) = testing::open().await;
        let mut running = store
            .create_job(NewJob {
                kind: JobKind::Apply,
                revision: Some(RevisionId::new(4)),
                nodes: vec![
                    job_node(1, JobNodeState::Applied),
                    job_node(2, JobNodeState::Unchanged),
                ],
                ..new_job("site")
            })
            .await
            .unwrap();
        assert_eq!(running.revision, Some(RevisionId::new(4)));
        running.steps[0].state = StepState::Done;
        running.steps[1].state = StepState::Running;
        store.update_job(&running).await.unwrap();
        let mut done = store.create_job(new_job("10.0.0.3:22")).await.unwrap();
        done.state = JobState::Succeeded;
        store.update_job(&done).await.unwrap();

        clock.advance(Duration::from_secs(60));
        let error = JobError {
            code: JobErrorCode::Interrupted,
            message: "The controller stopped".to_owned(),
        };
        assert_eq!(store.interrupt_jobs(error.clone()).await.unwrap(), 1);
        let job = store.job(running.id).await.unwrap().unwrap();
        assert_eq!(job.state, JobState::Failed);
        assert_eq!(job.error, Some(error.clone()));
        assert_eq!(job.finished_at, Some(clock.now()));
        let states: Vec<_> = job.steps.iter().map(|step| step.state).collect();
        assert_eq!(states, [StepState::Done, StepState::Failed]);
        let nodes: Vec<_> = job.nodes.iter().map(|node| node.state).collect();
        assert_eq!(nodes, [JobNodeState::RolledBack, JobNodeState::Unchanged]);
        assert_eq!(store.job(done.id).await.unwrap(), Some(done));
        assert_eq!(store.interrupt_jobs(error).await.unwrap(), 0);
    }

    #[tokio::test]
    async fn a_job_with_a_resume_record_outlives_a_stop_until_it_ends() {
        let (_dir, store, _clock) = testing::open().await;
        let resume = JobResume::Reboot {
            node: NodeId::new(1),
            boot_id: "4b1c".to_owned(),
        };
        let mut kept = store.create_job(new_job("gateway")).await.unwrap();
        store
            .set_job_resume(kept.id, Some(resume.clone()))
            .await
            .unwrap();
        let unreadable = store.create_job(new_job("other")).await.unwrap();
        store
            .set_job_resume(unreadable.id, Some(resume.clone()))
            .await
            .unwrap();
        store
            .write(move |conn| {
                conn.execute(
                    "UPDATE jobs SET resume = '{\"kind\":\"teleport\"}' WHERE id = ?1",
                    [unreadable.id.get()],
                )?;
                Ok(())
            })
            .await
            .unwrap();

        let resumable = store.resumable_jobs().await.unwrap();
        assert_eq!(resumable, [(kept.clone(), resume.clone())]);
        let error = JobError {
            code: JobErrorCode::Interrupted,
            message: "The controller stopped".to_owned(),
        };
        // The unreadable record is cleared, so its job is interrupted like any other.
        assert_eq!(store.interrupt_jobs(error).await.unwrap(), 1);
        let job = store.job(unreadable.id).await.unwrap().unwrap();
        assert_eq!(job.state, JobState::Failed);

        // Progress keeps the record; the end clears it.
        kept.steps[0].state = StepState::Running;
        store.update_job(&kept).await.unwrap();
        assert_eq!(store.resumable_jobs().await.unwrap().len(), 1);
        kept.state = JobState::Succeeded;
        store.update_job(&kept).await.unwrap();
        assert_eq!(store.resumable_jobs().await.unwrap(), Vec::new());
        assert!(store.set_job_resume(kept.id, Some(resume)).await.is_err());
    }

    #[tokio::test]
    async fn interrupted_non_apply_jobs_fail_their_pending_nodes_instead_of_rolling_back() {
        let (_dir, store, _clock) = testing::open().await;
        let mut backup = store
            .create_job(NewJob {
                kind: JobKind::Backup,
                nodes: vec![job_node(1, JobNodeState::Pending)],
                ..new_job("ap-1")
            })
            .await
            .unwrap();
        backup.steps[0].state = StepState::Running;
        store.update_job(&backup).await.unwrap();
        let error = JobError {
            code: JobErrorCode::Interrupted,
            message: "The controller stopped".to_owned(),
        };
        assert_eq!(store.interrupt_jobs(error).await.unwrap(), 1);
        let job = store.job(backup.id).await.unwrap().unwrap();
        assert_eq!(job.nodes[0].state, JobNodeState::Failed);
        assert!(
            job.nodes[0]
                .detail
                .as_deref()
                .unwrap()
                .starts_with("Interrupted")
        );
    }

    #[tokio::test]
    async fn finished_jobs_beyond_retention_are_pruned_but_running_ones_stay() {
        let (_dir, store, _clock) = testing::open().await;
        let mut ids = Vec::new();
        for i in 0..5 {
            let mut job = store
                .create_job(new_job(&format!("10.0.0.{i}:22")))
                .await
                .unwrap();
            if i < 4 {
                job.state = JobState::Succeeded;
                job.finished_at = Some(testing::START);
                store.update_job(&job).await.unwrap();
            }
            ids.push(job.id);
        }
        // Four finished (ids 1-4) and one running (id 5); keep the newest finished two.
        assert_eq!(store.prune_jobs(2).await.unwrap(), 2);
        let left: Vec<_> = store
            .jobs(10)
            .await
            .unwrap()
            .into_iter()
            .map(|j| j.id)
            .collect();
        assert_eq!(left, [ids[4], ids[3], ids[2]]);
        assert_eq!(store.prune_jobs(2).await.unwrap(), 0);
    }

    #[tokio::test]
    async fn any_job_running_finds_a_running_job_beyond_the_newest_twenty() {
        let (_dir, store, _clock) = testing::open().await;
        assert!(!store.any_job_running().await.unwrap());
        let mut old = store.create_job(new_job("10.0.0.1:22")).await.unwrap();
        for octet in 2..=25 {
            let mut job = store
                .create_job(new_job(&format!("10.0.0.{octet}:22")))
                .await
                .unwrap();
            job.state = JobState::Succeeded;
            job.finished_at = Some(testing::START);
            store.update_job(&job).await.unwrap();
        }
        assert!(
            !store
                .jobs(20)
                .await
                .unwrap()
                .iter()
                .any(|job| job.id == old.id),
            "the old running job is beyond the newest twenty"
        );
        assert!(store.any_job_running().await.unwrap());
        old.state = JobState::Failed;
        store.update_job(&old).await.unwrap();
        assert!(!store.any_job_running().await.unwrap());
    }
}
