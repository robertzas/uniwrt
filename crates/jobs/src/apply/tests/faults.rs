//! Apply failures injected through the simulated transaction tool's faults: a refused check, a
//! busy lock, a failed reload and a dead-man timeout while reloading.

use std::sync::{Arc, atomic::Ordering};

use uniwrt_model::{
    job::{Job, JobErrorCode, JobState},
    node::NodeRole,
};
use uniwrt_node::txn::{self, Outcome, Reason};
use uniwrt_sim::txn::{Faults, Now};
use uniwrt_store::ApplyRepo as _;

use super::fleet::{Fleet, fleet};
use crate::testing::states;
use uniwrt_model::job::StepName;

const GW: (NodeRole, &str) = (NodeRole::Gateway, "192.168.1.1");
const AP: (NodeRole, &str) = (NodeRole::Ap, "192.168.1.21");

fn last(fleet: &Fleet, i: usize) -> (Outcome, Option<Reason>) {
    let fake = fleet.fake(i);
    let request = txn::status();
    let now = Now {
        uptime_s: fake.uptime.load(Ordering::SeqCst),
        unix_s: 0,
        booted_ms: 1,
    };
    let output = fake
        .tool
        .lock()
        .unwrap()
        .exec(&request.request.argv, None, now)
        .unwrap();
    let last = request.parse(output).unwrap().unwrap().last.unwrap();
    (last.outcome, last.reason)
}

fn node_state(job: &Job, name: &str) -> uniwrt_model::job::JobNodeState {
    job.nodes
        .iter()
        .find(|node| node.name == name)
        .unwrap()
        .state
}

#[tokio::test]
async fn a_tool_check_refusal_fails_the_stage_before_anything_applies() {
    let fleet = fleet(&[GW, AP]).await;
    fleet.fake(0).tool.lock().unwrap().faults.check =
        Some("package network: uci: Parse error at line 1, byte 0".to_owned());
    let job = fleet.apply().await;
    assert_eq!(job.state, JobState::Failed);
    let error = job.error.clone().unwrap();
    assert_eq!(error.code, JobErrorCode::NodeFailed);
    assert!(
        error
            .message
            .starts_with("Nothing changed. gw-0: It refused"),
        "{}",
        error.message
    );
    assert!(error.message.contains("Parse error"), "{}", error.message);
    assert!(
        !fleet.journal().iter().any(|line| line.ends_with(" apply")),
        "{:?}",
        fleet.journal()
    );
    assert_eq!(fleet.fake(1).file("network"), None);
    assert_eq!(
        node_state(&job, "gw-0"),
        uniwrt_model::job::JobNodeState::Failed
    );
    assert_eq!(
        node_state(&job, "ap-1"),
        uniwrt_model::job::JobNodeState::RolledBack
    );
    assert_eq!(fleet.store.applied_revisions().await.unwrap(), Vec::new());
}

#[tokio::test]
async fn a_busy_tool_refuses_the_stage_and_changes_nothing() {
    let fleet = fleet(&[GW]).await;
    fleet.fake(0).tool.lock().unwrap().faults.busy = Some("transaction j0 is open".to_owned());
    let job = fleet.apply().await;
    assert_eq!(job.state, JobState::Failed);
    let error = job.error.clone().unwrap();
    assert_eq!(error.code, JobErrorCode::NodeFailed);
    assert!(
        error
            .message
            .starts_with("Nothing changed. gw-0: It refused"),
        "{}",
        error.message
    );
    assert!(
        error.message.contains("transaction j0 is open"),
        "{}",
        error.message
    );
    assert!(
        !fleet.journal().iter().any(|line| line.ends_with(" apply")),
        "{:?}",
        fleet.journal()
    );
    assert_eq!(fleet.fake(0).file("network"), None);
}

#[tokio::test]
async fn a_failed_reload_on_the_gateway_rolls_the_access_point_back() {
    let fleet = fleet(&[GW, AP]).await;
    fleet.fake(0).tool.lock().unwrap().faults.reload =
        Some("reload_config failed: uci: Parse error".to_owned());
    let job = fleet.apply().await;
    assert_eq!(job.state, JobState::Failed);
    let error = job.error.clone().unwrap();
    assert_eq!(error.code, JobErrorCode::RolledBack);
    assert!(
        error.message.contains("gw-0: It could not apply"),
        "{}",
        error.message
    );
    assert!(
        error.message.contains("reload_config failed"),
        "{}",
        error.message
    );
    assert_eq!(
        states(&job)
            .iter()
            .find(|(name, _)| *name == StepName::Apply),
        Some(&(StepName::Apply, uniwrt_model::job::StepState::Failed))
    );
    assert_eq!(
        last(&fleet, 1),
        (Outcome::RolledBack, Some(Reason::Requested))
    );
    assert_eq!(
        last(&fleet, 0),
        (Outcome::RolledBack, Some(Reason::Invalid))
    );
    assert_eq!(fleet.fake(1).file("network"), None);
    assert!(fleet.fake(1).tool.lock().unwrap().services["dnsmasq"]);
    assert_eq!(fleet.fake(0).file("network"), None);
    assert!(fleet.fake(0).tool.lock().unwrap().services["dnsmasq"]);
    assert!(
        fleet
            .journal()
            .iter()
            .all(|line| !line.ends_with(" confirm")),
        "{:?}",
        fleet.journal()
    );
    assert_eq!(fleet.store.applied_revisions().await.unwrap(), Vec::new());
}

#[tokio::test]
async fn a_dead_man_timeout_while_reloading_rolls_the_apply_back() {
    let fleet = fleet(&[GW, AP]).await;
    fleet.fake(0).tool.lock().unwrap().faults = Faults {
        reloading_s: 5,
        ..Faults::default()
    };
    // The gateway answers the verify loop's status after its timer ran out.
    let gateway = Arc::clone(&fleet.nodes[0].1);
    let status = txn::status().request.argv;
    *fleet.fake(0).exec_hook.lock().unwrap() = Some(Box::new(move |tool, argv| {
        if argv == status.as_slice() && tool.open().is_some() {
            gateway.uptime.fetch_add(1_000, Ordering::SeqCst);
        }
        None
    }));
    let job = fleet.apply().await;
    assert_eq!(job.state, JobState::Failed);
    let error = job.error.clone().unwrap();
    assert_eq!(error.code, JobErrorCode::RolledBack);
    assert!(
        error
            .message
            .contains("gw-0: It rolled back by itself (its timer ran out)"),
        "{}",
        error.message
    );
    assert_eq!(
        last(&fleet, 0),
        (Outcome::RolledBack, Some(Reason::Timeout))
    );
    assert_eq!(
        last(&fleet, 1),
        (Outcome::RolledBack, Some(Reason::Requested))
    );
    assert_eq!(fleet.fake(0).file("network"), None);
    assert_eq!(fleet.fake(1).file("network"), None);
    assert_eq!(fleet.store.applied_revisions().await.unwrap(), Vec::new());
}
