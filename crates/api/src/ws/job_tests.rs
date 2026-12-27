//! The job-end refresh matrix: every finished lifecycle job refreshes the topics its kind can
//! change, and removes what a node that left the site should no longer show.

use std::sync::Arc;

use serde_json::Value;
use uniwrt_core::{JobId, NodeId, SystemClock, Timestamp};
use uniwrt_engine::{Engine, EngineConfig};
use uniwrt_model::{
    job::{Job, JobKind, JobState},
    node::{NewNode, NodeRole},
};
use uniwrt_sim::SimLink;
use uniwrt_store::{NodeRepo as _, Store};

use super::{
    message::ServerMessage,
    subs::{self, Subscriptions},
    subs_config,
};
use crate::{Api, testing};

/// Every `JobKind`, generated alongside an exhaustive match so adding a variant fails to
/// compile until the matrix below covers it.
macro_rules! job_kinds {
    ($($kind:ident),+ $(,)?) => {
        fn every_kind() -> Vec<JobKind> {
            fn exhaustive(kind: JobKind) -> JobKind {
                match kind {
                    $(JobKind::$kind => kind,)+
                }
            }
            [$(JobKind::$kind),+].into_iter().map(exhaustive).collect()
        }
    };
}

job_kinds!(
    Adopt,
    Manage,
    Unmanage,
    Apply,
    WanTest,
    SpeedTest,
    Wpad,
    RadioRestart,
    Upgrade,
    Backup,
    Restore,
    Decommission,
    Forget,
    Replace,
    Reset,
    Retrust,
    Reboot,
    Packages,
);

struct Harness {
    _dir: tempfile::TempDir,
    store: Store,
    api: Api,
    subs: Subscriptions,
}

async fn harness() -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let clock: Arc<dyn uniwrt_core::Clock> = Arc::new(SystemClock);
    let store = Store::open(dir.path().join("uniwrt.db"), Arc::clone(&clock))
        .await
        .unwrap();
    let fleet = Engine::<SimLink>::new(EngineConfig::default(), Arc::clone(&clock));
    let api = testing::api(store.clone(), Arc::new(fleet), clock).await;
    Harness {
        _dir: dir,
        store,
        api,
        subs: Subscriptions::default(),
    }
}

fn job(kind: JobKind, node: Option<NodeId>) -> Job {
    Job {
        id: JobId::new(1),
        kind,
        target: "192.168.1.20".to_owned(),
        node,
        revision: None,
        state: JobState::Succeeded,
        steps: Vec::new(),
        nodes: Vec::new(),
        error: None,
        created_by: None,
        started_at: Timestamp::UNIX_EPOCH,
        finished_at: Some(Timestamp::UNIX_EPOCH),
    }
}

fn values(messages: &[ServerMessage]) -> Vec<Value> {
    messages
        .iter()
        .map(|message| serde_json::to_value(message).unwrap())
        .collect()
}

async fn adopt(store: &Store, n: u8) -> NodeId {
    store
        .create_node(NewNode {
            name: format!("ap{n}"),
            mac: format!("02:00:00:00:01:{n:02x}").parse().unwrap(),
            board_name: "glinet,gl-mt3000".into(),
            host: format!("192.168.1.{n}"),
            port: 22,
            role: NodeRole::Ap,
        })
        .await
        .unwrap()
        .id
}

#[test]
fn the_lifecycle_predicate_matrix_covers_every_job_kind() {
    let refreshes = [
        JobKind::Adopt,
        JobKind::Manage,
        JobKind::Unmanage,
        JobKind::Apply,
        JobKind::Restore,
        JobKind::Decommission,
        JobKind::Forget,
        JobKind::Replace,
        JobKind::Reset,
        JobKind::Retrust,
    ];
    let config = [
        JobKind::Apply,
        JobKind::Restore,
        JobKind::Decommission,
        JobKind::Forget,
        JobKind::Replace,
        JobKind::Reset,
        JobKind::Retrust,
    ];
    for kind in every_kind() {
        let finished = job(kind, None);
        assert_eq!(
            subs::job_ended(&finished),
            refreshes.contains(&kind),
            "job_ended({kind:?})"
        );
        assert_eq!(
            subs_config::changes_config(&finished),
            config.contains(&kind),
            "changes_config({kind:?})"
        );
        // A job still running never triggers the end-of-job refresh.
        let mut running = finished;
        running.finished_at = None;
        assert!(!subs::job_ended(&running), "running {kind:?}");
        assert!(!subs_config::changes_config(&running), "running {kind:?}");
    }
}

#[tokio::test]
async fn a_decommission_refreshes_the_fleet_config_and_drops_the_node_topic() {
    let mut h = harness().await;
    let node = adopt(&h.store, 2).await;
    let topic = format!("node:{node}");
    let out = values(
        &h.subs
            .set(&h.api, vec!["fleet".into(), topic.clone(), "config".into()])
            .await,
    );
    assert_eq!(out.len(), 3);

    assert!(h.store.delete_node(node).await.unwrap());
    let ended = job(JobKind::Decommission, Some(node));
    let out = values(&h.subs.job_ended(&h.api, &ended).await);
    let types: Vec<_> = out
        .iter()
        .map(|message| message["type"].as_str().unwrap())
        .collect();
    assert!(types.contains(&"config"), "{out:?}");
    assert!(
        types.contains(&"error"),
        "the removed node's topic is dropped: {out:?}"
    );
    let dropped = out.iter().find(|m| m["type"] == "error").unwrap();
    assert_eq!(dropped["topic"], topic.as_str());

    let flushed = values(&h.subs.flush(&h.api));
    assert_eq!(flushed.len(), 1, "{flushed:?}");
    assert_eq!(flushed[0]["type"], "fleet_delta");
    assert_eq!(flushed[0]["removed"], serde_json::json!([node]));
    assert_eq!(flushed[0]["nodes"], serde_json::json!([]));

    // The dropped topic stays gone.
    let again = values(&h.subs.resync(&h.api).await);
    assert!(
        !again.iter().any(|m| m["type"] == "node_snapshot"),
        "{again:?}"
    );
}

#[tokio::test]
async fn adopt_replace_reset_retrust_and_restore_refresh_their_topics() {
    let mut h = harness().await;
    // Subscribe before the adoption so the fleet snapshot doesn't know the new node yet.
    h.subs
        .set(&h.api, vec!["fleet".into(), "config".into()])
        .await;
    let node = adopt(&h.store, 3).await;

    // An adoption adds the record to the fleet topic.
    let adopted = job(JobKind::Adopt, Some(node));
    let _ = h.subs.job_ended(&h.api, &adopted).await;
    let flushed = values(&h.subs.flush(&h.api));
    let delta = flushed
        .iter()
        .find(|m| m["type"] == "fleet_delta")
        .expect("fleet_delta after adopt");
    assert_eq!(delta["nodes"][0]["id"], serde_json::json!(node.get()));

    // Replacement, reset and retrust may clear applied revisions; each refreshes config.
    for kind in [
        JobKind::Replace,
        JobKind::Reset,
        JobKind::Retrust,
        JobKind::Restore,
    ] {
        let ended = job(kind, Some(node));
        let out = values(&h.subs.job_ended(&h.api, &ended).await);
        assert!(
            out.iter().any(|m| m["type"] == "config"),
            "{kind:?}: {out:?}"
        );
    }

    // A finished job that touches no record or config emits nothing.
    for kind in [JobKind::SpeedTest, JobKind::WanTest, JobKind::Backup] {
        let ended = job(kind, Some(node));
        assert!(!subs::job_ended(&ended), "{kind:?}");
    }
}
