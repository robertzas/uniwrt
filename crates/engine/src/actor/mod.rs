//! [`NodeActor`]: one task per node. It follows the node's link (its state and the agent's
//! pushes), keeps the node's live facts and status, asks the agent for telemetry on the node's
//! plan, and announces what changes on the bus.
//!
//! After each hello it asks the agent again for what pushes ended with the agent before:
//! topics, then a collect of every set, then the ticks of its plan and, while someone follows
//! the log, the log. An agent without an event loop is polled instead ([`Poller`]), and so is
//! one that refused the ticks. Telemetry that stays away for three of its fastest intervals
//! makes the node degraded and asks the agent for its pushes again.

mod jobs;
mod telemetry;
#[cfg(test)]
mod tests;

use std::{collections::BTreeSet, sync::Arc};

use tokio::{
    sync::{broadcast, watch},
    time::{Duration, Instant, sleep_until},
};
use tracing::{info, warn};
use uniwrt_core::NodeId;
use uniwrt_model::{facts::NodeFacts, log::LogEntry};
use uniwrt_node::{
    AgentEvent, AgentState, Error, Hello, LinkState, NodeLink,
    proto::{
        AgentCaps,
        ops::{LogFollow, LogMode, Set, Topic, code},
    },
};

use self::jobs::{Done, Job, Jobs, Kind, Outcome};
use crate::{
    bus::Event,
    engine::Context,
    interest::Interests,
    schedule::{Plan, Poller, stagger},
    status::{self, Health, Tracker},
};

/// How long after a failed `log_follow` it is tried again.
const LOG_RETRY: Duration = Duration::from_secs(30);
/// How long after a follow ended on the node it starts again.
const LOG_RESTART: Duration = Duration::from_secs(5);
/// The first wait after a transient `set_interval` failure; it doubles up to the maximum.
const SCHEDULE_RETRY_MIN: Duration = Duration::from_secs(5);
const SCHEDULE_RETRY_MAX: Duration = Duration::from_mins(5);

pub(crate) struct NodeActor<L> {
    node: NodeId,
    link: Arc<L>,
    ctx: Arc<Context>,
    link_state: LinkState,
    states: watch::Receiver<LinkState>,
    pushes: Option<broadcast::Receiver<AgentEvent>>,
    interests: watch::Receiver<Interests>,
    /// Counts the agents seen, so a job's outcome is matched to the agent it was sent to.
    generation: u64,
    session: Option<Session>,
    jobs: Jobs,
    facts: Option<Arc<NodeFacts>>,
    health: Health,
    status: Tracker,
    /// The last [`Interests::recollect`] acted on.
    recollected: u64,
    /// Sets that pushed events touched, collected again at `refresh_at`.
    refresh: BTreeSet<Set>,
    refresh_at: Option<Instant>,
    /// When the stale timer last started: the agent's start, the latest telemetry, or the
    /// latest time it ran out.
    stale_from: Instant,
    logs: Logs,
    /// When event-triggered sets were last collected, for [`EngineConfig::refresh_min_interval`](crate::EngineConfig::refresh_min_interval).
    last_refresh: Option<Instant>,
    /// A kick usteer named no client of, until the disconnect that follows names it.
    kick: Option<telemetry::Kick>,
}

/// The running agent.
struct Session {
    /// The hello that started this session: another one is another agent.
    hello: Hello,
    /// When the link came up for this session: a coalesced reconnect with the same hello is
    /// still a new session.
    since: uniwrt_core::Timestamp,
    caps: AgentCaps,
    focused: bool,
    plan: Plan,
    /// The plan the agent ticks on, once it said so.
    scheduled: Option<Plan>,
    /// Polls the plan when the agent does not tick.
    poller: Option<Poller>,
    /// When the first schedule is sent, delayed by this node's phase.
    schedule_at: Option<Instant>,
    /// When a transient `set_interval` failure may be retried, and the wait after it.
    schedule_retry_at: Option<Instant>,
    schedule_backoff: Duration,
    /// The first schedule was sent (so the stagger phase no longer applies).
    phased: bool,
}

#[derive(Default)]
struct Logs {
    /// The agent follows the log, by its last answer.
    following: bool,
    retry_at: Option<Instant>,
    /// The last entry announced.
    last: Option<LogEntry>,
    /// The next batch may start with entries up to this one, announced before the follow
    /// started again: they are skipped.
    resume: Option<LogEntry>,
}

impl<L: NodeLink> NodeActor<L> {
    pub(crate) fn new(
        ctx: Arc<Context>,
        node: NodeId,
        link: Arc<L>,
        interests: watch::Receiver<Interests>,
    ) -> Self {
        let states = link.state();
        let link_state = states.borrow().clone();
        let recollected = interests.borrow().recollect;
        Self {
            node,
            pushes: Some(link.events()),
            facts: ctx.live.get(node).and_then(|view| view.facts),
            link_state,
            states,
            link,
            ctx,
            interests,
            generation: 0,
            session: None,
            jobs: Jobs::default(),
            health: Health::default(),
            status: Tracker::default(),
            recollected,
            refresh: BTreeSet::new(),
            refresh_at: None,
            stale_from: Instant::now(),
            logs: Logs::default(),
            last_refresh: None,
            kick: None,
        }
    }

    /// Runs until the link is gone.
    pub(crate) async fn run(mut self) {
        let mut interests_open = true;
        self.on_link_state();
        loop {
            self.reconcile();
            self.jobs
                .start(&self.link, self.generation, self.ctx.config.request_timeout);
            self.publish_status();
            let wake = self.next_wake();
            tokio::select! {
                changed = self.states.changed() => match changed {
                    Ok(()) => self.on_link_state(),
                    Err(_) => return,
                },
                push = recv(&mut self.pushes) => self.on_push(push),
                changed = self.interests.changed(), if interests_open => match changed {
                    Ok(()) => self.on_interests(),
                    Err(_) => interests_open = false,
                },
                outcome = self.jobs.next() => self.on_outcome(outcome),
                () = sleep_until(wake.unwrap_or_else(Instant::now)), if wake.is_some() => {
                    self.on_timer();
                }
            }
        }
    }

    fn on_link_state(&mut self) {
        self.link_state = self.states.borrow_and_update().clone();
        let session = match &self.link_state {
            LinkState::Up {
                since,
                agent: AgentState::Running(hello),
            } => Some((*since, hello.clone())),
            _ => None,
        };
        let same = match (&session, &self.session) {
            (Some((since, hello)), Some(current)) => {
                *since == current.since && *hello == current.hello
            }
            _ => false,
        };
        match (session, self.session.is_some(), same) {
            (Some((since, hello)), false, _) => self.start_session(since, &hello),
            (Some((since, hello)), true, false) => {
                self.end_session();
                self.start_session(since, &hello);
            }
            (None, true, _) => self.end_session(),
            _ => {}
        }
    }

    /// Discards pushes queued for a session that is no longer current.
    fn drop_pending_pushes(&mut self) {
        let closed = if let Some(pushes) = &mut self.pushes {
            loop {
                match pushes.try_recv() {
                    Ok(_) | Err(broadcast::error::TryRecvError::Lagged(_)) => {}
                    Err(broadcast::error::TryRecvError::Empty) => break false,
                    Err(broadcast::error::TryRecvError::Closed) => break true,
                }
            }
        } else {
            false
        };
        if closed {
            self.pushes = None;
        }
    }

    fn start_session(&mut self, since: uniwrt_core::Timestamp, hello: &Hello) {
        self.generation += 1;
        self.jobs.clear();
        self.health.reset();
        self.drop_pending_pushes();
        let caps = hello.caps.clone();
        let focused = self.interests.borrow().focus > 0;
        let plan = self.ctx.config.intervals.plan(focused, &caps);
        let now = Instant::now();
        let phase = plan
            .fastest()
            .map_or(Duration::ZERO, |fastest| stagger(self.node, fastest));
        let poller = if caps.events {
            let topics: Vec<_> = Topic::ALL
                .into_iter()
                .filter(|&topic| caps.has_topic(topic))
                .collect();
            if !topics.is_empty() {
                self.jobs.push(Job::Subscribe(topics));
            }
            None
        } else {
            Some(Poller::new_phased(&plan, now, phase))
        };
        let sets: Vec<_> = Set::ALL
            .into_iter()
            .filter(|&set| caps.has_set(set))
            .collect();
        if !sets.is_empty() {
            self.jobs.push(Job::Collect(sets));
        }
        info!(
            release = hello.release.as_deref().unwrap_or("unknown"),
            events = caps.events,
            "the agent runs"
        );
        self.stale_from = now;
        self.last_refresh = None;
        self.logs.following = false;
        self.logs.retry_at = None;
        self.session = Some(Session {
            hello: hello.clone(),
            since,
            caps,
            focused,
            plan,
            scheduled: None,
            poller,
            schedule_at: None,
            schedule_retry_at: None,
            schedule_backoff: SCHEDULE_RETRY_MIN,
            phased: false,
        });
    }

    fn end_session(&mut self) {
        self.session = None;
        self.jobs.clear();
        self.refresh.clear();
        self.refresh_at = None;
        self.last_refresh = None;
        self.kick = None;
        self.drop_pending_pushes();
        self.logs.following = false;
        self.logs.retry_at = None;
    }

    fn on_interests(&mut self) {
        let interests = *self.interests.borrow_and_update();
        let focused = interests.focus > 0;
        let recollect = interests.recollect != self.recollected;
        self.recollected = interests.recollect;
        let Some(session) = &mut self.session else {
            return;
        };
        if recollect {
            let sets: Vec<_> = Set::ALL
                .into_iter()
                .filter(|&set| session.caps.has_set(set))
                .collect();
            if !sets.is_empty() {
                self.jobs.push(Job::Collect(sets));
            }
        }
        if focused != session.focused {
            session.focused = focused;
            session.plan = self.ctx.config.intervals.plan(focused, &session.caps);
            if !session.phased {
                session.schedule_at = None;
            }
            if let Some(poller) = &mut session.poller {
                poller.replan(&session.plan, Instant::now());
            }
        }
    }

    /// Queues what the agent should be told: the current plan, and following the log or not.
    fn reconcile(&mut self) {
        let now = Instant::now();
        let Some(session) = &mut self.session else {
            return;
        };
        if session.poller.is_none()
            && session.scheduled.as_ref() != Some(&session.plan)
            && !self.jobs.pending(Kind::Schedule)
            && session.schedule_retry_at.is_none_or(|at| at <= now)
        {
            let send = if session.phased {
                true
            } else {
                let phase = session
                    .plan
                    .fastest()
                    .map_or(Duration::ZERO, |fastest| stagger(self.node, fastest));
                let at = if let Some(at) = session.schedule_at {
                    at
                } else {
                    let at = now + phase;
                    session.schedule_at = Some(at);
                    at
                };
                if at <= now {
                    session.schedule_at = None;
                    session.phased = true;
                    true
                } else {
                    false
                }
            };
            if send {
                session.schedule_retry_at = None;
                self.jobs.push(Job::Schedule(session.plan.clone()));
            }
        }
        let wanted = session.caps.events && self.interests.borrow().logs > 0;
        if wanted != self.logs.following
            && self.logs.retry_at.is_none()
            && !self.jobs.pending(Kind::Logs)
            && (session.poller.is_some() || session.phased)
        {
            let follow = if wanted {
                self.logs.resume.clone_from(&self.logs.last);
                LogFollow {
                    backfill: self.ctx.config.log_backfill.min(LogFollow::MAX_BACKFILL),
                    ..LogFollow::new(self.ctx.config.log_mode)
                }
            } else {
                LogFollow::new(LogMode::Off)
            };
            self.jobs.push(Job::Logs(follow));
        }
    }

    fn on_outcome(&mut self, Outcome { generation, done }: Outcome) {
        let current = generation == self.generation && self.session.is_some();
        if let Done::Collected(Ok(collected)) = &done {
            // Facts are facts, whichever agent collected them.
            self.apply(collected);
        }
        if !current {
            return;
        }
        let now = Instant::now();
        let node = self.node;
        let (op, result) = match done {
            Done::Subscribed(result) => ("subscribe", result),
            Done::Collected(result) => ("collect", result.map(drop)),
            Done::Scheduled { plan, result } => {
                if let Some(session) = &mut self.session {
                    match &result {
                        Ok(()) => {
                            session.scheduled = Some(plan);
                            session.schedule_at = None;
                            session.schedule_retry_at = None;
                            session.schedule_backoff = SCHEDULE_RETRY_MIN;
                            session.phased = true;
                        }
                        Err(err) if ticks_unsupported(err) => {
                            if session.poller.is_none() {
                                warn!("the agent does not tick; polling it instead");
                                let phase = session
                                    .plan
                                    .fastest()
                                    .map_or(Duration::ZERO, |fastest| stagger(node, fastest));
                                session.poller =
                                    Some(Poller::new_phased(&session.plan, now, phase));
                            }
                            session.schedule_at = None;
                            session.schedule_retry_at = None;
                        }
                        Err(_) => {
                            if session.poller.is_none() {
                                let wait = session.schedule_backoff;
                                session.schedule_retry_at = Some(now + wait);
                                session.schedule_backoff = (wait * 2).min(SCHEDULE_RETRY_MAX);
                                warn!(?wait, "set_interval failed; the agent is asked again later");
                            }
                        }
                    }
                }
                ("set_interval", result)
            }
            Done::Logs { mode, result } => {
                if result.is_ok() {
                    self.logs.following = mode != LogMode::Off;
                } else {
                    self.logs.retry_at = Some(now + LOG_RETRY);
                }
                ("log_follow", result)
            }
        };
        match result {
            Ok(()) => {
                self.health.requests.remove(op);
            }
            // The link's state says why.
            Err(Error::Disconnected { .. } | Error::AgentUnavailable { .. }) => {}
            Err(err) => {
                warn!(op, %err, "a request to the agent failed");
                self.health.requests.insert(op, err.to_string());
            }
        }
    }

    fn on_timer(&mut self) {
        let now = Instant::now();
        if self.refresh_at.is_some_and(|at| at <= now) {
            self.refresh_at = None;
            self.last_refresh = Some(now);
            let sets = std::mem::take(&mut self.refresh);
            self.jobs.push(Job::Collect(sets.into_iter().collect()));
        }
        if self.logs.retry_at.is_some_and(|at| at <= now) {
            self.logs.retry_at = None;
        }
        let Some(session) = &mut self.session else {
            return;
        };
        if let Some(poller) = &mut session.poller
            && poller.next_due().is_some_and(|due| due <= now)
        {
            let due = poller.take_due(now);
            self.jobs.push(Job::Collect(due));
        }
        if let Some(after) = session.plan.stale_after()
            && self.stale_from + after <= now
        {
            self.stale_from = now;
            if !self.health.stale {
                warn!(
                    ?after,
                    "no telemetry arrived; asking the agent for it again"
                );
            }
            self.health.stale = true;
            // The agent may have restarted unseen: its pushes ended with it, whether the
            // engine polls it or the agent ticks. Subscribe again and schedule anew.
            session.scheduled = None;
            session.schedule_at = None;
            session.schedule_retry_at = None;
            let topics: Vec<_> = Topic::ALL
                .into_iter()
                .filter(|&topic| session.caps.has_topic(topic))
                .collect();
            if !topics.is_empty() {
                self.jobs.push(Job::Subscribe(topics));
            }
            self.logs.following = false;
        }
    }

    fn next_wake(&self) -> Option<Instant> {
        let session = self.session.as_ref();
        let stale = session
            .and_then(|session| session.plan.stale_after())
            .map(|after| self.stale_from + after);
        let poll = session
            .and_then(|session| session.poller.as_ref())
            .and_then(Poller::next_due);
        let schedule = session.and_then(|session| {
            if session.poller.is_some() {
                None
            } else if session.schedule_retry_at.is_some() {
                session.schedule_retry_at
            } else if !session.phased {
                session.schedule_at
            } else {
                None
            }
        });
        [self.refresh_at, self.logs.retry_at, stale, poll, schedule]
            .into_iter()
            .flatten()
            .min()
    }

    fn publish_status(&mut self) {
        let now = self.ctx.clock.now();
        let derived = status::derive(&self.link_state, &self.health);
        let Some(status) = self.status.update(now, derived) else {
            return;
        };
        info!(state = ?status.state, reasons = ?status.reasons, "node status");
        self.ctx
            .live
            .update(self.node, |view| view.status = status.clone());
        self.ctx.publish(Event::Status {
            node: self.node,
            status,
        });
    }
}

/// The next push; pending forever once the link's sender is gone.
async fn recv(
    pushes: &mut Option<broadcast::Receiver<AgentEvent>>,
) -> Result<AgentEvent, broadcast::error::RecvError> {
    match pushes {
        Some(pushes) => pushes.recv().await,
        None => std::future::pending().await,
    }
}

/// Whether the agent refused ticks because it cannot schedule them (polling is then the way),
/// rather than a transient failure that may pass.
fn ticks_unsupported(err: &Error) -> bool {
    matches!(
        err,
        Error::Remote { code, .. }
            if code == code::UNSUPPORTED || code == code::BAD_REQUEST
    )
}
