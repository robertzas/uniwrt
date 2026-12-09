//! Adopting the router the controller runs on (D-166), over the scripted node of
//! [`crate::testing`] standing in for loopback and a directory for the router's files.

use std::{sync::Arc, time::Duration};

use tokio::sync::Notify;
use uniwrt_model::{
    job::{Job, JobState, StepName, StepState},
    node::NodeRole,
};
use uniwrt_store::NodeRepo as _;

use super::local::LocalHost;
use crate::{
    Error,
    testing::{Setup, setup},
};

const DROPBEAR: &str = "config dropbear 'main'\n\toption enable '1'\n\toption Port '22'\n";

/// A router's files under a temporary directory: OpenWrt 24.10.8, root with a password or not.
fn router(blank: bool) -> (tempfile::TempDir, LocalHost) {
    let dir = tempfile::tempdir().unwrap();
    let write = |file: &str, text: &str| {
        let path = dir.path().join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    write(
        "etc/openwrt_release",
        "DISTRIB_ID='OpenWrt'\nDISTRIB_RELEASE='24.10.8'\n",
    );
    write(
        "etc/shadow",
        if blank {
            "root:::0:99999:7:::\n"
        } else {
            "root:$5$salt$hash:20000:0:99999:7:::\n"
        },
    );
    write("etc/config/dropbear", DROPBEAR);
    let host = LocalHost::at(dir.path());
    (dir, host)
}

/// Adopts locally with the node's logins held until `before` ran, and waits for the job.
async fn adopt(setup: &Setup, host: &LocalHost, before: impl FnOnce()) -> Job {
    let gate = Arc::new(Notify::new());
    *setup.node.gate.lock().unwrap() = Some(Arc::clone(&gate));
    let mut updates = setup.jobs.subscribe();
    let started = setup.jobs.adopt_local(host, false, None).await.unwrap();
    before();
    *setup.node.gate.lock().unwrap() = None;
    gate.notify_waiters();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let job = updates.recv().await.unwrap();
            if job.id == started.id && job.state != JobState::Running {
                return (*job).clone();
            }
        }
    })
    .await
    .expect("the job ends")
}

fn state(job: &Job, name: StepName) -> StepState {
    job.steps
        .iter()
        .find(|step| step.name == name)
        .unwrap()
        .state
}

#[tokio::test]
async fn the_router_it_runs_on_is_adopted_over_loopback_with_the_key_in_its_files() {
    let setup = setup(true).await;
    let (dir, host) = router(false);
    let keys = dir.path().join("etc/dropbear/authorized_keys");
    // The files are the node's: what the controller wrote there, dropbear reads.
    let job = adopt(&setup, &host, || {
        *setup.node.authorized_keys.lock().unwrap() = std::fs::read_to_string(&keys).unwrap();
    })
    .await;

    assert_eq!(job.state, JobState::Succeeded, "{job:#?}");
    assert_eq!(job.target, "root@127.0.0.1:22");
    assert_eq!(state(&job, StepName::InstallKey), StepState::Skipped);
    assert_eq!(state(&job, StepName::SetPassword), StepState::Skipped);
    assert_eq!(
        std::fs::read_to_string(&keys).unwrap(),
        format!("{}\n", setup.key.authorized_key().unwrap())
    );
    let node = setup.store.node(job.node.unwrap()).await.unwrap().unwrap();
    assert_eq!(node.role, NodeRole::Gateway);
    assert!(node.is_local());
    let (_, adopted) = setup.jobs.local_gateway(&host).await.unwrap().unwrap();
    assert_eq!(adopted, Some(node.id));
    // Managed like any other (M10.3c2), but it can't leave: the controller would go with it.
    for err in [
        setup.jobs.reset(node.id, None).await.unwrap_err(),
        setup
            .jobs
            .decommission(node.id, true, None)
            .await
            .unwrap_err(),
    ] {
        assert!(
            matches!(&err, Error::Refused(why) if why.contains("runs this controller")),
            "{err}"
        );
    }
    assert!(setup.jobs.manage(node.id, true, None).await.is_ok());
}

#[tokio::test]
async fn a_router_without_a_root_password_gets_one_through_the_usual_path() {
    let setup = setup(true).await;
    setup.node.password.lock().unwrap().clear();
    let (dir, host) = router(true);
    let job = adopt(&setup, &host, || {}).await;

    assert_eq!(job.state, JobState::Succeeded, "{job:#?}");
    assert_eq!(state(&job, StepName::InstallKey), StepState::Done);
    assert_eq!(state(&job, StepName::SetPassword), StepState::Done);
    assert!(
        !dir.path().join("etc/dropbear/authorized_keys").exists(),
        "the job installed the key over SSH"
    );
    assert!(!setup.node.password.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_router_loopback_cant_reach_or_another_system_is_refused() {
    let setup = setup(true).await;
    let (dir, host) = router(false);
    std::fs::write(
        dir.path().join("etc/config/dropbear"),
        "config dropbear\n\toption Port '2222'\n",
    )
    .unwrap();
    let err = setup
        .jobs
        .adopt_local(&host, false, None)
        .await
        .unwrap_err();
    assert!(
        matches!(&err, Error::Refused(why) if why.contains("from 1024 up")),
        "{err}"
    );

    let elsewhere = LocalHost::at(tempfile::tempdir().unwrap().path());
    let err = setup
        .jobs
        .adopt_local(&elsewhere, false, None)
        .await
        .unwrap_err();
    assert!(
        matches!(&err, Error::Refused(why) if why.contains("OpenWrt")),
        "{err}"
    );
    assert!(
        setup
            .jobs
            .local_gateway(&elsewhere)
            .await
            .unwrap()
            .is_none()
    );
}
