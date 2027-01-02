//! The apply a port adoption ends with (D-107): the revision the gateway holds, applied to the
//! new node alone as an apply job of its own; refused while another apply runs.

use uniwrt_core::NodeId;
use uniwrt_model::{
    job::{JobKind, JobNodeState, JobState},
    node::{NodeMode, NodeRole},
    site::revision::Revision,
};
use uniwrt_store::{ApplyRepo as _, JobRepo as _, NodeRepo as _};

use super::fleet::{Fleet, commit, fleet};
use crate::{
    apply::{self, Configured},
    manage,
};

const GW: (NodeRole, &str) = (NodeRole::Gateway, "192.168.1.1");
const AP: (NodeRole, &str) = (NodeRole::Ap, "192.168.1.21");

#[tokio::test]
async fn the_new_node_gets_the_revision_the_gateway_holds_and_nothing_else_changes() {
    let fleet = fleet(&[GW, AP]).await;
    let (gw, ap) = (fleet.nodes[0].0.id, fleet.nodes[1].0.id);
    // The gateway holds the first revision; the AP, in observe mode then, holds nothing.
    fleet
        .store
        .set_node_mode(ap, NodeMode::Observe)
        .await
        .unwrap();
    let held = fleet.head().await;
    assert_eq!(fleet.apply().await.state, JobState::Succeeded);
    let node = fleet
        .store
        .set_node_mode(ap, NodeMode::Managed)
        .await
        .unwrap()
        .unwrap();
    // An edit not applied yet stays out.
    commit(&fleet.store, Some(held.meta.id), held.config.clone()).await;
    fleet.journal.lock().unwrap().clear();

    let Configured {
        job,
        revision,
        result,
    } = apply::adopted(
        &fleet.jobs.shared,
        &revision_of(&fleet, gw).await,
        node,
        None,
    )
    .await
    .expect("an apply starts");
    assert_eq!(result, Ok(()));
    assert_eq!(revision, held.meta.id);
    let job = fleet.store.job(job).await.unwrap().unwrap();
    assert_eq!(
        (job.kind, job.state, job.revision),
        (JobKind::Apply, JobState::Succeeded, Some(held.meta.id))
    );
    let nodes: Vec<_> = job.nodes.iter().map(|n| (n.node, n.state)).collect();
    assert_eq!(nodes, [(ap, JobNodeState::Confirmed)]);
    let journal = fleet.journal();
    assert_ne!(journal, Vec::<String>::new());
    assert!(
        journal.iter().all(|line| line.starts_with(AP.1)),
        "{journal:?}"
    );
    let applied = fleet.store.applied_revisions().await.unwrap();
    let mut holds: Vec<_> = applied.iter().map(|a| (a.node, a.revision)).collect();
    holds.sort();
    assert_eq!(holds, [(gw, held.meta.id), (ap, held.meta.id)]);
    // Its targets are released: the next apply starts.
    assert!(!fleet.jobs.shared.busy(apply::TARGET));
}

#[tokio::test]
async fn no_apply_starts_while_another_runs_or_before_the_gateway_holds_a_revision() {
    let fleet = fleet(&[GW, AP]).await;
    let (gw, node) = (fleet.nodes[0].0.id, fleet.nodes[1].0.clone());
    let why = apply::held(&fleet.jobs.shared, gw).await.err();
    assert_eq!(
        why.as_deref(),
        Some("The gateway holds no revision to apply")
    );

    assert_eq!(fleet.apply().await.state, JobState::Succeeded);
    let head = fleet.head().await;
    let hold = apply::job(&head, &[], None);
    let _held = fleet
        .jobs
        .shared
        .claim(vec![apply::TARGET.to_owned()], hold)
        .await
        .unwrap();
    let why = apply::adopted(
        &fleet.jobs.shared,
        &revision_of(&fleet, gw).await,
        node,
        None,
    )
    .await
    .err();
    assert_eq!(why.as_deref(), Some("Another apply is running"));
}

#[tokio::test]
async fn a_child_apply_may_share_targets_its_parent_adoption_holds() {
    let fleet = fleet(&[GW, AP]).await;
    let (gw, ap) = (fleet.nodes[0].0.id, fleet.nodes[1].0.id);
    fleet
        .store
        .set_node_mode(ap, NodeMode::Observe)
        .await
        .unwrap();
    let held = fleet.head().await;
    assert_eq!(fleet.apply().await.state, JobState::Succeeded);
    let node = fleet
        .store
        .set_node_mode(ap, NodeMode::Managed)
        .await
        .unwrap()
        .unwrap();
    commit(&fleet.store, Some(held.meta.id), held.config.clone()).await;
    fleet.journal.lock().unwrap().clear();

    let revision = revision_of(&fleet, gw).await;
    let parent_job = apply::job(&revision, std::slice::from_ref(&node), None);
    let keys = vec![apply::TARGET.to_owned(), manage::target(ap)];
    let (parent, release) = fleet
        .jobs
        .shared
        .claim(keys, parent_job)
        .await
        .expect("the parent adoption holds the awaiting record and site configuration");
    let Configured {
        job,
        revision: applied,
        result,
    } = apply::adopted_in_job(&fleet.jobs.shared, &revision, node, None, parent.job_id())
        .await
        .expect("the child apply starts sharing its parent's targets");
    assert_eq!(result, Ok(()));
    assert_eq!(applied, held.meta.id);
    let stored = fleet.store.job(job).await.unwrap().unwrap();
    assert_eq!(
        (stored.kind, stored.state),
        (JobKind::Apply, JobState::Succeeded)
    );
    // The parent still holds the targets until it ends; then they are free.
    assert!(fleet.jobs.shared.busy(apply::TARGET));
    assert!(fleet.jobs.shared.busy(&manage::target(ap)));
    drop(release);
    assert!(!fleet.jobs.shared.busy(apply::TARGET));
    assert!(!fleet.jobs.shared.busy(&manage::target(ap)));
}

#[tokio::test]
async fn a_child_apply_cannot_share_targets_held_by_another_job() {
    let fleet = fleet(&[GW, AP]).await;
    let (gw, ap) = (fleet.nodes[0].0.id, fleet.nodes[1].0.id);
    assert_eq!(fleet.apply().await.state, JobState::Succeeded);
    let revision = revision_of(&fleet, gw).await;
    let parent = apply::job(&revision, &[], None);
    let (parent_progress, parent_release) = fleet
        .jobs
        .shared
        .claim(vec![manage::target(ap)], parent)
        .await
        .unwrap();
    let other = apply::job(&revision, &[], None);
    let (_other_progress, other_release) = fleet
        .jobs
        .shared
        .claim(vec![apply::TARGET.to_owned()], other)
        .await
        .unwrap();
    let node = fleet.store.node(ap).await.unwrap().unwrap();
    let why = apply::adopted_in_job(
        &fleet.jobs.shared,
        &revision,
        node,
        None,
        parent_progress.job_id(),
    )
    .await
    .err();
    assert_eq!(why.as_deref(), Some("Another apply is running"));
    drop(other_release);
    drop(parent_release);
    assert!(!fleet.jobs.shared.busy(apply::TARGET));
    assert!(!fleet.jobs.shared.busy(&manage::target(ap)));
}

async fn revision_of(fleet: &Fleet, gateway: NodeId) -> Revision {
    apply::held(&fleet.jobs.shared, gateway)
        .await
        .expect("the gateway holds a revision")
}
