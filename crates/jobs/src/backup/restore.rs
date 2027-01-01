//! Restoring a backup's configuration onto its node (features/lifecycle.md, Backups; D-126): the
//! UCI packages the backup holds (`/etc/config/*`) go back through the transaction tool, so a
//! node that doesn't come back as healthy rolls back by itself. The backup's other files
//! (passwords, host keys, scripts) are not restored: its archive can be downloaded for
//! `sysupgrade -r`.
//!
//! connect → check (managed, no open transaction; the archive's packages parse; those that
//! differ from the node's; the health baseline) → backup (what it holds now, reason `restore`)
//! → stage (the packages that differ, checked by `uci`) → apply (the dead-man timer of an uplink
//! change) → verify (a new login at its address, as healthy as before within the uplink's
//! verify time; else rolled back) → confirm.
//!
//! On the gateway this controller runs on, which loopback always reaches, the check also finds
//! the witnesses of its LAN as an apply does (D-166: the other adopted nodes, else the admin's
//! browser, else a LAN neighbour; none refuses the restore), and the verify waits for their
//! proof too.

use std::{collections::BTreeMap, net::IpAddr, sync::Arc};

use serde::de::DeserializeOwned;
use tokio::{sync::Mutex as AsyncMutex, time::Instant};
use tracing::{info, warn};
use uniwrt_core::{BackupId, NodeId, UserId};
use uniwrt_model::{
    facts::NodeFacts,
    inventory::{Backup, BackupReason},
    job::{JobError, JobErrorCode, JobKind, NewJob, StepName},
    node::Node,
};
use uniwrt_node::{
    archive,
    proto::ops::Set,
    txn::{self, OpenState, Outcome, TxnId, current},
};
use uniwrt_store::{ApplyRepo as _, NodeRepo as _, SettingsRepo as _, Store};

use super::take;
use crate::{
    Remote,
    apply::{
        health::Health,
        proof::{self, Proof, Witness},
        survey,
    },
    errors::{chain, internal, txn_error},
    manage,
    progress::Progress,
    runner::Shared,
};

/// The facts the health checks read.
const SETS: [Set; 5] = [
    Set::Board,
    Set::Interfaces,
    Set::Radios,
    Set::Batman,
    Set::Stations,
];

/// The setting holding the restores whose confirm was started, by node: reconciled at start
/// so a crash between the node's confirmation and clearing its applied revision can't leave a
/// stale revision record behind.
const INTENT_KEY: &str = "restore/pending";

static INTENTS_LOCK: AsyncMutex<()> = AsyncMutex::const_new(());

const STEPS: [StepName; 7] = [
    StepName::Connect,
    StepName::Check,
    StepName::Backup,
    StepName::Stage,
    StepName::Apply,
    StepName::Verify,
    StepName::Confirm,
];

async fn read_intents(store: &Store) -> uniwrt_store::Result<BTreeMap<i64, i64>> {
    let Some(value) = store.setting(INTENT_KEY).await? else {
        return Ok(BTreeMap::new());
    };
    let Some(map) = value.as_object() else {
        return Ok(BTreeMap::new());
    };
    Ok(map
        .iter()
        .filter_map(|(node, backup)| Some((node.parse().ok()?, backup.as_i64()?)))
        .collect())
}

async fn write_intents(store: &Store, intents: &BTreeMap<i64, i64>) -> uniwrt_store::Result<()> {
    let value = if intents.is_empty() {
        serde_json::Value::Null
    } else {
        serde_json::Value::Object(
            intents
                .iter()
                .map(|(node, backup)| (node.to_string(), serde_json::json!(backup)))
                .collect(),
        )
    };
    store.put_setting(INTENT_KEY, value).await
}

/// Records that `node`'s restore is about to confirm `backup`.
pub(crate) async fn mark_intent(
    store: &Store,
    node: NodeId,
    backup: BackupId,
) -> Result<(), JobError> {
    let _lock = INTENTS_LOCK.lock().await;
    let mut intents = read_intents(store)
        .await
        .map_err(|err| internal("reading restore intents", &err))?;
    intents.insert(node.get(), backup.get());
    write_intents(store, &intents)
        .await
        .map_err(|err| internal("recording the restore intent", &err))
}

async fn clear_intent(store: &Store, node: NodeId) {
    let _lock = INTENTS_LOCK.lock().await;
    let result = async {
        let mut intents = read_intents(store).await?;
        if intents.remove(&node.get()).is_some() {
            write_intents(store, &intents).await?;
        }
        Ok::<(), uniwrt_store::Error>(())
    }
    .await;
    if let Err(err) = result {
        warn!(%err, "cannot clear the restore intent");
    }
}

/// Clears the applied revision of every node whose restore was interrupted after its confirm
/// was started. The next apply repairs the node's real state either way.
pub(crate) async fn reconcile(store: &Store) {
    let _lock = INTENTS_LOCK.lock().await;
    let intents = match read_intents(store).await {
        Ok(intents) => intents,
        Err(err) => {
            warn!(%err, "cannot read restore intents");
            return;
        }
    };
    if intents.is_empty() {
        return;
    }
    let mut remaining = BTreeMap::new();
    for (node, backup) in intents {
        let id = NodeId::new(node);
        match store.clear_applied(id).await {
            Ok(_) => info!(
                node = %id,
                backup,
                "reconciled an interrupted restore: forgot the site's revision on it"
            ),
            Err(err) => {
                warn!(node = %id, %err, "cannot reconcile an interrupted restore");
                remaining.insert(node, backup);
            }
        }
    }
    if let Err(err) = write_intents(store, &remaining).await {
        warn!(%err, "cannot update restore intents");
    }
}

pub(crate) fn job(node: &Node, backup: &Backup, by: Option<UserId>) -> NewJob {
    NewJob {
        kind: JobKind::Restore,
        target: format!("{}, backup of {}", node.name, backup.taken_at),
        node: Some(node.id),
        revision: None,
        created_by: by,
        steps: STEPS.to_vec(),
        nodes: Vec::new(),
    }
}

pub(crate) async fn run(
    shared: Arc<Shared>,
    node: Node,
    backup: BackupId,
    browser: Option<IpAddr>,
    mut progress: Progress,
) {
    let result = restore(&shared, &node, backup, browser, &mut progress).await;
    match &result {
        Ok(()) => info!(node = %node.id, %backup, "backup restored"),
        Err(err) => warn!(node = %node.id, code = ?err.code, "{}", err.message),
    }
    progress.finish(result.err()).await;
}

fn refused(message: impl Into<String>) -> JobError {
    JobError {
        code: JobErrorCode::Refused,
        message: message.into(),
    }
}

/// The packages to put back, how healthy the node is before, and what proves its LAN after
/// (the gateway this controller runs on).
struct Checked {
    changed: BTreeMap<String, String>,
    baseline: Health,
    proof: Option<Proof>,
}

async fn restore(
    shared: &Shared,
    node: &Node,
    backup: BackupId,
    browser: Option<IpAddr>,
    progress: &mut Progress,
) -> Result<(), JobError> {
    let remote = manage::connect(shared, node, progress).await?;
    let checked = check(shared, node, backup, browser, remote.as_ref(), progress).await;
    let checked = match checked {
        Ok(Some(checked)) => checked,
        Ok(None) => {
            remote.close().await;
            // Proven to hold the backup: it no longer holds the site's revision, even when a
            // previous restore confirmed it and failed before bookkeeping finished.
            shared
                .store
                .clear_applied(node.id)
                .await
                .map_err(|err| internal("clearing the applied revision", &err))?;
            clear_intent(&shared.store, node.id).await;
            for step in &STEPS[2..] {
                progress
                    .skip(*step, "It holds the backup's configuration already")
                    .await;
            }
            return Ok(());
        }
        Err(err) => {
            remote.close().await;
            return Err(err);
        }
    };
    let txn = TxnId::new(format!("uniwrt-{}", progress.job_id().get()))
        .map_err(|err| internal("naming the transaction", &err))?;
    let staged = async {
        progress.start(StepName::Backup).await;
        let kept = take(shared, node.id, remote.as_ref(), BackupReason::Restore).await?;
        progress.done(Some(kept)).await;
        stage(remote.as_ref(), &txn, &checked.changed, progress).await
    }
    .await;
    if let Err(err) = staged {
        remote.close().await;
        return Err(err);
    }
    progress.start(StepName::Apply).await;
    let timer = shared.timing.timer_uplink;
    let command = txn::apply(&txn, timer);
    let applied = remote
        .exec(command.request.clone())
        .await
        .and_then(|output| command.parse(output));
    remote.close().await;
    // Applied, or the answer is lost with the reload: the verify tells.
    if let Err(err @ uniwrt_node::Error::Txn { .. }) = applied {
        return Err(txn_error(&err, "It could not apply the configuration"));
    }
    progress
        .done(Some(format!(
            "{}: it rolls back by itself unless confirmed within {} s",
            checked
                .changed
                .keys()
                .cloned()
                .collect::<Vec<_>>()
                .join(", "),
            timer.as_secs()
        )))
        .await;
    let remote = verify(shared, node, &checked, &txn, progress).await?;
    // Restores a backup's packages onto its node, and forgets the revision the site thought it
    // held: it now holds the backup's configuration, not the site's.
    progress.start(StepName::Confirm).await;
    if let Err(err) = mark_intent(&shared.store, node.id, backup).await {
        remote.close().await;
        return Err(err);
    }
    let confirmed = confirm(shared, node, &txn, remote.as_ref()).await;
    remote.close().await;
    confirmed?;
    shared
        .store
        .clear_applied(node.id)
        .await
        .map_err(|err| internal("clearing the applied revision", &err))?;
    clear_intent(&shared.store, node.id).await;
    progress
        .done(Some(
            "It holds the backup's configuration; the site's revision differs from it until \
             the next apply"
                .to_owned(),
        ))
        .await;
    Ok(())
}

/// Confirms the restored transaction; a lost reply logs in again, reads the node's status and
/// confirms idempotently instead of reporting a failed restore after the node confirmed.
async fn confirm(
    shared: &Shared,
    node: &Node,
    txn: &TxnId,
    remote: &dyn Remote,
) -> Result<(), JobError> {
    let command = txn::confirm(txn);
    let first = remote
        .exec(command.request.clone())
        .await
        .and_then(|output| command.parse(output));
    if first.is_ok() {
        return Ok(());
    }
    let err = first.err().unwrap_or_else(|| {
        uniwrt_node::Error::Protocol("confirm failed without an error".to_owned())
    });
    let fresh = manage::login(shared, node).await;
    let probe = match &fresh {
        Ok(remote) => remote.as_ref(),
        Err(_) => remote,
    };
    let status = call(probe, &txn::status()).await;
    let outcome = node_outcome(&status, txn.as_str());
    let open_applied = status
        .as_ref()
        .ok()
        .and_then(|status| status.as_ref()?.open.as_ref())
        .is_some_and(|open| open.id == txn.as_str() && open.state == OpenState::Applied);
    if outcome == Some(Outcome::Confirmed) {
        // Best effort: an idempotent confirm finishes the node's journal.
        let _ = call(probe, &command).await;
        if let Ok(remote) = fresh {
            remote.close().await;
        }
        return Ok(());
    }
    if open_applied && call(probe, &command).await.is_ok() {
        if let Ok(remote) = fresh {
            remote.close().await;
        }
        return Ok(());
    }
    if let Ok(remote) = fresh {
        remote.close().await;
    }
    Err(txn_error(&err, "Confirming the restored configuration"))
}

fn node_outcome(status: &uniwrt_node::Result<Option<txn::Status>>, id: &str) -> Option<Outcome> {
    let Ok(Some(status)) = status else {
        return None;
    };
    if let Some(last) = &status.last
        && last.id == id
    {
        return Some(last.outcome);
    }
    if let Some(open) = &status.open
        && open.id == id
        && open.state == OpenState::Confirmed
    {
        return Some(Outcome::Confirmed);
    }
    None
}

async fn call<T: DeserializeOwned>(
    remote: &dyn Remote,
    command: &txn::Command<T>,
) -> uniwrt_node::Result<T> {
    command.parse(remote.exec(command.request.clone()).await?)
}

/// The Check step: `None` when the node holds the backup's packages already.
async fn check(
    shared: &Shared,
    node: &Node,
    backup: BackupId,
    browser: Option<IpAddr>,
    remote: &dyn Remote,
    progress: &mut Progress,
) -> Result<Option<Checked>, JobError> {
    progress.start(StepName::Check).await;
    if !survey::idle_tool(remote).await.map_err(refused)? {
        return Err(refused(
            "It lacks the transaction tool: enable management first",
        ));
    }
    let (found, tarball) = shared
        .vault
        .open_backup(backup)
        .await
        .map_err(|err| internal("opening the backup", &err))?
        .ok_or_else(|| refused("The backup is gone"))?;
    if found.node != node.id {
        return Err(refused("The backup is another node's"));
    }
    let entries = archive::entries(&tarball).map_err(|err| refused(err.to_string()))?;
    let mut packages = BTreeMap::new();
    for (name, bytes) in archive::config_files(&entries) {
        let text = String::from_utf8(bytes.to_vec())
            .map_err(|_| refused(format!("Its {name} isn't UTF-8 text")))?;
        uniwrt_uci::parse(&name, &text)
            .map_err(|err| refused(format!("Its {name} doesn't parse: {err}")))?;
        packages.insert(name, text);
    }
    if packages.is_empty() {
        return Err(refused("The backup holds no /etc/config package"));
    }
    let count = packages.len();
    let names: Vec<&str> = packages.keys().map(String::as_str).collect();
    let read = current::packages(&names).map_err(|err| refused(err.to_string()))?;
    let held = remote
        .exec(read.request.clone())
        .await
        .and_then(|output| read.parse(output))
        .map_err(|err| refused(format!("Cannot read its configuration: {}", chain(&err))))?;
    let changed: BTreeMap<String, String> = packages
        .into_iter()
        .filter(|(name, text)| held.get(name).and_then(Option::as_ref) != Some(text))
        .collect();
    if changed.is_empty() {
        progress
            .done(Some(
                "It holds the backup's configuration already".to_owned(),
            ))
            .await;
        return Ok(None);
    }
    let local = node.is_local();
    let sets = if local {
        [&SETS[..], &[Set::Neighbors]].concat()
    } else {
        SETS.to_vec()
    };
    let facts = survey::collect(shared, remote, &sets, &[Set::Board])
        .await
        .map_err(refused)?;
    let baseline = Health::measure(node.role, &facts, survey::dns(remote, node.role).await);
    let proof = if local {
        let witnesses = shared
            .store
            .nodes()
            .await
            .map_err(|err| internal("reading the nodes", &err))?
            .into_iter()
            .filter(|other| other.id != node.id)
            .map(|other| Witness {
                hosts: vec![other.host.clone()],
                node: other,
            })
            .collect();
        let found = Proof::gather(shared, remote, &facts, witnesses, browser).await;
        Some(found.ok_or_else(|| refused(proof::unprovable("restore again")))?)
    } else {
        None
    };
    progress
        .done(Some(format!(
            "{} of the backup's {} packages differ: {}",
            changed.len(),
            count,
            changed.keys().cloned().collect::<Vec<_>>().join(", ")
        )))
        .await;
    Ok(Some(Checked {
        changed,
        baseline,
        proof,
    }))
}

/// The Stage step: the packages staged and checked by `uci`.
async fn stage(
    remote: &dyn Remote,
    txn: &TxnId,
    changed: &BTreeMap<String, String>,
    progress: &mut Progress,
) -> Result<(), JobError> {
    progress.start(StepName::Stage).await;
    let staged = async {
        let command = txn::stage(txn, [])?;
        command.parse(remote.exec(command.request.clone()).await?)?;
        for (name, text) in changed {
            let command = txn::put(txn, name, text.clone())?;
            command.parse(remote.exec(command.request.clone()).await?)?;
        }
        let command = txn::check(txn);
        command.parse(remote.exec(command.request.clone()).await?)
    }
    .await;
    staged.map_err(|err| txn_error(&err, "The node refused the backup's configuration"))?;
    progress
        .done(Some("Staged and checked; nothing changed yet".to_owned()))
        .await;
    Ok(())
}

/// The Verify step: a new login, and the health of before (and the LAN's proof) within the
/// uplink's verify time; else the transaction rolls back. Returns the login to confirm over.
async fn verify(
    shared: &Shared,
    node: &Node,
    checked: &Checked,
    txn: &TxnId,
    progress: &mut Progress,
) -> Result<Box<dyn Remote>, JobError> {
    progress.start(StepName::Verify).await;
    let deadline = Instant::now() + shared.timing.verify_uplink;
    let mut why;
    loop {
        tokio::time::sleep(shared.timing.poll).await;
        match manage::login(shared, node).await {
            Ok(remote) => {
                match healthy(shared, node, checked, remote.as_ref()).await {
                    Ok(()) => {
                        let done = if checked.proof.is_some() {
                            "Reachable, as healthy as before, and its LAN proven"
                        } else {
                            "Reachable and as healthy as before"
                        };
                        progress.done(Some(done.to_owned())).await;
                        return Ok(remote);
                    }
                    Err(regressions) => why = regressions,
                }
                if Instant::now() >= deadline {
                    let rolled = roll_back(remote.as_ref(), txn).await;
                    remote.close().await;
                    return Err(rolled_back(shared, &why, rolled));
                }
                remote.close().await;
            }
            Err(err) => why = format!("it didn't answer ({})", err.message),
        }
        if Instant::now() >= deadline {
            return Err(rolled_back(shared, &why, false));
        }
    }
}

async fn healthy(
    shared: &Shared,
    node: &Node,
    checked: &Checked,
    remote: &dyn Remote,
) -> Result<(), String> {
    let facts: NodeFacts = survey::collect(shared, remote, &SETS, &[Set::Board]).await?;
    let dns = survey::dns(remote, node.role).await;
    let regressions = Health::measure(node.role, &facts, dns).regressions(&checked.baseline);
    if !regressions.is_empty() {
        return Err(regressions.join(", "));
    }
    if let Some(proof) = &checked.proof
        && let Some(missing) = proof.missing(shared, remote).await
    {
        return Err(format!("its LAN isn't proven: {missing}"));
    }
    Ok(())
}

/// Whether the rollback was done at once.
async fn roll_back(remote: &dyn Remote, txn: &TxnId) -> bool {
    let command = txn::rollback(txn);
    remote
        .exec(command.request.clone())
        .await
        .and_then(|output| command.parse(output))
        .is_ok()
}

fn rolled_back(shared: &Shared, why: &str, now: bool) -> JobError {
    JobError {
        code: JobErrorCode::RolledBack,
        message: if now {
            format!("After the restore {why}: it was rolled back and holds what it had")
        } else {
            format!(
                "After the restore {why}: it rolls back by itself within {} s of the apply",
                shared.timing.timer_uplink.as_secs()
            )
        },
    }
}
