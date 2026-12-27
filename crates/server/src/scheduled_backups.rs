//! Weekly node backups (features/lifecycle.md, Backups; D-126): in the nightly window (03:00
//! site time for half an hour, before the RF optimizer's and the rollouts'), Sundays back up every
//! online node, and the other nights the online nodes whose newest backup is over [`LATE_S`]
//! old (offline or busy on Sunday), as one backup job a night. A backup of unchanged files only
//! marks the newest seen (D-126), so most weeks store nothing new. While offline due nodes or a
//! transient job error keep a night open, it retries within the window; if the window closes with
//! due work undone, it notes `scheduled_backup_missed` once.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
    time::Duration,
};

use tokio::sync::watch;
use tracing::{info, warn};
use uniwrt_api::HealthState;
use uniwrt_core::{Clock, NodeId, Timestamp};
use uniwrt_engine::Engine;
use uniwrt_jobs::Jobs;
use uniwrt_model::{
    events::{EventKind, NewEvent},
    inventory::BackupReason,
    status::NodeState,
};
use uniwrt_store::{BackupRepo as _, NodeRepo as _, Store};

use crate::{
    auto_update::{daily_window_in, site_posix},
    fleet::Fleet,
    fleet_link::FleetLink,
    supervisor::{self, Supervised},
};

/// How often it looks whether the window is open.
const LOOK_EVERY: Duration = Duration::from_mins(10);
/// The window: 03:00 local, for 30 minutes.
const AT_MIN: u16 = 3 * 60;
const WINDOW_MIN: u16 = 30;
/// A node whose newest backup is older than this is backed up on any night.
const LATE_S: i64 = uniwrt_model::inventory::BACKUP_EVERY_S + 86_400;

/// The task, stopped with [`ScheduledBackups::stop`].
pub(crate) struct ScheduledBackups(Supervised);

struct Ctx {
    store: Store,
    jobs: Jobs,
    engine: Engine<FleetLink>,
    clock: Arc<dyn Clock>,
}

/// How one attempt to start the night's backup job ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Started {
    Ok,
    Busy,
    Failed,
}

/// What the scheduler reads and does, so tests can script it.
trait Backends: Sync {
    fn now(&self) -> Timestamp;
    async fn zone(&self) -> &'static str;
    async fn nodes(&self) -> Result<Vec<NodeId>, String>;
    async fn seen(&self) -> Result<BTreeMap<NodeId, Timestamp>, String>;
    fn online(&self, node: NodeId) -> bool;
    async fn back_up(&self, due: Vec<NodeId>) -> Started;
    fn note(&self, kind: EventKind);
}

#[derive(Debug, Default)]
struct State {
    /// The night being worked on.
    night: Option<i64>,
    /// Nodes a backup job has taken this night.
    started: BTreeSet<NodeId>,
    /// Due work still outstanding in the open window, emitted as an event only once it closes.
    pending: Option<Pending>,
}

#[derive(Debug)]
struct Pending {
    night: i64,
    offline: BTreeSet<NodeId>,
    failed: bool,
}

impl ScheduledBackups {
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
        let task_health = health.clone();
        let task = supervisor::spawn_observed("scheduled-backups", health, true, move |stopped| {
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
    let mut state = State::default();
    let mut ticker = tokio::time::interval(LOOK_EVERY);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut pulse = supervisor::pulse();
    loop {
        tokio::select! {
            _ = ticker.tick() => look(&mut state, &*ctx).await,
            _ = pulse.tick() => health.beat("scheduled-backups"),
            () = supervisor::wait_stopped(&mut stopped) => return,
        }
    }
}

impl Backends for Ctx {
    fn now(&self) -> Timestamp {
        self.clock.now()
    }

    async fn zone(&self) -> &'static str {
        site_posix(&self.store).await
    }

    async fn nodes(&self) -> Result<Vec<NodeId>, String> {
        self.store
            .nodes()
            .await
            .map(|nodes| nodes.into_iter().map(|node| node.id).collect())
            .map_err(|err| err.to_string())
    }

    async fn seen(&self) -> Result<BTreeMap<NodeId, Timestamp>, String> {
        self.store
            .backups_seen()
            .await
            .map_err(|err| err.to_string())
    }

    fn online(&self, node: NodeId) -> bool {
        self.engine
            .node(node)
            .is_some_and(|view| view.status.state != NodeState::Offline)
    }

    async fn back_up(&self, due: Vec<NodeId>) -> Started {
        match self.jobs.back_up(&due, BackupReason::Scheduled, None).await {
            Ok(job) => {
                info!(job = %job.id, nodes = due.len(), "scheduled backups: started");
                Started::Ok
            }
            Err(uniwrt_jobs::Error::Busy { target }) => {
                info!(%target, "scheduled backups: waiting for the running job");
                Started::Busy
            }
            Err(err) => {
                warn!(%err, "scheduled backups: cannot start");
                Started::Failed
            }
        }
    }

    fn note(&self, kind: EventKind) {
        self.engine.note(NewEvent::new(self.clock.now(), kind));
    }
}

/// One look: while the night's window is open, starts the backup of the online due nodes and
/// keeps retrying for offline due nodes or transient start errors; emits the missed event only
/// after the window has closed.
async fn look(state: &mut State, backend: &impl Backends) {
    let now = backend.now();
    let zone = backend.zone().await;
    let window = daily_window_in(zone, now, AT_MIN, WINDOW_MIN);
    if state
        .pending
        .as_ref()
        .is_some_and(|pending| window != Some(pending.night))
    {
        let pending = state.pending.take().expect("checked above");
        if !pending.offline.is_empty() || pending.failed {
            let offline = u32::try_from(pending.offline.len()).unwrap_or(u32::MAX);
            backend.note(EventKind::ScheduledBackupMissed {
                offline,
                failed: pending.failed,
            });
        }
    }
    let Some(night) = window else {
        return;
    };
    if state.night != Some(night) {
        state.night = Some(night);
        state.started.clear();
    }
    let (nodes, seen) = match (backend.nodes().await, backend.seen().await) {
        (Ok(nodes), Ok(seen)) => (nodes, seen),
        (Err(err), _) | (_, Err(err)) => {
            warn!(%err, "scheduled backups: cannot read the nodes");
            return;
        }
    };
    let due: Vec<NodeId> = due(&nodes, &seen, now, sunday(night))
        .into_iter()
        .filter(|node| !state.started.contains(node))
        .collect();
    let offline: BTreeSet<NodeId> = due
        .iter()
        .copied()
        .filter(|&node| !backend.online(node))
        .collect();
    let online: Vec<NodeId> = due
        .iter()
        .copied()
        .filter(|node| !offline.contains(node))
        .collect();
    let mut failed = false;
    if !online.is_empty() {
        match backend.back_up(online.clone()).await {
            Started::Ok => {
                state.started.extend(online);
            }
            Started::Busy | Started::Failed => failed = true,
        }
    }
    if offline.is_empty() && !failed {
        state.pending = None;
    } else {
        state.pending = Some(Pending {
            night,
            offline,
            failed,
        });
    }
}

/// Whether local day `day` (days since the epoch) is a Sunday: 1970-01-01 was a Thursday.
fn sunday(day: i64) -> bool {
    (day + 4).rem_euclid(7) == 0
}

/// The `online` nodes to back up tonight: all on a Sunday, else those never backed up or whose
/// newest backup is over [`LATE_S`] old.
fn due(
    online: &[NodeId],
    seen: &BTreeMap<NodeId, Timestamp>,
    now: Timestamp,
    sunday: bool,
) -> Vec<NodeId> {
    online
        .iter()
        .copied()
        .filter(|id| {
            sunday
                || seen
                    .get(id)
                    .is_none_or(|&last| now.as_unix_ms() - last.as_unix_ms() > LATE_S * 1000)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::Mutex;

    use super::*;

    #[test]
    fn sundays_are_found() {
        // 2026-11-15 was a Sunday.
        let day = Timestamp::parse_utc("2026-11-15T03:00:00Z")
            .unwrap()
            .as_unix_ms()
            .div_euclid(86_400_000);
        assert!(sunday(day));
        assert!(!sunday(day + 1));
        assert!(sunday(day + 7));
    }

    #[test]
    fn sundays_take_every_node_and_other_nights_the_late_ones() {
        let now = Timestamp::from_unix_secs(100 * 86_400);
        let ids = [NodeId::new(1), NodeId::new(2), NodeId::new(3)];
        let seen = BTreeMap::from([
            (ids[0], Timestamp::from_unix_secs(99 * 86_400)),
            (ids[1], Timestamp::from_unix_secs(91 * 86_400)),
        ]);
        assert_eq!(due(&ids, &seen, now, true), ids);
        assert_eq!(due(&ids, &seen, now, false), [ids[1], ids[2]]);
        assert_eq!(due(&ids[..1], &seen, now, false), []);
    }

    struct World {
        now: Timestamp,
        nodes: Vec<(NodeId, bool)>,
        starts: VecDeque<Started>,
        attempts: Vec<Vec<NodeId>>,
        notes: Vec<EventKind>,
    }

    struct Fake(Mutex<World>);

    impl Fake {
        fn new() -> Self {
            Self(Mutex::new(World {
                now: Timestamp::parse_utc("2026-11-15T03:05:00Z").unwrap(),
                nodes: vec![(NodeId::new(1), true)],
                starts: VecDeque::new(),
                attempts: Vec::new(),
                notes: Vec::new(),
            }))
        }

        fn with<T>(&self, f: impl FnOnce(&mut World) -> T) -> T {
            f(&mut self.0.lock().unwrap())
        }
    }

    #[allow(clippy::unused_async_trait_impl)]
    impl Backends for Fake {
        fn now(&self) -> Timestamp {
            self.with(|world| world.now)
        }

        async fn zone(&self) -> &'static str {
            crate::auto_update::UTC_ZONE
        }

        async fn nodes(&self) -> Result<Vec<NodeId>, String> {
            Ok(self.with(|world| world.nodes.iter().map(|(id, _)| *id).collect()))
        }

        async fn seen(&self) -> Result<BTreeMap<NodeId, Timestamp>, String> {
            Ok(BTreeMap::new())
        }

        fn online(&self, node: NodeId) -> bool {
            self.with(|world| {
                world
                    .nodes
                    .iter()
                    .find(|(id, _)| *id == node)
                    .is_some_and(|(_, online)| *online)
            })
        }

        async fn back_up(&self, due: Vec<NodeId>) -> Started {
            self.with(|world| {
                world.attempts.push(due);
                world.starts.pop_front().unwrap_or(Started::Ok)
            })
        }

        fn note(&self, kind: EventKind) {
            self.with(|world| world.notes.push(kind));
        }
    }

    #[tokio::test]
    async fn offline_due_nodes_keep_the_window_open_and_are_backed_up_once_online() {
        let fake = Fake::new();
        fake.with(|world| {
            world.nodes = vec![(NodeId::new(1), true), (NodeId::new(2), false)];
        });
        let mut state = State::default();
        look(&mut state, &fake).await;
        fake.with(|world| {
            assert_eq!(world.attempts, [vec![NodeId::new(1)]]);
            assert_eq!(world.notes.len(), 0);
        });
        // The offline node comes online later in the window: it gets a backup of its own.
        fake.with(|world| {
            world.now = Timestamp::parse_utc("2026-11-15T03:15:00Z").unwrap();
            world.nodes[1].1 = true;
        });
        look(&mut state, &fake).await;
        fake.with(|world| {
            assert_eq!(world.attempts, [vec![NodeId::new(1)], vec![NodeId::new(2)]]);
            assert_eq!(world.notes.len(), 0);
        });
        // After the window, nothing is noted for the night that completed.
        fake.with(|world| world.now = Timestamp::parse_utc("2026-11-15T03:31:00Z").unwrap());
        look(&mut state, &fake).await;
        assert_eq!(fake.with(|world| world.notes.len()), 0);
    }

    #[tokio::test]
    async fn transient_start_errors_retry_within_the_window_and_note_missed_after_close() {
        let fake = Fake::new();
        fake.with(|world| {
            world.starts = VecDeque::from([Started::Busy, Started::Ok]);
        });
        let mut state = State::default();
        look(&mut state, &fake).await;
        fake.with(|world| {
            assert_eq!(world.attempts.len(), 1);
            assert_eq!(world.notes.len(), 0, "no event while the window is open");
        });
        fake.with(|world| world.now = Timestamp::parse_utc("2026-11-15T03:10:00Z").unwrap());
        look(&mut state, &fake).await;
        fake.with(|world| {
            assert_eq!(world.attempts.len(), 2);
            assert_eq!(world.notes.len(), 0);
        });
        fake.with(|world| world.now = Timestamp::parse_utc("2026-11-15T03:31:00Z").unwrap());
        look(&mut state, &fake).await;
        assert_eq!(fake.with(|world| world.notes.len()), 0);

        // Now one that keeps failing: the event comes only after the window closes, once.
        let fake = Fake::new();
        fake.with(|world| world.starts = VecDeque::from([Started::Failed, Started::Failed]));
        let mut state = State::default();
        look(&mut state, &fake).await;
        fake.with(|world| {
            assert_eq!(world.notes.len(), 0, "not while the window is still open");
            world.now = Timestamp::parse_utc("2026-11-15T03:25:00Z").unwrap();
        });
        look(&mut state, &fake).await;
        assert_eq!(fake.with(|world| world.notes.len()), 0);
        fake.with(|world| world.now = Timestamp::parse_utc("2026-11-15T03:31:00Z").unwrap());
        look(&mut state, &fake).await;
        look(&mut state, &fake).await;
        fake.with(|world| {
            assert_eq!(
                world.notes,
                [EventKind::ScheduledBackupMissed {
                    offline: 0,
                    failed: true
                }]
            );
        });
    }

    #[tokio::test]
    async fn offline_due_nodes_are_noted_missed_only_after_close() {
        let fake = Fake::new();
        fake.with(|world| world.nodes = vec![(NodeId::new(1), false)]);
        let mut state = State::default();
        look(&mut state, &fake).await;
        assert_eq!(fake.with(|world| world.notes.len()), 0);
        fake.with(|world| world.now = Timestamp::parse_utc("2026-11-15T03:31:00Z").unwrap());
        look(&mut state, &fake).await;
        fake.with(|world| {
            assert_eq!(
                world.notes,
                [EventKind::ScheduledBackupMissed {
                    offline: 1,
                    failed: false
                }]
            );
        });
    }
}
