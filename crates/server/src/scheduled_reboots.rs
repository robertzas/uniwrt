//! Scheduled restarts (features/network.md, Other services; D-138): every minute, the managed
//! nodes whose restart time (the site's, or their own) came within the last
//! [`REBOOT_WINDOW_MIN`] are restarted as one reboot job (D-137's: farthest first, the gateway
//! last), unless a scheduled restart still runs. A node offline or held by a job waits within its
//! window; one the window closes on unrestarted raises `scheduled_reboot_missed`, as does each
//! node a failed job left as it was. Each node is tried once per window: what was tried is kept
//! in memory, and after a controller restart an uptime shorter than the time since the window
//! opened counts as done, so nothing restarts twice. Nothing runs while the site's time zone
//! can't be read, or while the controller is down.

use std::{collections::BTreeMap, sync::Arc, time::Duration};

use tokio::sync::watch;
use tracing::{info, warn};
use uniwrt_api::HealthState;
use uniwrt_core::{Clock, JobId, NodeId, Timestamp};
use uniwrt_engine::Engine;
use uniwrt_jobs::Jobs;
use uniwrt_model::{
    events::{EventKind, NewEvent, RebootMissed},
    job::{JobNodeState, JobState},
    node::NodeMode,
    site::{
        schedules::{REBOOT_WINDOW_MIN, RebootTime},
        tz,
        wireless::Weekday,
    },
    status::{NodeState, StatusReason},
};
use uniwrt_store::{NodeRepo as _, RevisionRepo as _, Store};

use crate::{
    auto_update::{local_day_in, window_start_in},
    fleet::Fleet,
    fleet_link::FleetLink,
    supervisor::{self, Supervised},
};

/// How often it looks whether a node is due.
const LOOK_EVERY: Duration = Duration::from_mins(1);
/// A node tried this recently isn't tried again: longer than a window, so a daylight saving
/// change that repeats the hour doesn't restart it twice, and shorter than a day.
const TRIED_FOR_S: i64 = 20 * 3600;

/// The task, stopped with [`ScheduledReboots::stop`].
pub(crate) struct ScheduledReboots(Supervised);

struct Ctx {
    store: Store,
    jobs: Jobs,
    engine: Engine<FleetLink>,
    clock: Arc<dyn Clock>,
}

/// What the task remembers between looks.
#[derive(Debug, Default)]
struct Memory {
    /// When each node was last put in a job, or found restarted.
    tried: BTreeMap<NodeId, Timestamp>,
    /// The nodes due that couldn't go yet, and why.
    waiting: BTreeMap<NodeId, RebootMissed>,
    /// The scheduled restart running now.
    running: Option<JobId>,
}

/// One managed node with a restart time, as a look sees it.
#[derive(Debug, Clone)]
struct Seen {
    id: NodeId,
    time: RebootTime,
    online: bool,
    busy: bool,
    /// Its system facts' uptime, only when the last collection of that set succeeded.
    uptime_s: Option<u64>,
    /// When those system facts were collected; used to reject stale uptime evidence.
    facts_at: Option<Timestamp>,
}

/// What a look found.
#[derive(Debug, Default, PartialEq, Eq)]
struct Look {
    /// To restart now.
    due: Vec<NodeId>,
    /// Restarted since their window opened.
    done: Vec<NodeId>,
    /// Due, but not free yet.
    waiting: Vec<(NodeId, RebootMissed)>,
    /// Whose window closed while they waited.
    missed: Vec<(NodeId, RebootMissed)>,
}

impl ScheduledReboots {
    pub(crate) fn start(
        fleet: &Fleet,
        store: &Store,
        jobs: &Jobs,
        clock: &Arc<dyn Clock>,
        health: &HealthState,
    ) -> Self {
        let ctx = Arc::new(Ctx {
            store: store.clone(),
            jobs: jobs.clone(),
            engine: fleet.engine.clone(),
            clock: Arc::clone(clock),
        });
        // The task remembers what it tried this window in memory; restarting it after a panic
        // could repeat a restart, so report it unhealthy instead.
        let task_health = health.clone();
        let task = supervisor::spawn_observed("scheduled-reboots", health, false, move |stopped| {
            let ctx = Arc::clone(&ctx);
            let health = task_health.clone();
            async move { run(ctx, health, stopped).await }
        });
        Self(task)
    }

    pub(crate) async fn stop(self) {
        self.0.stop().await;
    }
}

async fn run(ctx: Arc<Ctx>, health: HealthState, mut stopped: watch::Receiver<bool>) {
    let mut memory = Memory::default();
    let mut look = tokio::time::interval(LOOK_EVERY);
    look.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut pulse = supervisor::pulse();
    loop {
        tokio::select! {
            _ = look.tick() => ctx.look(&mut memory).await,
            _ = pulse.tick() => health.beat("scheduled-reboots"),
            () = supervisor::wait_stopped(&mut stopped) => return,
        }
    }
}

impl Ctx {
    async fn look(&self, memory: &mut Memory) {
        let now = self.clock.now();
        self.follow(memory, now).await;
        let config = match self.store.head_revision().await {
            Ok(Some(head)) => head.config,
            Ok(None) => return,
            Err(err) => return warn!(%err, "scheduled restarts: cannot read the site"),
        };
        let Some(zone) = tz::posix(&config.site.timezone) else {
            return;
        };
        let nodes = match self.store.nodes().await {
            Ok(nodes) => nodes,
            Err(err) => return warn!(%err, "scheduled restarts: cannot read the nodes"),
        };
        let seen: Vec<Seen> = nodes
            .iter()
            .filter(|node| node.mode == NodeMode::Managed)
            .filter_map(|node| {
                let time = config.reboot_time(node.id)?.clone();
                let view = self.engine.node(node.id);
                let status = view.as_ref().map(|v| &v.status);
                let system_failed = status.is_some_and(|status| {
                    status.reasons.iter().any(|reason| {
                        matches!(
                            reason,
                            StatusReason::CollectFailed { set, .. } if set == "system"
                        )
                    })
                });
                let facts = view
                    .as_ref()
                    .and_then(|v| v.facts.as_ref())
                    .filter(|_| !system_failed);
                Some(Seen {
                    id: node.id,
                    time,
                    online: view
                        .as_ref()
                        .is_some_and(|v| v.status.state != NodeState::Offline),
                    busy: self.jobs.holds(node.id),
                    uptime_s: facts.map(|f| f.system.uptime_s),
                    facts_at: system_facts_at(facts.map(|facts| &**facts)),
                })
            })
            .collect();
        let found = decide(&seen, zone, now, memory);
        // A node no longer scheduled (or no longer managed) waits for nothing.
        memory
            .waiting
            .retain(|id, _| seen.iter().any(|node| node.id == *id));
        for id in found.done {
            memory.tried.insert(id, now);
            memory.waiting.remove(&id);
        }
        for (id, why) in found.missed {
            memory.waiting.remove(&id);
            self.missed(id, why, now);
        }
        memory.waiting.extend(found.waiting);
        if found.due.is_empty() {
            return;
        }
        if memory.running.is_some() {
            // One restart at a time: these wait for the one running.
            for &id in &found.due {
                memory.waiting.insert(id, RebootMissed::Busy);
            }
            return;
        }
        match self.jobs.reboot(&found.due, None).await {
            Ok(job) => {
                info!(job = %job.id, nodes = found.due.len(), "scheduled restarts: started");
                memory.running = Some(job.id);
                for id in found.due {
                    memory.tried.insert(id, now);
                    memory.waiting.remove(&id);
                }
            }
            Err(uniwrt_jobs::Error::Busy { target }) => {
                info!(%target, "scheduled restarts: waiting for the running job");
                for id in found.due {
                    memory.waiting.insert(id, RebootMissed::Busy);
                }
            }
            Err(err) => {
                warn!(%err, "scheduled restarts: cannot start");
                for id in found.due {
                    memory.tried.insert(id, now);
                    memory.waiting.remove(&id);
                    self.missed(id, RebootMissed::JobFailed, now);
                }
            }
        }
    }

    /// Once the running restart ends, notes the nodes it left as they were.
    async fn follow(&self, memory: &mut Memory, now: Timestamp) {
        let Some(id) = memory.running else { return };
        let job = match self.jobs.job(id).await {
            Ok(Some(job)) => job,
            Ok(None) => {
                memory.running = None;
                return;
            }
            Err(err) => return warn!(%err, "scheduled restarts: cannot read the job"),
        };
        if job.state == JobState::Running {
            return;
        }
        memory.running = None;
        for node in job
            .nodes
            .iter()
            .filter(|n| n.state != JobNodeState::Verified)
        {
            self.missed(node.node, RebootMissed::JobFailed, now);
        }
    }

    fn missed(&self, node: NodeId, why: RebootMissed, now: Timestamp) {
        warn!(%node, ?why, "scheduled restarts: missed");
        let what = EventKind::ScheduledRebootMissed { why };
        self.engine.note(NewEvent::new(now, what).node(node));
    }
}

/// Which of `nodes` to restart at `now`, which wait, and which missed their window, given
/// what `memory` holds. The zone's POSIX rule is evaluated at candidate instants, so skipped
/// and repeated daylight-saving hours do not lose or duplicate a window.
fn decide(nodes: &[Seen], zone: &str, now: Timestamp, memory: &Memory) -> Look {
    let mut look = Look::default();
    let now_s = now.as_unix_ms().div_euclid(1000);
    for node in nodes {
        let Some(since_s) = since_seconds(zone, now, &node.time) else {
            continue;
        };
        if since_s < 0 {
            continue;
        }
        let since_min = u32::try_from(since_s / 60).unwrap_or(u32::MAX);
        if since_min >= REBOOT_WINDOW_MIN {
            if let Some(&why) = memory.waiting.get(&node.id) {
                look.missed.push((node.id, why));
            }
            continue;
        }
        let tried = memory
            .tried
            .get(&node.id)
            .is_some_and(|at| now_s - at.as_unix_ms().div_euclid(1000) < TRIED_FOR_S);
        if tried {
            continue;
        }
        let window_open_ms = now
            .as_unix_ms()
            .saturating_sub(since_s.saturating_mul(1_000));
        let restarted = node.online
            && node.uptime_s.is_some_and(|uptime| {
                uptime > 0
                    && node.facts_at.is_some_and(|at| {
                        let at_ms = at.as_unix_ms();
                        at_ms <= now.as_unix_ms()
                            && at_ms >= window_open_ms
                            && i128::from(uptime) * 1_000 <= i128::from(at_ms - window_open_ms)
                    })
            });
        if restarted {
            look.done.push(node.id);
        } else if !node.online {
            look.waiting.push((node.id, RebootMissed::Offline));
        } else if node.busy {
            look.waiting.push((node.id, RebootMissed::Busy));
        } else {
            look.due.push(node.id);
        }
    }
    look
}

/// When the `system` facts (the uptime evidence) were collected: a partial refresh of another
/// set updates `NodeFacts::collected_at` but leaves this timestamp alone. Stored facts from
/// before the field existed keep it `None`: their whole-snapshot time may come from a later
/// partial refresh, so it cannot safely date the uptime; `decide` then treats them as not
/// proving a restart inside the window.
fn system_facts_at(facts: Option<&uniwrt_model::facts::NodeFacts>) -> Option<Timestamp> {
    facts.and_then(|facts| facts.system.collected_at)
}

/// Seconds since the most recent scheduled occurrence of `time` at or before `now`, in `zone`;
/// `None` when no day matches. The most recent occurrence is at most a week back.
fn since_seconds(zone: &str, now: Timestamp, time: &RebootTime) -> Option<i64> {
    if time.days.is_empty() {
        return None;
    }
    let now_ms = now.as_unix_ms();
    let today = local_day_in(zone, now);
    for back in 0..=7_i64 {
        let day = today - back;
        let weekday = Weekday::from_monday(u8::try_from((day + 3).rem_euclid(7)).ok()?);
        if !time.days.contains(&weekday) {
            continue;
        }
        let open_ms = window_start_in(zone, day, time.at).as_unix_ms();
        if now_ms >= open_ms {
            return Some((now_ms - open_ms).div_euclid(1_000));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const SUNDAY_4AM: u16 = 4 * 60;
    const UTC: &str = crate::auto_update::UTC_ZONE;
    /// 2026-11-15 (a Sunday) at `h:m` UTC.
    fn sunday_at(h: u8, m: u8) -> Timestamp {
        Timestamp::parse_utc(&format!("2026-11-15T{h:02}:{m:02}:00Z")).unwrap()
    }

    fn seen_at(id: i64, now: Timestamp) -> Seen {
        Seen {
            id: NodeId::new(id),
            time: RebootTime {
                days: vec![Weekday::Sun],
                at: SUNDAY_4AM,
            },
            online: true,
            busy: false,
            uptime_s: Some(86_400),
            facts_at: Some(now),
        }
    }

    fn seen(id: i64) -> Seen {
        seen_at(id, sunday_at(4, 10))
    }

    #[test]
    fn nodes_are_due_within_their_window_once() {
        let mut memory = Memory::default();
        let before = sunday_at(3, 59);
        let at = sunday_at(4, 10);
        let nodes = [seen_at(1, at), seen_at(2, at)];
        let look = decide(&nodes, UTC, before, &memory);
        assert_eq!(look.due, Vec::<NodeId>::new());
        let look = decide(&nodes, UTC, at, &memory);
        assert_eq!(look.due, [NodeId::new(1), NodeId::new(2)]);

        memory.tried.insert(NodeId::new(1), at);
        let later = sunday_at(4, 20);
        let again = decide(&nodes, UTC, later, &memory);
        assert_eq!(again.due, [NodeId::new(2)]);
        // A week on, it is due again.
        let week = Timestamp::parse_utc("2026-11-22T04:00:00Z").unwrap();
        let next_nodes = [seen_at(1, week), seen_at(2, week)];
        let next = decide(&next_nodes, UTC, week, &memory);
        assert_eq!(next.due, [NodeId::new(1), NodeId::new(2)]);
    }

    #[test]
    fn a_node_up_for_less_than_the_window_restarted_already() {
        // 10 minutes into the window: one up for 5 minutes restarted in it, one up for 11
        // didn't.
        let now = sunday_at(4, 10);
        let nodes = [
            Seen {
                uptime_s: Some(300),
                ..seen_at(1, now)
            },
            Seen {
                uptime_s: Some(660),
                ..seen_at(2, now)
            },
        ];
        let look = decide(&nodes, UTC, now, &Memory::default());
        assert_eq!(look.done, [NodeId::new(1)]);
        assert_eq!(look.due, [NodeId::new(2)]);
    }

    #[test]
    fn stale_zero_or_failed_uptime_facts_do_not_count_as_restarted() {
        // Ten minutes into the window: a node booted five minutes ago is done, but stale facts
        // collected before the window opened, a zero uptime, or a missing (failed) collection
        // are not trusted.
        let now = sunday_at(4, 10);
        let window_open = sunday_at(4, 0);
        let nodes = [
            Seen {
                uptime_s: Some(300),
                facts_at: Some(window_open.saturating_sub(Duration::from_secs(1))),
                ..seen_at(1, now)
            },
            Seen {
                uptime_s: Some(0),
                facts_at: Some(now),
                ..seen_at(2, now)
            },
            Seen {
                uptime_s: None,
                facts_at: None,
                ..seen_at(3, now)
            },
            Seen {
                uptime_s: Some(300),
                facts_at: Some(now),
                ..seen_at(4, now)
            },
            Seen {
                online: false,
                uptime_s: Some(60),
                facts_at: Some(now),
                ..seen_at(5, now)
            },
        ];
        let look = decide(&nodes, UTC, now, &Memory::default());
        assert_eq!(look.done, [NodeId::new(4)]);
        assert_eq!(look.waiting, [(NodeId::new(5), RebootMissed::Offline)]);
        assert_eq!(look.due, [NodeId::new(1), NodeId::new(2), NodeId::new(3)]);
    }

    #[test]
    fn offline_and_busy_nodes_wait_and_miss_when_the_window_closes() {
        let nodes = [
            Seen {
                online: false,
                ..seen(1)
            },
            Seen {
                busy: true,
                ..seen(2)
            },
            seen(3),
        ];
        let mut memory = Memory::default();
        let now = sunday_at(4, 0);
        let look = decide(&nodes, UTC, now, &memory);
        assert_eq!(
            look.waiting,
            [
                (NodeId::new(1), RebootMissed::Offline),
                (NodeId::new(2), RebootMissed::Busy)
            ]
        );
        assert_eq!(look.due, [NodeId::new(3)]);
        memory.waiting.extend(look.waiting);
        memory.tried.insert(NodeId::new(3), now);

        let closed = decide(&nodes, UTC, sunday_at(5, 0), &memory);
        assert_eq!(
            closed.missed,
            [
                (NodeId::new(1), RebootMissed::Offline),
                (NodeId::new(2), RebootMissed::Busy)
            ]
        );
        assert!(closed.due.is_empty() && closed.waiting.is_empty());
    }

    #[test]
    fn schedule_provenance_uses_the_system_sets_own_collection_time() {
        let facts = uniwrt_model::facts::NodeFacts {
            collected_at: sunday_at(4, 5),
            system: uniwrt_model::facts::SystemFacts {
                collected_at: Some(sunday_at(3, 59)),
                ..Default::default()
            },
            ..Default::default()
        };
        assert_eq!(system_facts_at(Some(&facts)), Some(sunday_at(3, 59)));
        assert_eq!(system_facts_at(None), None);
        // A refresh inside the window does not make the pre-window system facts count.
        let node = Seen {
            id: NodeId::new(1),
            time: RebootTime {
                days: vec![Weekday::Sun],
                at: SUNDAY_4AM,
            },
            online: true,
            busy: false,
            uptime_s: Some(60),
            facts_at: system_facts_at(Some(&facts)),
        };
        let look = decide(&[node], UTC, sunday_at(4, 5), &Memory::default());
        assert_eq!(look.due, [NodeId::new(1)]);
        assert_eq!(look.done, Vec::<NodeId>::new());
    }

    #[test]
    fn legacy_facts_without_a_system_timestamp_are_not_trusted_even_if_top_level_is_fresh() {
        let legacy = |at: Timestamp| uniwrt_model::facts::NodeFacts {
            collected_at: at,
            system: uniwrt_model::facts::SystemFacts {
                uptime_s: 60,
                collected_at: None,
                ..Default::default()
            },
            ..Default::default()
        };
        let at = sunday_at(4, 5);
        // A pre-round-3 snapshot's top-level collected_at may have been refreshed by a partial
        // collect after the system facts were read: it cannot make stale uptime look fresh.
        let fresh = legacy(at);
        assert_eq!(system_facts_at(Some(&fresh)), None);
        let node = Seen {
            id: NodeId::new(1),
            time: RebootTime {
                days: vec![Weekday::Sun],
                at: SUNDAY_4AM,
            },
            online: true,
            busy: false,
            uptime_s: Some(60),
            facts_at: system_facts_at(Some(&fresh)),
        };
        let look = decide(std::slice::from_ref(&node), UTC, at, &Memory::default());
        assert_eq!(look.due, [NodeId::new(1)]);
        assert_eq!(look.done, Vec::<NodeId>::new());

        // Even top-level before the window never counts as proof of a restart in it.
        let before = legacy(sunday_at(3, 59));
        let node = Seen {
            facts_at: system_facts_at(Some(&before)),
            ..node
        };
        let look = decide(&[node], UTC, at, &Memory::default());
        assert_eq!(look.due, [NodeId::new(1)]);
        assert_eq!(look.done, Vec::<NodeId>::new());
    }

    #[test]
    fn daylight_saving_does_not_lose_a_spring_forward_window() {
        // Europe/Berlin, 2026-03-29: 02:00 jumps to 03:00. A 02:30 Sunday restart opens at the
        // transition (01:00 UTC = 03:00 CEST); at 01:50 UTC it is 50 minutes in, still due.
        // Sampling one offset at `now` would have counted 80 minutes and missed it.
        let berlin = "CET-1CEST,M3.5.0,M10.5.0/3";
        let node = Seen {
            time: RebootTime {
                days: vec![Weekday::Sun],
                at: 2 * 60 + 30,
            },
            ..seen(1)
        };
        let now = Timestamp::parse_utc("2026-03-29T01:50:00Z").unwrap();
        let look = decide(&[node], berlin, now, &Memory::default());
        assert_eq!(look.due, [NodeId::new(1)]);
    }

    #[test]
    fn a_reboot_schedule_can_be_matched_by_weekday() {
        let sunday_4am = RebootTime {
            days: vec![Weekday::Sun],
            at: SUNDAY_4AM,
        };
        assert_eq!(since_seconds(UTC, sunday_at(4, 10), &sunday_4am), Some(600));
        assert_eq!(
            since_seconds(UTC, sunday_at(3, 0), &sunday_4am),
            Some(6 * 86_400 + 23 * 3600)
        );
        assert_eq!(
            since_seconds(
                UTC,
                sunday_at(4, 0),
                &RebootTime {
                    days: Vec::new(),
                    at: 0,
                }
            ),
            None
        );
    }
}
