//! The verify phase's keepalive over the scripted fleet: a failed timer extension reconnects at
//! the node's candidates and retries, and a permanent failure fails the check instead of letting
//! the dead-man timer expire silently.

use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use uniwrt_model::{
    job::{Job, JobErrorCode, JobNodeState, JobState, StepName, StepState},
    node::NodeRole,
};
use uniwrt_node::txn::TOOL;
use uniwrt_store::ApplyRepo as _;

use super::fleet::{Fault, Fleet, fleet_with_timing, output};
use crate::ApplyTiming;

const GW: (NodeRole, &str) = (NodeRole::Gateway, "192.168.1.1");
const AP: (NodeRole, &str) = (NodeRole::Ap, "192.168.1.21");

fn timing() -> ApplyTiming {
    ApplyTiming {
        poll: Duration::from_millis(50),
        verify: Duration::from_secs(40),
        verify_uplink: Duration::from_secs(40),
        timer: Duration::from_secs(30),
        timer_uplink: Duration::from_secs(30),
        ..ApplyTiming::default()
    }
}

async fn apply(fleet: &Fleet) -> Job {
    let revision = fleet.head().await.meta.id;
    let mut updates = fleet.jobs.subscribe();
    let started = fleet.jobs.apply(revision, None).await.unwrap();
    let mut verify_started = false;
    for iteration in 0u32.. {
        while let Ok(job) = updates.try_recv() {
            if job.id != started.id {
                continue;
            }
            if job.state != JobState::Running {
                return (*job).clone();
            }
            if job
                .steps
                .iter()
                .any(|step| step.name == StepName::Verify && step.state == StepState::Running)
            {
                verify_started = true;
            }
        }
        if iteration > 500_000 {
            let job = fleet.jobs.job(started.id).await.unwrap();
            panic!("the apply timed out: {job:#?}");
        }
        if verify_started {
            tokio::time::advance(Duration::from_millis(50)).await;
        }
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        if iteration % 100 == 0 {
            std::thread::sleep(Duration::from_micros(200));
        }
    }
    unreachable!()
}

/// The gateway's timer extension fails once while it keeps its dead-man timer alive for the
/// access point's slow verify; it logs in again at its candidates and retries the extend.
#[tokio::test(start_paused = true)]
async fn a_failed_keepalive_extend_reconnects_and_retries() {
    let fleet = fleet_with_timing(&[GW, AP], timing()).await;
    *fleet.fake(1).delay_collect.lock().unwrap() = Some(Duration::from_secs(35));
    let attempts = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&attempts);
    *fleet.fake(0).exec_hook.lock().unwrap() = Some(Box::new(move |_, argv| {
        if argv.len() >= 2 && argv[0] == TOOL && argv[1] == "extend" {
            let n = counted.fetch_add(1, Ordering::SeqCst);
            // The verify step's first extend succeeds; the keepalive's next one fails.
            if n == 1 {
                return Some(output(
                    1,
                    r#"{"err":{"code":"failed","msg":"extend lost"}}"#,
                ));
            }
        }
        None
    }));
    let job = apply(&fleet).await;
    assert_eq!(job.state, JobState::Succeeded, "{:?}", job.error);
    assert!(
        attempts.load(Ordering::SeqCst) >= 3,
        "extend was retried after reconnecting"
    );
    assert!(
        job.nodes
            .iter()
            .all(|node| node.state == JobNodeState::Confirmed),
        "{:?}",
        job.nodes
    );
}

/// When the keepalive's extend keeps failing, the node fails its verify and the apply rolls
/// back instead of letting its dead-man timer expire.
#[tokio::test(start_paused = true)]
async fn a_keepalive_extend_that_cannot_be_retried_fails_the_check() {
    let fleet = fleet_with_timing(&[GW, AP], timing()).await;
    *fleet.fake(1).delay_collect.lock().unwrap() = Some(Duration::from_secs(35));
    let attempts = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&attempts);
    *fleet.fake(0).exec_hook.lock().unwrap() = Some(Box::new(move |_, argv| {
        if argv.len() >= 2 && argv[0] == TOOL && argv[1] == "extend" {
            let n = counted.fetch_add(1, Ordering::SeqCst);
            if n >= 1 {
                return Some(output(
                    1,
                    r#"{"err":{"code":"failed","msg":"extend lost"}}"#,
                ));
            }
        }
        None
    }));
    let job = apply(&fleet).await;
    assert_eq!(job.state, JobState::Failed);
    let error = job.error.clone().unwrap();
    assert_eq!(error.code, JobErrorCode::RolledBack, "{}", error.message);
    assert!(
        error.message.contains("Cannot extend its timer"),
        "{}",
        error.message
    );
    let verify = job
        .steps
        .iter()
        .find(|step| step.name == StepName::Verify)
        .unwrap();
    assert_eq!(verify.state, StepState::Failed);
    let gateway = job
        .nodes
        .iter()
        .find(|node| node.node == fleet.nodes[0].0.id)
        .unwrap();
    assert_eq!(gateway.state, JobNodeState::RolledBack);
}

/// A confirm whose reply is lost after the node recorded it: the apply logs in again, sees the
/// node's status confirmed and retries the idempotent confirm instead of rolling it back.
#[tokio::test]
async fn a_lost_confirm_reply_reconnects_and_confirms() {
    let fleet = fleet_with_timing(&[GW, AP], timing()).await;
    *fleet.fake(0).drop_after.lock().unwrap() = Some("confirm");
    let job = fleet.apply().await;
    assert_eq!(job.state, JobState::Succeeded, "{:?}", job.error);
    assert!(
        job.nodes
            .iter()
            .all(|node| node.state == JobNodeState::Confirmed),
        "{:?}",
        job.nodes
    );
    assert_eq!(fleet.store.applied_revisions().await.unwrap().len(), 2);
    // The tool ran confirm on the gateway, its reply was lost, then after reconnecting status
    // and an idempotent confirm ran again.
    let confirms = fleet
        .journal()
        .into_iter()
        .filter(|line| line.ends_with(" confirm"))
        .count();
    assert!(confirms >= 3, "{:?}", fleet.journal());
}

/// A confirm failure after another node confirmed leaves the apply partial; its rollback
/// command loses its reply too, so the cleanup logs in again and retries the rollback.
#[tokio::test]
async fn a_partial_apply_reconnects_before_retrying_its_rollback() {
    let fleet = fleet_with_timing(&[GW, AP], timing()).await;
    *fleet.fake(0).fault.lock().unwrap() = Some(Fault::Late);
    *fleet.fake(0).drop_after.lock().unwrap() = Some("rollback");
    let job = fleet.apply().await;
    assert_eq!(job.state, JobState::Failed);
    assert_eq!(
        job.error.as_ref().unwrap().code,
        JobErrorCode::PartialApply,
        "{:?}",
        job.error
    );
    let ap = job.nodes.iter().find(|node| node.name == "ap-1").unwrap();
    assert_eq!(ap.state, JobNodeState::Confirmed, "{:?}", job.nodes);
    let rollbacks = fleet
        .journal()
        .into_iter()
        .filter(|line| line.contains("192.168.1.1 rollback"))
        .count();
    assert!(rollbacks >= 2, "{:?}", fleet.journal());
}

/// After the gateway's apply reply is lost, the AP's slow apply leaves the gateway's dead-man
/// timer due: keepalive logs in again and extends it instead of silently failing on no login.
#[tokio::test(start_paused = true)]
async fn a_lost_apply_reply_keepalive_reconnects_and_extends() {
    let fleet = fleet_with_timing(&[GW, AP], timing()).await;
    *fleet.fake(0).drop_after.lock().unwrap() = Some("apply");
    *fleet.fake(1).delay_command.lock().unwrap() = Some(("apply", Duration::from_secs(16)));
    let revision = fleet.head().await.meta.id;
    let mut updates = fleet.jobs.subscribe();
    let started = fleet.jobs.apply(revision, None).await.unwrap();
    let mut found = None;
    for iteration in 0u32.. {
        while let Ok(job) = updates.try_recv() {
            if job.id == started.id && job.state != JobState::Running {
                found = Some((*job).clone());
            }
        }
        if let Some(job) = found.take() {
            found = Some(job);
            break;
        }
        assert!(iteration < 1000, "the apply timed out");
        tokio::time::advance(Duration::from_millis(250)).await;
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
    }
    let job = found.unwrap();
    assert_eq!(job.state, JobState::Succeeded, "{:?}", job.error);
    assert!(
        fleet
            .journal()
            .iter()
            .any(|line| line == "192.168.1.1 extend"),
        "keepalive reconnected and extended the gateway: {:?}",
        fleet.journal()
    );
    assert!(
        job.nodes
            .iter()
            .all(|node| node.state == JobNodeState::Confirmed),
        "{:?}",
        job.nodes
    );
}
