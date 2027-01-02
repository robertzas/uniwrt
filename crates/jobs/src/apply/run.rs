//! The transaction phases of an apply, after the survey (features/lifecycle.md, Render → diff →
//! apply, steps 3–5): stage and check on every node, apply leaves → gateway with the dead-man
//! timers armed, verify every node at once over new connections, then confirm all; any failure
//! before a confirm rolls every applied node back. The gateway may have transactions after the
//! first ([`Round`], D-081): dropping the old address its bridge kept once this controller
//! reaches it from the new subnet, and the WAN's change last; each is planned again from what it
//! holds then, and a failure there rolls back that transaction alone ([`super::later`]). The
//! verify phase is [`super::verify`].

use std::{collections::BTreeMap, fmt::Write as _, time::Duration};

use serde::de::DeserializeOwned;
use tokio::time::Instant;
use tracing::warn;
use uniwrt_model::{
    apply::{CableEnd, PlanAction},
    job::{JobError, JobErrorCode, JobNodeState},
    node::{Node, NodeRole},
    site::SiteConfig,
};
use uniwrt_node::{
    HostKey,
    txn::{self, TxnId, code},
};
use uniwrt_render::Backhaul;

use super::{
    health::Health,
    plan::Part,
    round::Round,
    survey::{self, Member, Reading, VaultSecrets},
};
use crate::{Remote, errors::chain, progress::Progress, runner::Shared};

/// How much of the revision a node holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Holds {
    /// What it held before the apply.
    Before,
    /// Its first transactions are confirmed, a later one isn't (D-081).
    Part,
    /// All of it: its last transaction is confirmed, or it had none.
    Revision,
}

/// A node that changes, as the apply carries it out.
#[expect(
    clippy::struct_excessive_bools,
    reason = "the apply node's independent states"
)]
pub(crate) struct Live {
    pub(crate) node: Node,
    pub(crate) host_key: HostKey,
    /// The login the next command goes over; `None` once lost.
    pub(super) remote: Option<Box<dyn Remote>>,
    pub(crate) part: Part,
    pub(crate) reading: Reading,
    pub(super) baseline: Health,
    /// When its timer rolls it back, once applied.
    pub(super) deadline: Option<Instant>,
    /// Its current transaction is confirmed.
    pub(crate) confirmed: bool,
    /// Its confirm could not be resolved (the node may have recorded it).
    pub(super) confirm_unknown: bool,
    /// Where it answered last.
    pub(crate) host: String,
    /// It takes part in the current round.
    pub(super) active: bool,
    /// It was asked to take its new address while the gateway hands it out: only that one
    /// answers for it now.
    pub(super) moves: bool,
    /// How much of the revision its confirmed transactions gave it.
    pub(crate) holds: Holds,
    /// Its managed packages as it holds them after its last confirmed transaction.
    pub(crate) held: BTreeMap<String, String>,
    /// The cables batman-adv runs over, at the stage its part brings them to.
    pub(crate) backhaul: Vec<Backhaul>,
    /// What proves its LAN after each transaction, on the gateway this controller runs on.
    pub(super) proof: Option<super::proof::Proof>,
    /// The radios its Channels round moves, checked by verify.
    pub(super) expected: Vec<super::air::Move>,
}

impl From<Member> for Live {
    fn from(member: Member) -> Self {
        // A node with nothing to change before the backhaul round sits the first rounds out, as
        // does one whose radios' channels alone change (the Channels round's, D-113) and an AP
        // whose line goes (the Lines round's, D-169).
        let changes = member.part.plan.action == PlanAction::Change || member.part.follows();
        let later = member.part.air.is_some() || member.part.line_off.is_some();
        let first = changes && !(later && member.part.files.is_empty());
        Self {
            host: member.login.node.host.clone(),
            node: member.login.node,
            host_key: member.login.host_key,
            remote: Some(member.login.remote),
            reading: member.reading,
            baseline: member.baseline,
            deadline: None,
            confirmed: false,
            confirm_unknown: false,
            active: first,
            moves: false,
            holds: if changes { Holds::Before } else { Holds::Part },
            held: if changes {
                BTreeMap::new()
            } else {
                member.part.held.clone()
            },
            backhaul: member.backhaul,
            proof: member.proof,
            expected: Vec::new(),
            part: member.part,
        }
    }
}

impl Live {
    /// Runs a command of the tool over the current login.
    pub(super) async fn tool<T: DeserializeOwned>(
        &self,
        command: &txn::Command<T>,
    ) -> uniwrt_node::Result<T> {
        let remote = self
            .remote
            .as_ref()
            .ok_or_else(|| uniwrt_node::Error::Disconnected {
                what: "the apply's login".to_owned(),
            })?;
        let output = remote.exec(command.request.clone()).await?;
        command.parse(output)
    }

    /// The feed packages to install before its transaction.
    pub(crate) fn installs(
        &self,
    ) -> Option<&(
        uniwrt_model::facts::PackageManager,
        Vec<uniwrt_render::Requirement>,
    )> {
        self.part.installs.as_ref()
    }

    /// Runs a command over the current login.
    pub(crate) async fn exec(
        &self,
        request: uniwrt_node::ExecRequest,
    ) -> uniwrt_node::Result<uniwrt_node::ExecOutput> {
        let remote = self
            .remote
            .as_ref()
            .ok_or_else(|| uniwrt_node::Error::Disconnected {
                what: "the apply's login".to_owned(),
            })?;
        remote.exec(request).await
    }

    /// Nothing to apply this round, but an address to follow.
    pub(super) fn follows(&self) -> bool {
        self.part.follows()
    }

    /// The addresses to try, the one it moves to first, then where it answered last; only the
    /// new one while it bridges (the old one goes next) or was asked to move (verified at the
    /// old one, it would be lost once it moves).
    pub(super) fn candidates(&self) -> Vec<String> {
        let hosts: Vec<String> = self.part.address.iter().map(ToString::to_string).collect();
        if (self.part.bridge.is_some() || self.moves) && !hosts.is_empty() {
            return hosts;
        }
        self.anywhere()
    }

    /// Every address it may answer at: the one it moves to, where it answered last, and where
    /// it was before the apply (a rollback returns it there).
    fn anywhere(&self) -> Vec<String> {
        let mut hosts: Vec<String> = self.part.address.iter().map(ToString::to_string).collect();
        for host in [&self.host, &self.node.host] {
            if !hosts.contains(host) {
                hosts.push(host.clone());
            }
        }
        hosts
    }

    pub(super) async fn replace_remote(&mut self, remote: Box<dyn Remote>) {
        if let Some(old) = self.remote.replace(remote) {
            old.close().await;
        }
    }

    /// Logs in again at the first of `candidates` that answers.
    pub(super) async fn reconnect(&mut self, shared: &Shared, candidates: &[String]) -> bool {
        for host in candidates {
            if let Ok((_, remote)) = survey::login(shared, &self.node, host).await {
                self.replace_remote(remote).await;
                self.host.clone_from(host);
                return true;
            }
        }
        false
    }

    pub(crate) async fn close(&mut self) {
        if let Some(remote) = self.remote.take() {
            remote.close().await;
        }
    }
}

/// The phases' shared context.
pub(crate) struct Run<'a> {
    pub(crate) shared: &'a Shared,
    pub(super) site: &'a SiteConfig,
    pub(super) secrets: VaultSecrets,
    /// The current round's transaction.
    pub(crate) txn: TxnId,
    /// The first round's id, which the later rounds' derive from.
    pub(super) base: String,
    pub(crate) lives: Vec<Live>,
    /// The cables the backhaul round probes.
    pub(super) probes: Vec<[CableEnd; 2]>,
}

pub(super) fn failed(code: JobErrorCode, message: String) -> JobError {
    JobError { code, message }
}

impl<'a> Run<'a> {
    pub(crate) fn new(
        shared: &'a Shared,
        site: &'a SiteConfig,
        secrets: VaultSecrets,
        txn: TxnId,
        lives: Vec<Live>,
        probes: Vec<[CableEnd; 2]>,
    ) -> Self {
        Self {
            shared,
            site,
            secrets,
            base: txn.as_str().to_owned(),
            txn,
            lives,
            probes,
        }
    }

    /// The nodes in the current round.
    pub(super) fn active(&self) -> Vec<usize> {
        (0..self.lives.len())
            .filter(|&i| self.lives[i].active)
            .collect()
    }

    /// Stages and checks every transaction; nothing changes yet.
    pub(crate) async fn stage(&mut self, progress: &mut Progress) -> Result<String, JobError> {
        let active = self.active();
        for &i in &active {
            let live = &self.lives[i];
            let id = live.node.id;
            if live.follows() {
                let detail = format!(
                    "Nothing to change; it follows to {} once the gateway renumbers",
                    live.host_to()
                );
                progress.node(id, JobNodeState::Staged, detail).await;
                continue;
            }
            let result = async {
                let services = live
                    .part
                    .services
                    .iter()
                    .map(|(name, on)| (name.as_str(), *on));
                live.tool(&txn::stage(&self.txn, services)?).await?;
                for (package, file) in &live.part.files {
                    live.tool(&txn::put(&self.txn, package, file.clone())?)
                        .await?;
                }
                live.tool(&txn::check(&self.txn)).await
            }
            .await;
            if let Err(err) = result {
                let why = format!("It refused the configuration: {}", chain(&err));
                progress.node(id, JobNodeState::Failed, &why).await;
                self.not_applied(progress).await;
                return Err(failed(
                    JobErrorCode::NodeFailed,
                    format!("Nothing changed. {}: {why}", live.node.name),
                ));
            }
            let staged = staged(&live.part);
            progress.node(id, JobNodeState::Staged, staged).await;
        }
        Ok(format!("Staged and checked on {}", nodes(active.len())))
    }

    /// Applies every transaction in order, keeping the earlier timers alive; then the access
    /// points that move ask for a lease, and the gateway's ports bounce where it bridges.
    pub(crate) async fn apply(&mut self, progress: &mut Progress) -> Result<String, JobError> {
        if self.cutover() {
            return self.apply_at(progress).await;
        }
        let active = self.active();
        for &i in &active {
            let id = self.lives[i].node.id;
            if self.lives[i].follows() {
                progress
                    .node(
                        id,
                        JobNodeState::Applied,
                        "Follows once the gateway applied",
                    )
                    .await;
                continue;
            }
            let timeout = self.lives[i].part.timeout;
            let live = &self.lives[i].part.live;
            let result = if live.is_empty() {
                self.lives[i].tool(&txn::apply(&self.txn, timeout)).await
            } else {
                match txn::apply_live(&self.txn, timeout, live.iter().map(String::as_str)) {
                    Ok(command) => self.lives[i].tool(&command).await,
                    Err(err) => Err(err),
                }
            };
            match result {
                Ok(_) => {
                    self.lives[i].deadline = Some(Instant::now() + timeout);
                    let detail = format!(
                        "Applied; it rolls back by itself in {} s unless confirmed",
                        timeout.as_secs()
                    );
                    progress.node(id, JobNodeState::Applied, detail).await;
                }
                Err(uniwrt_node::Error::Txn { msg, .. }) => {
                    // The tool refused it, or rolled it back itself (an invalid firewall).
                    let why = format!("It could not apply: {msg}");
                    progress.node(id, JobNodeState::Failed, &why).await;
                    let name = self.lives[i].node.name.clone();
                    self.roll_back(progress).await;
                    return Err(failed(
                        JobErrorCode::RolledBack,
                        format!("Rolled back. {name}: {why}"),
                    ));
                }
                Err(err) => {
                    // The answer is lost, not necessarily the apply: verifying tells.
                    self.lives[i].deadline = Some(Instant::now() + timeout);
                    self.lives[i].close().await;
                    let detail = format!("The connection dropped as it applied: {}", chain(&err));
                    progress.node(id, JobNodeState::Applied, detail).await;
                }
            }
            self.keep_alive(i).await;
        }
        self.move_hosts(progress).await?;
        Ok(format!("Applied on {}", nodes(active.len())))
    }

    /// Extends the timers of the nodes before `i` that have less than half theirs left,
    /// logging in again at their candidates when the login dropped or the extend failed.
    async fn keep_alive(&mut self, i: usize) {
        for j in 0..i {
            if !self.lives[j].active {
                continue;
            }
            let (Some(deadline), timeout) = (self.lives[j].deadline, self.lives[j].part.timeout)
            else {
                continue;
            };
            if deadline.saturating_duration_since(Instant::now()) >= timeout / 2 {
                continue;
            }
            // Best effort: verifying extends it again over a new login.
            let command = txn::extend(&self.txn, timeout);
            let mut extended = self.lives[j].tool(&command).await.is_ok();
            if !extended {
                let candidates = self.lives[j].candidates();
                if self.lives[j].reconnect(self.shared, &candidates).await {
                    extended = self.lives[j].tool(&command).await.is_ok();
                }
            }
            if extended {
                self.lives[j].deadline = Some(Instant::now() + timeout);
            } else {
                warn!(
                    node = %self.lives[j].node.id,
                    "cannot extend the dead-man timer while applying the other nodes"
                );
            }
        }
    }

    /// Confirms every transaction in order, then the nodes that only follow an address change.
    /// A first confirm that fails rolls the rest back; a later one leaves the apply partial, and
    /// the rest still confirm. Only real confirmed transactions count: follows nodes are
    /// confirmed after them, and rolled-back nodes update their progress. A confirm whose
    /// outcome cannot be read is reported unknown, never as rolled back.
    #[expect(
        clippy::too_many_lines,
        reason = "the confirm outcome rules read in one place"
    )]
    pub(crate) async fn confirm(&mut self, progress: &mut Progress) -> Result<String, JobError> {
        let mut lost = Vec::new();
        let mut unknown = false;
        let active = self.active();
        for &i in &active {
            if self.lives[i].follows() {
                continue;
            }
            let id = self.lives[i].node.id;
            let name = self.lives[i].node.name.clone();
            self.lives[i].confirm_unknown = false;
            let confirm = txn::confirm(&self.txn);
            match self.lives[i].tool(&confirm).await {
                Ok(_) => self.mark_confirmed(i, progress).await,
                Err(err) => {
                    // The node may have recorded the confirmation and only failed to report
                    // or finish its journal. Confirmed is terminal there and must never be
                    // rolled back: log in again at its candidates if the connection dropped,
                    // then ask its status before treating the confirm as failed.
                    let candidates = self.lives[i].candidates();
                    self.lives[i].reconnect(self.shared, &candidates).await;
                    let status = self.lives[i].tool(&txn::status()).await;
                    if node_confirmed(&status, self.txn.as_str()) {
                        // Best effort: an idempotent confirm finishes the node's journal.
                        let _ = self.lives[i].tool(&confirm).await;
                        self.mark_confirmed(i, progress).await;
                        continue;
                    }
                    let rolled_back =
                        node_outcome(&status, self.txn.as_str()) == Some(txn::Outcome::RolledBack);
                    if !rolled_back {
                        // The outcome is not readable yet. Asking the node to roll back settles
                        // it: a confirmed transaction is terminal and refuses to roll back.
                        match self.roll_back_node(i).await {
                            Rollback::Confirmed => {
                                let _ = self.lives[i].tool(&confirm).await;
                                self.mark_confirmed(i, progress).await;
                                continue;
                            }
                            Rollback::Done => {}
                            Rollback::Unknown => {
                                unknown = true;
                                let why = format!(
                                    "Its confirmation is unknown: {}; check the node before \
                                     applying again",
                                    chain(&err)
                                );
                                progress.node(id, JobNodeState::Failed, &why).await;
                                self.lives[i].confirm_unknown = true;
                                lost.push(format!("{name}: {why}"));
                                if !active.iter().any(|&j| self.lives[j].confirmed) {
                                    self.roll_back(progress).await;
                                    return Err(failed(
                                        JobErrorCode::PartialApply,
                                        format!(
                                            "Partly applied: {name}'s confirmation is unknown and \
                                             it may hold the revision; the other nodes hold what \
                                             they had. Check it, then apply the revision or the \
                                             previous one"
                                        ),
                                    ));
                                }
                                continue;
                            }
                        }
                    }
                    let why = match &err {
                        uniwrt_node::Error::Txn { code: c, .. } if c == code::EXPIRED => {
                            "It rolled back by itself before the confirm".to_owned()
                        }
                        _ => format!("The confirm failed: {}", chain(&err)),
                    };
                    progress.node(id, JobNodeState::Failed, &why).await;
                    if !active.iter().any(|&j| self.lives[j].confirmed) {
                        self.roll_back(progress).await;
                        return Err(failed(
                            JobErrorCode::RolledBack,
                            format!("Rolled back. {name}: {why}"),
                        ));
                    }
                    lost.push(format!("{name}: {why}"));
                }
            }
        }
        if !lost.is_empty() {
            // A failed node rolls back by itself at its deadline, if it hasn't already; the
            // unconfirmed ones that have no transaction simply never applied.
            for &i in &active {
                let live = &self.lives[i];
                if live.confirmed || live.follows() || live.confirm_unknown {
                    continue;
                }
                let node_id = live.node.id;
                let outcome = self.roll_back_node(i).await;
                if outcome == Rollback::Confirmed {
                    self.mark_confirmed(i, progress).await;
                    continue;
                }
                if progress.node_state(node_id) == Some(JobNodeState::Failed) {
                    continue;
                }
                let live = &self.lives[i];
                let detail = if outcome == Rollback::Done {
                    "Rolled back after another node's confirm failed".to_owned()
                } else {
                    let left = live.deadline.map_or(Duration::ZERO, |deadline| {
                        deadline.saturating_duration_since(Instant::now())
                    });
                    format!(
                        "Unreachable: it rolls back by itself within {} s",
                        left.as_secs()
                    )
                };
                progress
                    .node(live.node.id, JobNodeState::RolledBack, detail)
                    .await;
            }
            // The gateway kept its new subnet: the access points that only follow it passed
            // verification at their new addresses too, so confirm and record them even though
            // another node was lost. If the gateway rolled back, they stay rolled back.
            let gateway_confirmed = self
                .lives
                .iter()
                .any(|live| live.active && live.node.role == NodeRole::Gateway && live.confirmed);
            if gateway_confirmed {
                self.confirm_followers(progress).await;
            }
            self.not_applied(progress).await;
            let message = if unknown {
                format!(
                    "Partly applied: at least one node's confirmation is unknown and it may hold \
                     the revision; the other unconfirmed nodes hold what they had. Check them, \
                     then apply the revision or the previous one. {}",
                    lost.join(". ")
                )
            } else {
                format!(
                    "Partly applied: the confirmed nodes hold the revision, the others what they \
                     had. Keep them, or apply the previous revision. {}",
                    lost.join(". ")
                )
            };
            return Err(failed(JobErrorCode::PartialApply, message));
        }
        // Every transaction confirmed: the nodes that only follow the gateway hold it too.
        self.confirm_followers(progress).await;
        Ok(format!("Confirmed on {}", nodes(active.len())))
    }

    /// Confirms the nodes in the current round that only follow the gateway's address change.
    async fn confirm_followers(&mut self, progress: &mut Progress) {
        let active = self.active();
        for &i in &active {
            let live = &mut self.lives[i];
            if !live.follows() || live.confirmed {
                continue;
            }
            live.confirmed = true;
            live.holds = Holds::Revision;
            live.held = live.part.held.clone();
            let detail = if live.host == live.node.host {
                format!("Stays at {}", live.host)
            } else {
                format!("Moved to {}", live.host)
            };
            progress
                .node(live.node.id, JobNodeState::Confirmed, detail)
                .await;
        }
    }

    /// Rolls back every applied node of the round, the gateway first, and marks the others not
    /// applied.
    pub(super) async fn roll_back(&mut self, progress: &mut Progress) {
        for i in self.active().into_iter().rev() {
            let live = &self.lives[i];
            if live.deadline.is_none() || live.confirmed || live.confirm_unknown {
                continue;
            }
            let outcome = self.roll_back_node(i).await;
            if outcome == Rollback::Confirmed {
                self.mark_confirmed(i, progress).await;
                continue;
            }
            let live = &self.lives[i];
            let detail = if outcome == Rollback::Done {
                "Rolled back".to_owned()
            } else {
                let left = live.deadline.map_or(Duration::ZERO, |deadline| {
                    deadline.saturating_duration_since(Instant::now())
                });
                format!(
                    "Unreachable: it rolls back by itself within {} s",
                    left.as_secs()
                )
            };
            progress
                .node(live.node.id, JobNodeState::RolledBack, detail)
                .await;
        }
        self.not_applied(progress).await;
    }

    /// Rolls node `i`'s transaction back and proves its outcome from the node's status (an
    /// old tool answers ok when asked to roll back a confirmed transaction, which is terminal).
    async fn roll_back_node(&mut self, i: usize) -> Rollback {
        let id = self.txn.as_str();
        let mut result = self.lives[i].tool(&txn::rollback(&self.txn)).await;
        if confirmed_error(&result) {
            return Rollback::Confirmed;
        }
        if result.is_err() {
            let candidates = self.lives[i].anywhere();
            if self.lives[i].reconnect(self.shared, &candidates).await {
                result = self.lives[i].tool(&txn::rollback(&self.txn)).await;
                if confirmed_error(&result) {
                    return Rollback::Confirmed;
                }
            }
        }
        let mut status = self.lives[i].tool(&txn::status()).await;
        if status.is_err() {
            let candidates = self.lives[i].anywhere();
            if self.lives[i].reconnect(self.shared, &candidates).await {
                status = self.lives[i].tool(&txn::status()).await;
            }
        }
        match node_outcome(&status, id) {
            Some(txn::Outcome::Confirmed) => Rollback::Confirmed,
            Some(txn::Outcome::RolledBack) => Rollback::Done,
            _ => match &result {
                Err(uniwrt_node::Error::Txn { code: c, .. }) if c == code::NOT_FOUND => {
                    Rollback::Done
                }
                _ => Rollback::Unknown,
            },
        }
    }

    /// Marks the nodes of the round that never applied.
    pub(crate) async fn not_applied(&self, progress: &mut Progress) {
        for live in self
            .lives
            .iter()
            .filter(|live| live.active && live.deadline.is_none() && !live.confirmed)
        {
            if progress.node_state(live.node.id) == Some(JobNodeState::Failed) {
                continue;
            }
            if live.follows() {
                // It has no transaction of its own: it only follows the gateway's address
                // change, so calling it "Not applied" would be untrue.
                progress
                    .node(
                        live.node.id,
                        JobNodeState::RolledBack,
                        "Follows the gateway; it has no transaction of its own",
                    )
                    .await;
            } else {
                progress
                    .node(live.node.id, JobNodeState::RolledBack, "Not applied")
                    .await;
            }
        }
    }

    pub(crate) async fn close(&mut self) {
        for live in &mut self.lives {
            live.close().await;
        }
    }

    /// Records that node `i`'s current transaction is confirmed.
    async fn mark_confirmed(&mut self, i: usize, progress: &mut Progress) {
        let live = &mut self.lives[i];
        live.confirmed = true;
        live.confirm_unknown = false;
        live.holds = if live.part.next.is_empty() {
            Holds::Revision
        } else {
            Holds::Part
        };
        live.held = live.part.held.clone();
        live.reading.confirmed(&live.part);
        progress
            .node(live.node.id, JobNodeState::Confirmed, "Confirmed")
            .await;
    }
}

/// Whether the node's status says transaction `id` is confirmed, even if its confirm command
/// failed to report the result or finish its journal.
fn node_confirmed(status: &uniwrt_node::Result<Option<txn::Status>>, id: &str) -> bool {
    node_outcome(status, id) == Some(txn::Outcome::Confirmed)
}

/// The explicit finished outcome of transaction `id` in a node's status, if it gives one.
fn node_outcome(
    status: &uniwrt_node::Result<Option<txn::Status>>,
    id: &str,
) -> Option<txn::Outcome> {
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
        && open.state == txn::OpenState::Confirmed
    {
        return Some(txn::Outcome::Confirmed);
    }
    None
}

/// Whether an attempted rollback settled the node's transaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Rollback {
    /// The node proved it restored what it had.
    Done,
    /// The transaction is terminal confirmed: it was not rolled back.
    Confirmed,
    /// The node could not be asked or did not say which outcome holds.
    Unknown,
}

fn confirmed_error(result: &uniwrt_node::Result<txn::Done>) -> bool {
    matches!(
        result,
        Err(uniwrt_node::Error::Txn { code: c, .. }) if c == code::CONFIRMED
    )
}

impl Live {
    /// Where it is going, in words.
    fn host_to(&self) -> String {
        self.part
            .address
            .map_or_else(|| self.node.host.clone(), |addr| addr.to_string())
    }
}

fn staged(part: &Part) -> String {
    let packages: Vec<&str> = part.files.iter().map(|(name, _)| name.as_str()).collect();
    let services: Vec<String> = part
        .services
        .iter()
        .map(|(name, on)| format!("{name} {}", if *on { "on" } else { "off" }))
        .collect();
    let mut what = Vec::new();
    if !packages.is_empty() {
        what.push(packages.join(", "));
    }
    if !services.is_empty() {
        what.push(services.join(", "));
    }
    let mut text = format!("Staged and checked: {}", what.join("; "));
    if let Some(bridge) = &part.bridge {
        let _ = write!(
            text,
            "; keeps {} beside {} until this controller comes from {}",
            bridge.old,
            bridge.new,
            bridge.new.trunc()
        );
    }
    if part.next.contains(&Round::Wan) {
        text.push_str("; the WAN's change goes last");
    }
    if part.next.contains(&Round::Backhaul) {
        text.push_str("; its cables to other nodes are probed next");
    }
    text
}

/// "1 node", "3 nodes".
pub(crate) fn nodes(n: usize) -> String {
    if n == 1 {
        "1 node".to_owned()
    } else {
        format!("{n} nodes")
    }
}
