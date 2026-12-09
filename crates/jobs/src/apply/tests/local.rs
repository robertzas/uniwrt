//! The gateway this controller runs on, managed over loopback (D-166): its address stays
//! loopback, and its LAN proves itself after a change, by the other nodes, else the admin's
//! browser, else rolling back; without a witness the plan refuses it.

use std::sync::{Arc, Mutex};

use uniwrt_model::{
    apply::PlanAction,
    job::{JobErrorCode, JobState},
    node::{NodeMode, NodeRole},
};
use uniwrt_node::txn::TOOL;
use uniwrt_store::{BackupRepo as _, NodeRepo as _};

use super::fleet::{Fleet, fleet, output};

const LOCAL: (NodeRole, &str) = (NodeRole::Gateway, "127.0.0.1");
const AP: (NodeRole, &str) = (NodeRole::Ap, "192.168.1.21");
const BROWSER: &str = "192.168.1.50";

/// The addresses that answer a ping from the gateway.
type Answering = Arc<Mutex<Vec<String>>>;

/// What the gateway's change cuts off its LAN.
#[derive(Clone, Copy)]
enum Cut {
    Nothing,
    /// Every host that answered its pings.
    Pings,
    /// The node at this index, and the pings.
    Node(usize),
}

/// The fleet with its gateway reached over loopback: it sees the controller's login come from
/// loopback, and `answering` answer its pings until its change cuts them off.
fn local(fleet: &Fleet, answering: &Answering, cut: Cut) {
    let answering = Arc::clone(answering);
    let node = match cut {
        Cut::Node(i) => Some(Arc::clone(&fleet.nodes[i].1)),
        _ => None,
    };
    *fleet.fake(0).exec_hook.lock().unwrap() =
        Some(Box::new(move |_, argv| match argv[0].as_str() {
            "env" => Some(output(
                0,
                "USER=root\nSSH_CONNECTION=127.0.0.1 50022 127.0.0.1 22\n",
            )),
            "ping" => {
                let ip = argv.last().unwrap();
                Some(output(
                    u32::from(!answering.lock().unwrap().contains(ip)),
                    "",
                ))
            }
            tool if tool == TOOL && argv[1] == "apply" => {
                if let Some(node) = &node {
                    node.down.store(true, std::sync::atomic::Ordering::SeqCst);
                }
                if !matches!(cut, Cut::Nothing) {
                    answering.lock().unwrap().clear();
                }
                None
            }
            _ => None,
        }));
}

fn answering(ips: &[&str]) -> Answering {
    Arc::new(Mutex::new(ips.iter().map(|ip| (*ip).to_owned()).collect()))
}

#[tokio::test]
async fn the_other_nodes_prove_the_lan_of_the_gateway_it_runs_on() {
    let fleet = fleet(&[LOCAL, AP]).await;
    assert!(fleet.nodes[0].0.is_local());
    local(&fleet, &answering(&[]), Cut::Nothing);
    let plan = fleet.jobs.plan().await.unwrap();
    let gateway = plan
        .nodes
        .iter()
        .find(|n| n.role == NodeRole::Gateway)
        .unwrap();
    assert_eq!(gateway.action, PlanAction::Change, "{gateway:#?}");
    assert_eq!(gateway.address, None, "it stays at loopback");
    assert!(
        gateway
            .warnings
            .iter()
            .any(|w| w.message.contains("logs in to ap-1 anew to prove its LAN")),
        "{gateway:#?}"
    );
    let job = fleet.apply().await;
    assert_eq!(job.state, JobState::Succeeded, "{job:#?}");
}

#[tokio::test]
async fn a_change_that_cuts_the_other_nodes_off_rolls_back() {
    let fleet = fleet(&[LOCAL, AP]).await;
    // The access point is only observed: nothing but the proof logs in to it after the change.
    fleet
        .store
        .set_node_mode(fleet.nodes[1].0.id, NodeMode::Observe)
        .await
        .unwrap();
    let before = fleet.fake(0).file("network");
    local(&fleet, &answering(&[]), Cut::Node(1));
    let job = fleet.apply().await;
    assert_eq!(job.state, JobState::Failed, "{job:#?}");
    let error = job.error.unwrap();
    assert_eq!(error.code, JobErrorCode::RolledBack);
    assert!(
        error
            .message
            .contains("its LAN isn't proven since it applied")
            && error
                .message
                .contains("ap-1 took a login before the change but not since"),
        "{}",
        error.message
    );
    assert_eq!(fleet.fake(0).file("network"), before);
}

#[tokio::test]
async fn alone_the_browser_proves_it_or_the_plan_refuses() {
    let fleet = fleet(&[LOCAL]).await;
    let revision = fleet.head().await.meta.id;

    // Nothing answers: refused before anything changes.
    local(&fleet, &answering(&[]), Cut::Nothing);
    let plan = fleet.jobs.plan().await.unwrap();
    assert_eq!(plan.nodes[0].action, PlanAction::Refused);
    assert!(
        plan.nodes[0]
            .reason
            .as_deref()
            .unwrap()
            .contains("none answered"),
        "{plan:#?}"
    );
    let job = fleet.ends(fleet.jobs.apply(revision, None)).await;
    assert_eq!(job.error.unwrap().code, JobErrorCode::Refused);

    // The browser answers before but not after: rolled back.
    let browser = BROWSER.parse().ok();
    local(&fleet, &answering(&[BROWSER]), Cut::Pings);
    let job = fleet
        .ends(fleet.jobs.apply_for(revision, None, browser))
        .await;
    let error = job.error.unwrap();
    assert_eq!(error.code, JobErrorCode::RolledBack, "{error:?}");
    assert!(
        error
            .message
            .contains("Your browser's address 192.168.1.50 answered before"),
        "{}",
        error.message
    );

    // It answers throughout: applied.
    local(&fleet, &answering(&[BROWSER]), Cut::Nothing);
    let plan = fleet.jobs.plan_for(browser).await.unwrap();
    assert!(
        plan.nodes[0].warnings.iter().any(|w| w
            .message
            .contains("pings your browser's address 192.168.1.50")),
        "{plan:#?}"
    );
    let job = fleet
        .ends(fleet.jobs.apply_for(revision, None, browser))
        .await;
    assert_eq!(job.state, JobState::Succeeded, "{job:#?}");
}

#[tokio::test]
async fn a_backup_restored_onto_it_proves_its_lan_or_is_refused() {
    let fleet = fleet(&[LOCAL]).await;
    let gw = fleet.nodes[0].0.id;
    let revision = fleet.head().await.meta.id;
    let browser = BROWSER.parse().ok();
    local(&fleet, &answering(&[BROWSER]), Cut::Nothing);
    let job = fleet
        .ends(fleet.jobs.apply_for(revision, None, browser))
        .await;
    assert_eq!(job.state, JobState::Succeeded, "{job:#?}");
    let before = fleet.store.backups(gw).await.unwrap()[0].id;

    // Nothing to prove its LAN with: refused before anything changes.
    let applied = fleet.fake(0).file("network");
    local(&fleet, &answering(&[]), Cut::Nothing);
    let job = fleet.ends(fleet.jobs.restore(gw, before, None, None)).await;
    let error = job.error.unwrap();
    assert_eq!(error.code, JobErrorCode::Refused, "{error:?}");
    assert!(
        error.message.ends_with("then restore again"),
        "{}",
        error.message
    );
    assert_eq!(fleet.fake(0).file("network"), applied);

    // The browser answers before but not after: rolled back.
    local(&fleet, &answering(&[BROWSER]), Cut::Pings);
    let job = fleet
        .ends(fleet.jobs.restore(gw, before, browser, None))
        .await;
    let error = job.error.unwrap();
    assert_eq!(error.code, JobErrorCode::RolledBack, "{error:?}");
    assert!(
        error.message.contains("its LAN isn't proven"),
        "{}",
        error.message
    );
    assert_eq!(fleet.fake(0).file("network"), applied);

    // It answers throughout: restored.
    local(&fleet, &answering(&[BROWSER]), Cut::Nothing);
    let job = fleet
        .ends(fleet.jobs.restore(gw, before, browser, None))
        .await;
    assert_eq!(job.state, JobState::Succeeded, "{job:#?}");
    assert_ne!(fleet.fake(0).file("network"), applied);
}
