//! Restarting the router this controller runs on (D-166), over the scripted node of
//! [`crate::testing`] adopted at loopback: the controller stops with it (`Jobs::shutdown`), and
//! a new [`Jobs`] on the same store resumes the job.

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use uniwrt_core::NodeId;
use uniwrt_model::job::{Job, JobErrorCode, JobNodeState, JobState, StepState};
use uniwrt_node::{ExecOutput, ExitStatus, Target};
use uniwrt_store::JobRepo as _;

use crate::{
    ApplyTiming, Dial, Jobs, JobsConfig, RebootTiming, Watch,
    testing::{FakeDial, PASSWORD, Setup, setup_timed},
};

fn timing(down: Duration) -> ApplyTiming {
    ApplyTiming {
        reboot: RebootTiming {
            poll: Duration::from_millis(5),
            down,
            back: Duration::from_secs(5),
        },
        ..ApplyTiming::default()
    }
}

/// The router adopted at loopback on port 22, managed.
async fn local(setup: &Setup) -> NodeId {
    let mut request = setup.request(Some(PASSWORD));
    request.target = Target::new("127.0.0.1", 22);
    let (job, _) = setup.adopt(request).await;
    let id = job.node.unwrap();
    let started = setup.jobs.manage(id, true, None).await.unwrap();
    assert_eq!(
        ended(&setup.store, started.id).await.state,
        JobState::Succeeded
    );
    id
}

/// Its kernel's boot id is `boot`'s; `reboot` succeeds.
fn play(setup: &Setup, boot: &Arc<Mutex<String>>) {
    let boot = Arc::clone(boot);
    *setup.node.script.lock().unwrap() = Some(Box::new(move |argv: &[&str]| {
        let stdout = match argv {
            ["cat", "/proc/sys/kernel/random/boot_id"] => format!("{}\n", boot.lock().unwrap()),
            ["reboot"] => String::new(),
            _ => return None,
        };
        Some(Ok(ExecOutput {
            status: ExitStatus::Code(0),
            stdout: stdout.into_bytes(),
            stderr: Vec::new(),
        }))
    }));
}

async fn ended(store: &uniwrt_store::Store, id: uniwrt_core::JobId) -> Job {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let job = store.job(id).await.unwrap().unwrap();
            if job.state != JobState::Running {
                return job;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the job ends")
}

/// The controller as it starts again after the restart, on the same store and node.
async fn restarted(setup: &Setup) -> Jobs {
    Jobs::start_with(
        JobsConfig {
            store: setup.store.clone(),
            vault: setup.vault.clone(),
            clock: setup.clock.clone(),
            key: setup.key.clone(),
            dial: Some(Arc::new(FakeDial(Arc::clone(&setup.node))) as Arc<dyn Dial>),
            watch: Arc::clone(&setup.watched) as Arc<dyn Watch>,
            via: setup.via.clone(),
            own_files: Vec::new(),
        },
        timing(Duration::from_secs(60)),
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn the_controller_stops_with_its_router_and_finishes_the_restart_once_back() {
    let setup = setup_timed(true, timing(Duration::from_secs(60))).await;
    let id = local(&setup).await;
    let boot = Arc::new(Mutex::new("boot-1".to_owned()));
    play(&setup, &boot);
    let started = setup.jobs.reboot(&[id], None).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while !setup.node.commands().iter().any(|c| c == "reboot") {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("reboot is sent");

    // The router takes the controller down with it: the job stays running, its record kept.
    setup.jobs.shutdown().await;
    let job = setup.store.job(started.id).await.unwrap().unwrap();
    assert_eq!(job.state, JobState::Running, "{job:#?}");
    assert_eq!(job.nodes[0].state, JobNodeState::Applied);

    *boot.lock().unwrap() = "boot-2".to_owned();
    let _jobs = restarted(&setup).await;
    let job = ended(&setup.store, started.id).await;
    assert_eq!(job.state, JobState::Succeeded, "{job:#?}");
    assert_eq!(job.steps[0].state, StepState::Done);
    assert_eq!(job.nodes[0].state, JobNodeState::Verified);
    assert!(
        job.nodes[0]
            .detail
            .as_deref()
            .unwrap()
            .contains("after the restart"),
        "{job:#?}"
    );
    assert_eq!(setup.store.resumable_jobs().await.unwrap(), Vec::new());
}

#[tokio::test]
async fn the_same_boot_after_the_restart_means_it_didn_t_restart() {
    // Resumed with the boot of before: the controller restarted, the router didn't.
    let setup = setup_timed(true, timing(Duration::from_secs(60))).await;
    let id = local(&setup).await;
    let boot = Arc::new(Mutex::new("boot-1".to_owned()));
    play(&setup, &boot);
    let started = setup.jobs.reboot(&[id], None).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while setup.store.resumable_jobs().await.unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the record is kept");
    setup.jobs.shutdown().await;
    let _jobs = restarted(&setup).await;
    let job = ended(&setup.store, started.id).await;
    assert_eq!(job.state, JobState::Failed);
    let error = job.error.unwrap();
    assert_eq!(error.code, JobErrorCode::NodeFailed);
    assert!(
        error.message.contains("didn't restart"),
        "{}",
        error.message
    );

    // Still running once it should have gone down: the same verdict, without a restart.
    let setup = setup_timed(true, timing(Duration::from_millis(20))).await;
    let id = local(&setup).await;
    play(&setup, &boot);
    let started = setup.jobs.reboot(&[id], None).await.unwrap();
    let job = ended(&setup.store, started.id).await;
    assert_eq!(job.state, JobState::Failed, "{job:#?}");
    assert!(job.error.unwrap().message.contains("didn't restart"));
    assert_eq!(setup.store.resumable_jobs().await.unwrap(), Vec::new());
}

/// Deferred startup keeps a resumable job waiting until `resume_pending`, so a failed later
/// startup step leaves it interrupted rather than running while the store closes.
#[tokio::test]
async fn deferred_start_resumes_jobs_only_once_startup_finishes() {
    let setup = setup_timed(true, timing(Duration::from_secs(60))).await;
    let id = local(&setup).await;
    let boot = Arc::new(Mutex::new("boot-1".to_owned()));
    play(&setup, &boot);
    let started = setup.jobs.reboot(&[id], None).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while !setup.node.commands().iter().any(|c| c == "reboot") {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("reboot is sent");
    setup.jobs.shutdown().await;
    *boot.lock().unwrap() = "boot-2".to_owned();
    let jobs = Jobs::start_deferred_with(
        JobsConfig {
            store: setup.store.clone(),
            vault: setup.vault.clone(),
            clock: setup.clock.clone(),
            key: setup.key.clone(),
            dial: Some(Arc::new(FakeDial(Arc::clone(&setup.node))) as Arc<dyn Dial>),
            watch: Arc::clone(&setup.watched) as Arc<dyn Watch>,
            via: setup.via.clone(),
            own_files: Vec::new(),
        },
        timing(Duration::from_secs(60)),
    )
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    let waiting = setup.store.job(started.id).await.unwrap().unwrap();
    assert_eq!(waiting.state, JobState::Running, "{waiting:#?}");
    assert_ne!(setup.store.resumable_jobs().await.unwrap().len(), 0);
    jobs.resume_pending();
    let done = ended(&setup.store, started.id).await;
    assert_eq!(done.state, JobState::Succeeded, "{done:#?}");
    assert_eq!(setup.store.resumable_jobs().await.unwrap(), Vec::new());
}
