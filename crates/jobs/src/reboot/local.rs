//! Restarting the router this controller runs on (features/network.md, Restarts; D-166). The
//! controller stops with it, so the job keeps a resume record first, the kernel's boot id, and
//! sends `reboot`; once the router and the controller are back, [`resume`] logs in over loopback
//! again, and a new boot id proves the restart. A controller still running when the router
//! should have gone down finds the same boot id: it didn't restart.

use std::{sync::Arc, time::Duration};

use tokio::time::Instant;
use tracing::{info, warn};
use uniwrt_core::NodeId;
use uniwrt_model::{
    job::{JobError, JobErrorCode, JobNodeState, JobResume},
    node::Node,
};
use uniwrt_node::ExecRequest;
use uniwrt_store::{JobRepo as _, NodeRepo as _};

use super::{COMMAND_TIMEOUT, failed, not_back, other_key, summary};
use crate::{
    Remote,
    errors::{internal, last_line},
    manage::login,
    progress::Progress,
    runner::Shared,
};

/// Changes at every boot.
const BOOT_ID: &str = "/proc/sys/kernel/random/boot_id";

/// Restarts `node`, the router this controller runs on, and waits: the controller normally
/// stops meanwhile and [`resume`] finishes; how long it took when it didn't.
pub(super) async fn reboot(
    shared: &Shared,
    node: &Node,
    progress: &mut Progress,
) -> Result<Duration, JobError> {
    let timing = &shared.timing.reboot;
    let remote = login(shared, node).await?;
    let before = boot_id(remote.as_ref()).await;
    let before = match before {
        Ok(before) => before,
        Err(err) => {
            remote.close().await;
            return Err(err);
        }
    };
    let resume = JobResume::Reboot {
        node: node.id,
        boot_id: before.clone(),
    };
    if let Err(err) = shared
        .store
        .set_job_resume(progress.job_id(), Some(resume))
        .await
    {
        remote.close().await;
        return Err(internal("keeping the job's resume record", &err));
    }
    progress
        .node(
            node.id,
            JobNodeState::Applied,
            "Restarting: this controller stops with it and goes on once it is back",
        )
        .await;
    let start = Instant::now();
    let sent = remote
        .exec(ExecRequest::new(["reboot"]).timeout(COMMAND_TIMEOUT))
        .await;
    drop(remote);
    if let Ok(output) = sent
        && !output.status.success()
    {
        let said = [output.stderr, output.stdout].concat();
        return Err(failed(format!("reboot refused: {}", last_line(&said))));
    }
    // Still running once it should be down: the login tells whether it restarted all the same.
    tokio::time::sleep(timing.down).await;
    back(
        shared,
        node,
        &before,
        timing.back.saturating_sub(start.elapsed()),
    )
    .await?;
    Ok(start.elapsed())
}

/// Goes on with a restart of `node`, the router this controller runs on, after the controller
/// came back: a login over loopback with another boot id than `boot_id` finishes the job, whose
/// nodes number `count`.
pub(crate) async fn resume(
    shared: Arc<Shared>,
    node: NodeId,
    boot_id: String,
    count: usize,
    mut progress: Progress,
) {
    let result = resumed(&shared, node, &boot_id, count, &mut progress).await;
    match &result {
        Ok(()) => info!(%node, "the router this controller runs on restarted"),
        Err(err) => warn!(%node, code = ?err.code, "{}", err.message),
    }
    progress.finish(result.err()).await;
}

async fn resumed(
    shared: &Shared,
    id: NodeId,
    boot_id: &str,
    count: usize,
    progress: &mut Progress,
) -> Result<(), JobError> {
    let node = shared
        .store
        .node(id)
        .await
        .map_err(|err| internal("reading the node", &err))?
        .ok_or_else(|| failed("The router this controller runs on is no longer adopted"))?;
    match back(shared, &node, boot_id, shared.timing.reboot.back).await {
        Ok(()) => {
            progress
                .node(
                    id,
                    JobNodeState::Verified,
                    "Back, with this controller, after the restart",
                )
                .await;
        }
        Err(mut err) => {
            progress.node(id, JobNodeState::Failed, &err.message).await;
            err.message = format!("{}: {}", node.name, err.message);
            return Err(err);
        }
    }
    progress.done(Some(summary(count, &node.name))).await;
    Ok(())
}

/// Waits up to `within` for a login to `node`, then fails unless its boot id differs from
/// `before`.
async fn back(
    shared: &Shared,
    node: &Node,
    before: &str,
    within: Duration,
) -> Result<(), JobError> {
    let timing = &shared.timing.reboot;
    let deadline = Instant::now() + within;
    loop {
        match login(shared, node).await {
            Ok(remote) => {
                let now = boot_id(remote.as_ref()).await;
                remote.close().await;
                if now? == before {
                    return Err(failed(
                        "It didn't restart: its kernel runs the same boot as before",
                    ));
                }
                return Ok(());
            }
            Err(err) if err.code == JobErrorCode::HostKeyMismatch => return Err(other_key()),
            Err(_) if Instant::now() >= deadline => return Err(not_back(timing)),
            Err(_) => tokio::time::sleep(timing.poll).await,
        }
    }
}

/// The kernel's boot id, which changes at every boot.
pub(crate) async fn boot_id(remote: &dyn Remote) -> Result<String, JobError> {
    let output = remote
        .exec(ExecRequest::new(["cat", BOOT_ID]))
        .await
        .and_then(|output| output.check("cat"))
        .map_err(|err| crate::errors::node_error(&err, "Cannot read its boot id"))?;
    let id = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if id.is_empty() {
        return Err(failed(format!("{BOOT_ID} is empty")));
    }
    Ok(id)
}
