//! The verify phase of an apply (features/lifecycle.md, Render → diff → apply, step 4): every
//! node at once over a new login at the address it moves to; it applied and reloaded, its
//! timer is extended, its SSH servers run as applied and take a new login where it rewrote them
//! ([`ssh`](super::ssh), D-150), the bridging gateway sees this controller come from the new
//! subnet (D-081), its health holds against the baseline, and on the gateway this controller runs
//! on its LAN proves itself ([`proof`](super::proof), D-166). The first failure stops the others
//! and rolls everything back.

use std::{
    net::IpAddr,
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
};

use futures_util::future::join_all;
use tokio::time::{Instant, sleep};
use uniwrt_model::job::{JobError, JobErrorCode, JobNodeState};
use uniwrt_node::txn::{self, OpenState, TxnId};

use super::{
    controller,
    health::{self, Health},
    run::{Live, Run, failed, nodes},
    survey,
};
use crate::{errors::chain, progress::Progress, runner::Shared};

/// Why a node stopped verifying: another one failed.
pub(super) const STOPPED: &str = "stopped: another node failed";

impl Run<'_> {
    /// Verifies every node at once; the first failure stops the others.
    pub(crate) async fn verify(&mut self, progress: &mut Progress) -> Result<String, JobError> {
        let stop = AtomicBool::new(false);
        let active = self.active();
        let pending = AtomicUsize::new(active.len());
        let (shared, txn) = (self.shared, &self.txn);
        let results = join_all(
            self.lives
                .iter_mut()
                .filter(|live| live.active)
                .map(|live| verify(shared, txn, live, &stop, &pending)),
        )
        .await;
        let mut first = None;
        for (live, result) in self.lives.iter().filter(|live| live.active).zip(&results) {
            let (state, detail) = match result {
                Ok(()) => (JobNodeState::Verified, format!("Healthy at {}", live.host)),
                Err(why) if why == STOPPED => continue,
                Err(why) => {
                    first.get_or_insert_with(|| format!("{}: {why}", live.node.name));
                    (JobNodeState::Failed, why.clone())
                }
            };
            progress.node(live.node.id, state, detail).await;
        }
        if let Some(first) = first {
            self.roll_back(progress).await;
            return Err(failed(
                JobErrorCode::RolledBack,
                format!("Rolled back. {first}"),
            ));
        }
        Ok(format!("{} healthy", nodes(active.len())))
    }
}

/// Verifies one node over a new login: it applied and reloaded, its timer is extended, and its
/// health holds against the baseline; then keeps its timer alive while the others verify.
async fn verify(
    shared: &Shared,
    txn: &TxnId,
    live: &mut Live,
    stop: &AtomicBool,
    pending: &AtomicUsize,
) -> Result<(), String> {
    let result = async {
        check(shared, txn, live, stop).await?;
        pending.fetch_sub(1, Ordering::SeqCst);
        let poll = shared.timing.poll;
        loop {
            if stop.load(Ordering::SeqCst) {
                return Err(STOPPED.to_owned());
            }
            if pending.load(Ordering::SeqCst) == 0 {
                return Ok(());
            }
            sleep(poll).await;
            let timeout = live.part.timeout;
            if live.deadline.is_some_and(|deadline| {
                deadline.saturating_duration_since(Instant::now()) < timeout / 2
            }) && let Err(why) = extend_timer(shared, txn, live).await
            {
                return Err(why);
            }
        }
    }
    .await;
    if result.is_err() {
        stop.store(true, Ordering::SeqCst);
    }
    result
}

/// Waits until `live`'s transaction reports `applied`, logging in again at `candidates` when
/// the login drops. Stops at once when another node's verify failed.
pub(super) async fn wait_applied(
    shared: &Shared,
    txn: &TxnId,
    live: &mut Live,
    candidates: &[String],
    until: Instant,
    stop: Option<&AtomicBool>,
) -> Result<(), String> {
    loop {
        if stop.is_some_and(|stop| stop.load(Ordering::SeqCst)) {
            return Err(STOPPED.to_owned());
        }
        match live.tool(&txn::status()).await {
            Ok(status) => {
                let status = status.ok_or_else(|| "The transaction tool is gone".to_owned())?;
                match &status.open {
                    Some(open) if open.id == txn.as_str() => match open.state {
                        OpenState::Applied => return Ok(()),
                        OpenState::RollingBack => return Err("It is rolling back".to_owned()),
                        _ => {}
                    },
                    _ => {
                        return Err(match status.last.filter(|last| last.id == txn.as_str()) {
                            Some(last) => format!(
                                "It rolled back by itself ({})",
                                last.reason.map_or("unknown", reason)
                            ),
                            None => "Its transaction isn't open: it never applied".to_owned(),
                        });
                    }
                }
            }
            Err(_) => {
                live.reconnect(shared, candidates).await;
            }
        }
        if Instant::now() >= until {
            return Err(format!(
                "Still reloading after {} s",
                until
                    .saturating_duration_since(Instant::now())
                    .as_secs()
                    .max(shared.timing.verify.as_secs())
            ));
        }
        sleep(shared.timing.poll).await;
    }
}

/// Extends `live`'s dead-man timer; a lost login or a failed extend reconnects at the node's
/// candidates and tries again once, rather than letting the timer expire silently. Fails with
/// a clear reason when the timer can no longer be extended.
async fn extend_timer(shared: &Shared, txn: &TxnId, live: &mut Live) -> Result<(), String> {
    let timeout = live.part.timeout;
    match live.tool(&txn::extend(txn, timeout)).await {
        Ok(_) => {
            live.deadline = Some(Instant::now() + timeout);
            Ok(())
        }
        Err(first) => {
            let first = chain(&first);
            let candidates = live.candidates();
            if !live.reconnect(shared, &candidates).await {
                return Err(format!(
                    "Cannot extend its timer: {first} (cannot log in again)"
                ));
            }
            match live.tool(&txn::extend(txn, timeout)).await {
                Ok(_) => {
                    live.deadline = Some(Instant::now() + timeout);
                    Ok(())
                }
                Err(retry) => Err(format!(
                    "Cannot extend its timer after reconnecting: {}",
                    chain(&retry)
                )),
            }
        }
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "the verify checks follow the apply's checks in order"
)]
async fn check(
    shared: &Shared,
    txn: &TxnId,
    live: &mut Live,
    stop: &AtomicBool,
) -> Result<(), String> {
    let timing = &shared.timing;
    let window = if live.part.uplink {
        timing.verify_uplink
    } else {
        timing.verify
    };
    let until = Instant::now() + window;
    let stopped = || stop.load(Ordering::SeqCst);
    let late = || Instant::now() >= until;

    let candidates = live.candidates();
    loop {
        if stopped() {
            return Err(STOPPED.to_owned());
        }
        if live.reconnect(shared, &candidates).await {
            break;
        }
        if late() {
            return Err(format!(
                "Unreachable at {} since it applied",
                candidates.join(" or ")
            ));
        }
        sleep(timing.poll).await;
    }

    if !live.follows() {
        wait_applied(shared, txn, live, &candidates, until, Some(stop)).await?;
        extend_timer(shared, txn, live).await?;
    }
    super::ssh::check(shared, live, &candidates, until, stop).await?;

    // The bridge holds until this controller comes from the new subnet: a new login each time,
    // since it is the controller's own address that changes.
    if let Some(bridge) = live.part.bridge.clone() {
        let subnet = bridge.new.trunc();
        loop {
            if stopped() {
                return Err(STOPPED.to_owned());
            }
            let login = survey::login(shared, &live.node, &live.host).await;
            let seen = if let Ok((_, remote)) = login {
                let seen = controller::read(remote.as_ref()).await;
                live.replace_remote(remote).await;
                seen
            } else {
                None
            };
            if let Some(IpAddr::V4(client)) = seen
                && subnet.contains(&client)
            {
                break;
            }
            if late() {
                let from = seen.map_or_else(|| "nowhere".to_owned(), |ip| ip.to_string());
                return Err(format!(
                    "This controller still reaches it from {from}, outside {subnet}, {} s after \
                     its ports bounced. Is this host a DHCP client wired to the gateway? Behind \
                     a switch, renew its lease while the apply verifies; a static address has \
                     to move by hand first",
                    window.as_secs()
                ));
            }
            sleep(timing.poll).await;
        }
    }

    loop {
        if stopped() {
            return Err(STOPPED.to_owned());
        }
        let problems = if let Some(remote) = live.remote.as_deref() {
            match survey::collect(shared, remote, &health::SETS, &health::SETS).await {
                Ok(facts) => {
                    let dns = survey::dns(remote, live.node.role).await;
                    let mut problems =
                        Health::measure(live.node.role, &facts, dns).regressions(&live.baseline);
                    for m in &live.expected {
                        if !super::channels::runs(&facts.radios, m) {
                            problems.push(format!(
                                "{} is not on channel {} at {} MHz",
                                m.radio,
                                m.channel,
                                m.width.mhz()
                            ));
                        }
                    }
                    problems
                }
                Err(why) => {
                    live.reconnect(shared, &candidates).await;
                    vec![why]
                }
            }
        } else {
            live.reconnect(shared, &candidates).await;
            vec!["Its login dropped".to_owned()]
        };
        if problems.is_empty() {
            break;
        }
        if late() {
            return Err(problems.join("; "));
        }
        sleep(timing.poll).await;
    }

    proven(shared, live, &candidates, until, stop).await
}

/// Waits until `live`'s LAN proves itself, on the gateway this controller runs on, which
/// loopback always reaches (D-166); at once elsewhere.
async fn proven(
    shared: &Shared,
    live: &mut Live,
    candidates: &[String],
    until: Instant,
    stop: &AtomicBool,
) -> Result<(), String> {
    let Some(proof) = live.proof.clone() else {
        return Ok(());
    };
    let stopped = || stop.load(Ordering::SeqCst);
    loop {
        if stopped() {
            return Err(STOPPED.to_owned());
        }
        let missing = if let Some(remote) = live.remote.as_deref() {
            proof.missing(shared, remote).await
        } else {
            live.reconnect(shared, candidates).await;
            Some("Its login dropped".to_owned())
        };
        let Some(missing) = missing else {
            return Ok(());
        };
        if Instant::now() >= until {
            return Err(format!(
                "This controller runs on it, and its LAN isn't proven since it applied: {missing}"
            ));
        }
        sleep(shared.timing.poll).await;
    }
}

fn reason(reason: txn::Reason) -> &'static str {
    match reason {
        txn::Reason::Timeout => "its timer ran out",
        txn::Reason::Boot => "it rebooted",
        txn::Reason::Requested => "the controller asked",
        txn::Reason::Invalid => "its configuration was invalid",
        txn::Reason::Unknown => "unknown",
    }
}
