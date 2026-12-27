//! Nightly controller backups (features/lifecycle.md, Backups; D-129): at [`AT_MIN`] site time
//! ([`WINDOW_MIN`] minutes, before the controller's own update and the node backups), once an
//! admin has set the passphrase, one backup of the database and the master key a night
//! ([`ControllerBackups::run`], which records how it went). If the controller was asleep or
//! restarting through the window, it catches up on its next look; before taking a backup it
//! checks the backup directory has room for the snapshot and its encryption, and surfaces a
//! failed preflight as the last outcome. While one an admin asked for runs, it retries later.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use tokio::{sync::watch, task};
use tracing::{debug, info, warn};
use uniwrt_api::HealthState;
use uniwrt_core::{Clock, Timestamp};
use uniwrt_engine::Engine;
use uniwrt_model::{
    controller_backup::{AT_MIN, BackupOutcome, PASSPHRASE_SECRET},
    events::{EventKind, NewEvent},
};
use uniwrt_store::{
    Error, EventRepo as _, SettingsRepo as _, Store, Vault, VaultRepo as _,
    controller_backup::{ControllerBackups, RESERVE_BYTES},
};

use crate::{
    auto_update::{due_night_in, site_posix},
    build_info,
    fleet_link::FleetLink,
    supervisor::{self, Supervised},
};

/// How often it looks whether a backup is due.
const LOOK_EVERY: Duration = Duration::from_mins(5);
/// A backup newer than this is fresh enough to not warn about staleness.
const STALE_AFTER_MS: i64 = 48 * 3_600 * 1_000;

/// The task, stopped with [`NightlyBackups::stop`].
pub(crate) struct NightlyBackups(Supervised);

struct Ctx {
    store: Store,
    vault: Vault,
    backups: ControllerBackups,
    clock: Arc<dyn Clock>,
    /// Records controller-backup events on the engine's bus.
    note: Arc<dyn Fn(NewEvent) + Send + Sync>,
}

/// What a run remembers between looks.
#[derive(Debug, Default)]
struct LookState {
    /// The night whose backup was already decided (taken, refused, or failed).
    done: Option<i64>,
    /// Whether the stale condition was already raised.
    stale: bool,
    /// Whether the backup condition is raised (seeded from the store at start).
    condition_raised: bool,
}

impl NightlyBackups {
    pub(crate) fn start(
        backups: &ControllerBackups,
        store: &Store,
        vault: &Vault,
        clock: &Arc<dyn Clock>,
        engine: &Engine<FleetLink>,
        health: &HealthState,
    ) -> Self {
        let engine = engine.clone();
        // Sweep leftovers of a backup interrupted by a previous shutdown from both directories.
        backups.clean_leftovers();
        let ctx = Arc::new(Ctx {
            store: store.clone(),
            vault: vault.clone(),
            backups: backups.clone(),
            clock: Arc::clone(clock),
            note: Arc::new(move |event| engine.note(event)),
        });
        let task_health = health.clone();
        let task = supervisor::spawn_observed("nightly-backups", health, true, move |stopped| {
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
    let mut state = LookState {
        condition_raised: ctx.persisted_raised().await,
        ..LookState::default()
    };
    let mut look = tokio::time::interval(LOOK_EVERY);
    look.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut pulse = supervisor::pulse();
    loop {
        tokio::select! {
            _ = look.tick() => {
                if !beating(ctx.look(&mut state), &health, &mut pulse, &mut stopped).await {
                    return;
                }
            }
            _ = pulse.tick() => health.beat("nightly-backups"),
            () = supervisor::wait_stopped(&mut stopped) => return,
        }
    }
}

/// Runs `look` to completion while keeping the heartbeat alive (a legitimate backup can take
/// longer than the supervisor's hung-task window), and returns false when stopped first.
async fn beating<F>(
    look: F,
    health: &HealthState,
    pulse: &mut tokio::time::Interval,
    stopped: &mut watch::Receiver<bool>,
) -> bool
where
    F: std::future::Future<Output = ()>,
{
    tokio::pin!(look);
    loop {
        tokio::select! {
            () = &mut look => return true,
            _ = pulse.tick() => health.beat("nightly-backups"),
            () = supervisor::wait_stopped(stopped) => return false,
        }
    }
}

impl Ctx {
    /// One look: takes the most recent night's backup if none is held yet (in its window, or
    /// catching up after the window); records the outcome when one fails and notes failure or
    /// staleness as events.
    async fn look(&self, state: &mut LookState) {
        let now = self.clock.now();
        match self.vault.secret(PASSPHRASE_SECRET).await {
            Ok(Some(_)) => {}
            Ok(None) => {
                // Without a passphrase no backup is due (nor stale): skip quietly without
                // recording a failed outcome, and clear any condition raised before the
                // passphrase was removed.
                debug!("controller backup skipped: no backup passphrase is set");
                state.stale = false;
                self.ok(state, now);
                return;
            }
            Err(err) => {
                warn!(%err, "controller backup: cannot read the passphrase");
                return;
            }
        }
        let zone = site_posix(&self.store).await;
        let backups = match self.backups.list().await {
            Ok(backups) => backups,
            Err(err) => {
                warn!(%err, "controller backup: cannot list the backups");
                return;
            }
        };
        let latest = backups.first().map(|backup| backup.taken_at);
        let is_stale = latest
            .is_some_and(|at| now.as_unix_ms().saturating_sub(at.as_unix_ms()) > STALE_AFTER_MS);
        if is_stale && !state.stale {
            warn!(
                newest = %latest.unwrap_or(now),
                "controller backups are stale: the newest backup is over 48 hours old"
            );
            self.failed(state, now, EventKind::ControllerBackupStale);
            state.stale = true;
        } else if !is_stale && state.stale {
            state.stale = false;
            self.ok(state, now);
        }
        let Some((night, _due)) = needs_backup(zone, now, latest) else {
            state.done = Some(due_night(zone, now).0);
            if !is_stale {
                self.ok(state, now);
            }
            return;
        };
        if state.done == Some(night) {
            return;
        }
        if let Err(why) = self.preflight().await {
            state.done = Some(night);
            self.record_outcome(now, Some(why.clone())).await;
            warn!(%why, "controller backup: not enough room or cannot check it");
            self.failed(state, now, EventKind::ControllerBackupFailed);
            return;
        }
        match self
            .backups
            .run(&self.store, &self.vault, build_info::VERSION)
            .await
        {
            Ok(taken) => {
                state.done = Some(night);
                state.stale = false;
                info!(
                    name = taken.backup.name,
                    size = taken.backup.size_bytes,
                    "controller backup taken"
                );
                if let Some(err) = taken.copy_error {
                    warn!(err, "controller backup: not copied to the extra directory");
                }
                self.ok(state, now);
            }
            Err(Error::Conflict { .. }) => info!("controller backup: waiting for the one running"),
            Err(Error::NotFound { .. }) => {
                // The passphrase was removed after the check: still not a failed backup.
                debug!("controller backup skipped: no backup passphrase is set");
                state.stale = false;
                self.ok(state, now);
            }
            Err(err) => {
                state.done = Some(night);
                warn!(
                    err = format!("{:#}", anyhow::Error::from(err)),
                    "controller backup failed"
                );
                self.failed(state, now, EventKind::ControllerBackupFailed);
            }
        }
    }

    fn failed(&self, state: &mut LookState, now: Timestamp, what: EventKind) {
        (self.note)(NewEvent::new(now, what).condition("controller-backup", true));
        state.condition_raised = true;
    }

    fn ok(&self, state: &mut LookState, now: Timestamp) {
        if !state.condition_raised {
            return;
        }
        (self.note)(
            NewEvent::new(now, EventKind::ControllerBackupOk).condition("controller-backup", false),
        );
        state.condition_raised = false;
    }

    /// Whether the backup condition is still raised in the stored events (for a restart); if
    /// that cannot be read, assume it may be raised so a healthy backup clears it.
    async fn persisted_raised(&self) -> bool {
        match self.store.raised_conditions().await {
            Ok(conditions) => conditions.iter().any(|(key, _)| key == "controller-backup"),
            Err(err) => {
                warn!(%err, "cannot read whether the backup condition is raised");
                true
            }
        }
    }

    async fn preflight(&self) -> Result<(), String> {
        let store = self.store.clone();
        let need = task::spawn_blocking(move || backup_need(&store))
            .await
            .map_err(|_| "the room check was aborted".to_owned())?;
        let dir = self.backups.dir().to_path_buf();
        task::spawn_blocking(move || check_room(&dir, need))
            .await
            .map_err(|_| "the room check was aborted".to_owned())?
    }

    async fn record_outcome(&self, at: Timestamp, error: Option<String>) {
        let outcome = BackupOutcome { at, error };
        match serde_json::to_value(&outcome) {
            Ok(value) => {
                if let Err(err) = self.store.put_setting(BackupOutcome::KEY, value).await {
                    warn!(%err, "cannot record how the controller backup went");
                }
            }
            Err(err) => warn!(%err, "cannot encode how the controller backup went"),
        }
    }
}

/// The local day whose backup is the most recent due one, and the window's opening (in UTC),
/// evaluated with the zone's offset at the candidate night (DST-aware).
fn due_night(zone: &str, now: Timestamp) -> (i64, Timestamp) {
    due_night_in(zone, now, AT_MIN)
}

/// The night to back up now, or `None` when a backup at or after its window already exists.
fn needs_backup(zone: &str, now: Timestamp, latest: Option<Timestamp>) -> Option<(i64, Timestamp)> {
    let (night, due) = due_night(zone, now);
    if latest.is_some_and(|at| at.as_unix_ms() >= due.as_unix_ms()) {
        None
    } else {
        Some((night, due))
    }
}

/// What a backup needs on its filesystem: the database's files for the snapshot, room for the
/// encrypted copy beside it, and a reserve.
fn backup_need(store: &Store) -> u64 {
    let db = store.path();
    let mut size = 0u64;
    for path in [db.to_path_buf(), with_suffix(db, "-wal")] {
        if let Ok(meta) = std::fs::metadata(&path)
            && meta.is_file()
        {
            size = size.saturating_add(meta.len());
        }
    }
    size.saturating_mul(2).saturating_add(RESERVE_BYTES)
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(suffix);
    PathBuf::from(name)
}

/// Checks `dir`'s filesystem has `need` bytes free.
fn check_room(dir: &Path, need: u64) -> Result<(), String> {
    let free = free_bytes(dir)
        .map_err(|err| format!("cannot read the free space of {}: {err}", dir.display()))?;
    if free >= need {
        return Ok(());
    }
    Err(format!(
        "{} has {} MiB free, and a controller backup needs about {} MiB. Free some room there, \
         or move the backup directory to a larger disk",
        dir.display(),
        free >> 20,
        need.div_ceil(1 << 20)
    ))
}

pub(crate) fn free_bytes(dir: &Path) -> std::io::Result<u64> {
    let mut probe: &Path = dir;
    loop {
        match rustix::fs::statvfs(probe) {
            Ok(stat) => return Ok(stat.f_bavail.saturating_mul(stat.f_frsize)),
            Err(_) if probe.parent().is_some() => {
                probe = probe.parent().expect("a parent exists");
            }
            Err(err) => return Err(std::io::Error::from_raw_os_error(err.raw_os_error())),
        }
    }
}

#[cfg(test)]
mod tests {
    use uniwrt_core::ManualClock;
    use uniwrt_store::MasterKey;
    use zeroize::Zeroizing;

    use super::*;

    fn at(text: &str) -> Timestamp {
        Timestamp::parse_utc(text).unwrap()
    }

    #[test]
    fn a_missed_window_is_due_until_caught_up() {
        // 02:00 UTC, no site offset.
        let due = at("2026-11-15T02:00:00Z");
        let before = at("2026-11-15T01:59:00Z");
        let open = at("2026-11-15T02:05:00Z");
        let after = at("2026-11-15T08:00:00Z");
        let yesterday = at("2026-11-14T02:00:00Z");
        // Before today's window the most recent due night is yesterday's.
        let (night_before, due_before) = due_night("UTC0", before);
        assert_eq!(due_before, yesterday);
        assert_eq!(night_before, due_night("UTC0", yesterday).0);
        // In and after today's window it is today's, until a backup at/after it exists.
        assert_eq!(due_night("UTC0", open).1, due);
        assert_eq!(due_night("UTC0", after).1, due);
        assert!(needs_backup("UTC0", after, None).is_some());
        assert!(needs_backup("UTC0", after, Some(at("2026-11-14T02:10:00Z"))).is_some());
        assert!(
            needs_backup(
                "UTC0",
                after,
                Some(yesterday.saturating_add(Duration::from_mins(10)))
            )
            .is_some()
        );
        assert!(needs_backup("UTC0", after, Some(due)).is_none());
        assert!(needs_backup("UTC0", after, Some(open)).is_none());
    }

    #[test]
    fn due_night_follows_the_sites_zone_and_dst() {
        // 01:05 UTC is 02:05 in a zone one hour east: today's local window is open.
        let now = at("2026-11-15T01:05:00Z");
        let (_, due) = due_night("CET-1CEST,M3.5.0,M10.5.0/3", now);
        assert_eq!(due, at("2026-11-15T01:00:00Z"));
        // Fall back (Europe/Berlin 2026-10-25): 02:00 occurs twice; the night's due instant
        // stays 00:00 UTC (02:00 CEST) after the repeated hour, so a backup taken at 00:05
        // satisfies it and is not taken again at 01:05 UTC (02:05 CET).
        let berlin = "CET-1CEST,M3.5.0,M10.5.0/3";
        let first = at("2026-10-25T00:35:00Z");
        let second = at("2026-10-25T01:35:00Z");
        let due = at("2026-10-25T00:00:00Z");
        assert_eq!(due_night(berlin, first), (due_night(berlin, first).0, due));
        assert_eq!(due_night(berlin, second).1, due);
        assert!(needs_backup(berlin, second, Some(at("2026-10-25T00:05:00Z"))).is_none());
        // Spring forward (2026-03-29): the 02:00-03:00 wall hour does not exist; the window
        // opens at the transition (01:00 UTC = 03:00 CEST) instead of vanishing.
        let spring = at("2026-03-29T01:15:00Z");
        assert_eq!(due_night(berlin, spring).1, at("2026-03-29T01:00:00Z"));
    }

    #[test]
    fn a_preflight_refuses_when_the_backup_filesystem_is_too_full() {
        let dir = tempfile::tempdir().unwrap();
        assert!(check_room(dir.path(), 1).is_ok());
        let err = check_room(dir.path(), u64::MAX).unwrap_err();
        assert!(err.contains("MiB free"), "{err}");
    }

    #[tokio::test]
    async fn a_backup_missed_by_the_window_is_taken_on_the_next_look_and_only_once() {
        let dir = tempfile::tempdir().unwrap();
        let clock: Arc<dyn Clock> = Arc::new(ManualClock::new(at("2026-11-15T08:00:00Z")));
        let store = Store::open(dir.path().join("uniwrt.db"), Arc::clone(&clock))
            .await
            .unwrap();
        let vault = Vault::open(&store, &MasterKey::generate().unwrap())
            .await
            .unwrap();
        vault
            .put_secret(
                PASSPHRASE_SECRET,
                Zeroizing::new(b"a long enough passphrase".to_vec()),
            )
            .await
            .unwrap();
        let backups = ControllerBackups::new(dir.path().join("backups"), None).with_work_factor(4);
        let ctx = Ctx {
            store: store.clone(),
            vault,
            backups: backups.clone(),
            clock,
            note: Arc::new(|_| {}),
        };
        let mut state = LookState::default();
        // 08:00 is past the 02:00 window: the missed night is caught up.
        ctx.look(&mut state).await;
        assert!(state.done.is_some());
        assert_eq!(backups.list().await.unwrap().len(), 1);
        let outcome = store.setting(BackupOutcome::KEY).await.unwrap().unwrap();
        let outcome: BackupOutcome = serde_json::from_value(outcome).unwrap();
        assert_eq!(outcome.error, None);
        // A later look the same night finds the backup already taken.
        let mut again = LookState::default();
        ctx.look(&mut again).await;
        assert_eq!(backups.list().await.unwrap().len(), 1);
        store.close().await;
    }

    fn noting_ctx(
        dir: &tempfile::TempDir,
        store: &Store,
        vault: Vault,
        backups: ControllerBackups,
        clock: Arc<dyn Clock>,
        noted: Arc<std::sync::Mutex<Vec<NewEvent>>>,
    ) -> Ctx {
        let _ = dir;
        Ctx {
            store: store.clone(),
            vault,
            backups,
            clock,
            note: Arc::new(move |event| noted.lock().unwrap().push(event)),
        }
    }

    async fn vault_with_passphrase(store: &Store, dir: &tempfile::TempDir) -> Vault {
        let vault = Vault::open(store, &MasterKey::generate().unwrap())
            .await
            .unwrap();
        vault
            .put_secret(
                PASSPHRASE_SECRET,
                Zeroizing::new(b"a long enough passphrase".to_vec()),
            )
            .await
            .unwrap();
        let _ = dir;
        vault
    }

    #[tokio::test]
    async fn stale_backups_raise_an_event_and_a_new_backup_clears_it() {
        let dir = tempfile::tempdir().unwrap();
        let clock: Arc<dyn Clock> = Arc::new(ManualClock::new(at("2026-11-15T08:00:00Z")));
        let store = Store::open(dir.path().join("uniwrt.db"), Arc::clone(&clock))
            .await
            .unwrap();
        let vault = vault_with_passphrase(&store, &dir).await;
        let backups = ControllerBackups::new(dir.path().join("backups"), None).with_work_factor(4);
        std::fs::create_dir_all(backups.dir()).unwrap();
        std::fs::write(
            backups
                .dir()
                .join("uniwrt-backup-2026-11-01T020000Z.tar.gz.age"),
            b"old",
        )
        .unwrap();
        let noted = Arc::new(std::sync::Mutex::new(Vec::new()));
        let ctx = noting_ctx(&dir, &store, vault, backups, clock, Arc::clone(&noted));
        ctx.look(&mut LookState::default()).await;
        let events = noted.lock().unwrap().clone();
        let kinds: Vec<&str> = events.iter().map(|event| event.what.name()).collect();
        assert_eq!(kinds, ["controller_backup_stale", "controller_backup_ok"]);
        assert_eq!(events[0].condition.as_ref().map(|c| c.raised), Some(true));
        assert_eq!(events[1].condition.as_ref().map(|c| c.raised), Some(false));
        store.close().await;
    }

    #[tokio::test]
    async fn a_healthy_backup_does_not_emit_ok_without_a_raised_condition() {
        let dir = tempfile::tempdir().unwrap();
        let clock: Arc<dyn Clock> = Arc::new(ManualClock::new(at("2026-11-15T08:00:00Z")));
        let store = Store::open(dir.path().join("uniwrt.db"), Arc::clone(&clock))
            .await
            .unwrap();
        let vault = vault_with_passphrase(&store, &dir).await;
        let backups = ControllerBackups::new(dir.path().join("backups"), None).with_work_factor(4);
        let noted = Arc::new(std::sync::Mutex::new(Vec::new()));
        let ctx = noting_ctx(
            &dir,
            &store,
            vault,
            backups.clone(),
            clock,
            Arc::clone(&noted),
        );
        let mut state = LookState::default();
        assert!(!ctx.persisted_raised().await);
        ctx.look(&mut state).await;
        assert_eq!(backups.list().await.unwrap().len(), 1);
        assert!(noted.lock().unwrap().is_empty(), "no condition was raised");

        // A condition raised before a restart is cleared by the next healthy backup look.
        store
            .record_events(vec![uniwrt_model::events::EventWrite::Insert(
                NewEvent::new(
                    at("2026-11-15T07:00:00Z"),
                    EventKind::ControllerBackupFailed,
                )
                .condition("controller-backup", true),
            )])
            .await
            .unwrap();
        let mut restarted = LookState {
            condition_raised: ctx.persisted_raised().await,
            ..LookState::default()
        };
        assert!(restarted.condition_raised);
        ctx.look(&mut restarted).await;
        let events = noted.lock().unwrap().clone();
        assert_eq!(events.len(), 1, "{events:?}");
        assert_eq!(events[0].what, EventKind::ControllerBackupOk);
        assert_eq!(events[0].condition.as_ref().map(|c| c.raised), Some(false));
        store.close().await;
    }

    #[tokio::test]
    async fn a_failed_backup_is_noted_as_an_event() {
        let dir = tempfile::tempdir().unwrap();
        let clock: Arc<dyn Clock> = Arc::new(ManualClock::new(at("2026-11-15T08:00:00Z")));
        let store = Store::open(dir.path().join("uniwrt.db"), Arc::clone(&clock))
            .await
            .unwrap();
        let vault = vault_with_passphrase(&store, &dir).await;
        let blocker = dir.path().join("not-a-directory");
        std::fs::write(&blocker, b"x").unwrap();
        let backups = ControllerBackups::new(blocker.join("backups"), None).with_work_factor(4);
        let noted = Arc::new(std::sync::Mutex::new(Vec::new()));
        let ctx = noting_ctx(&dir, &store, vault, backups, clock, Arc::clone(&noted));
        ctx.look(&mut LookState::default()).await;
        let events = noted.lock().unwrap().clone();
        assert_eq!(events.len(), 1, "{events:?}");
        assert_eq!(events[0].what.name(), "controller_backup_failed");
        assert_eq!(events[0].condition.as_ref().map(|c| c.raised), Some(true));
        store.close().await;
    }

    #[tokio::test]
    async fn no_passphrase_skips_the_look_without_recording_a_failure() {
        let dir = tempfile::tempdir().unwrap();
        let clock: Arc<dyn Clock> = Arc::new(ManualClock::new(at("2026-11-15T08:00:00Z")));
        let store = Store::open(dir.path().join("uniwrt.db"), Arc::clone(&clock))
            .await
            .unwrap();
        let vault = Vault::open(&store, &MasterKey::generate().unwrap())
            .await
            .unwrap();
        let backups = ControllerBackups::new(dir.path().join("backups"), None).with_work_factor(4);
        let noted = Arc::new(std::sync::Mutex::new(Vec::new()));
        let ctx = noting_ctx(
            &dir,
            &store,
            vault,
            backups.clone(),
            clock,
            Arc::clone(&noted),
        );
        let mut state = LookState::default();
        ctx.look(&mut state).await;
        assert_eq!(backups.list().await.unwrap().len(), 0);
        assert!(
            store.setting(BackupOutcome::KEY).await.unwrap().is_none(),
            "no failure outcome is recorded without a passphrase"
        );
        assert!(noted.lock().unwrap().is_empty());
        store.close().await;
    }

    #[tokio::test]
    async fn no_passphrase_clears_a_raised_condition_without_raising_staleness() {
        let dir = tempfile::tempdir().unwrap();
        let clock: Arc<dyn Clock> = Arc::new(ManualClock::new(at("2026-11-15T08:00:00Z")));
        let store = Store::open(dir.path().join("uniwrt.db"), Arc::clone(&clock))
            .await
            .unwrap();
        let vault = Vault::open(&store, &MasterKey::generate().unwrap())
            .await
            .unwrap();
        let backups = ControllerBackups::new(dir.path().join("backups"), None).with_work_factor(4);
        std::fs::create_dir_all(backups.dir()).unwrap();
        std::fs::write(
            backups
                .dir()
                .join("uniwrt-backup-2026-11-01T020000Z.tar.gz.age"),
            b"old",
        )
        .unwrap();
        store
            .record_events(vec![uniwrt_model::events::EventWrite::Insert(
                NewEvent::new(
                    at("2026-11-15T07:00:00Z"),
                    EventKind::ControllerBackupFailed,
                )
                .condition("controller-backup", true),
            )])
            .await
            .unwrap();
        let noted = Arc::new(std::sync::Mutex::new(Vec::new()));
        let ctx = noting_ctx(&dir, &store, vault, backups, clock, Arc::clone(&noted));
        let mut state = LookState {
            condition_raised: ctx.persisted_raised().await,
            ..LookState::default()
        };
        assert!(state.condition_raised);
        ctx.look(&mut state).await;
        let events = noted.lock().unwrap().clone();
        assert_eq!(events.len(), 1, "{events:?}");
        assert_eq!(events[0].what, EventKind::ControllerBackupOk);
        assert_eq!(events[0].condition.as_ref().map(|c| c.raised), Some(false));
        assert!(!state.condition_raised);
        assert!(!state.stale);
        store.close().await;
    }

    #[tokio::test]
    async fn an_unreadable_backup_condition_is_assumed_raised() {
        let dir = tempfile::tempdir().unwrap();
        let clock: Arc<dyn Clock> = Arc::new(ManualClock::new(at("2026-11-15T08:00:00Z")));
        let store = Store::open(dir.path().join("uniwrt.db"), Arc::clone(&clock))
            .await
            .unwrap();
        let vault = Vault::open(&store, &MasterKey::generate().unwrap())
            .await
            .unwrap();
        let backups = ControllerBackups::new(dir.path().join("backups"), None).with_work_factor(4);
        let noted = Arc::new(std::sync::Mutex::new(Vec::new()));
        let ctx = noting_ctx(&dir, &store, vault, backups, clock, noted);
        assert!(!ctx.persisted_raised().await);
        store.close().await;
        assert!(ctx.persisted_raised().await);
    }

    #[tokio::test(start_paused = true)]
    async fn a_long_look_keeps_beating_and_responds_to_stop() {
        use crate::supervisor::{HUNG_AFTER, pulse};

        let health = HealthState::default();
        health.task_started("nightly-backups");
        let (stop, mut stopped) = tokio::sync::watch::channel(false);
        let (_go, waited) = tokio::sync::oneshot::channel::<()>();
        let task_health = health.clone();
        let mut pulse = pulse();
        let task = tokio::spawn(async move {
            beating(
                async move {
                    let _ = waited.await;
                },
                &task_health,
                &mut pulse,
                &mut stopped,
            )
            .await
        });
        tokio::time::sleep(HUNG_AFTER * 3).await;
        assert!(
            health
                .task_beat_age("nightly-backups")
                .is_some_and(|age| age < HUNG_AFTER),
            "the heartbeat kept beating while the look was in flight"
        );
        assert!(!task.is_finished());
        let _ = stop.send(true);
        let finished = tokio::time::timeout(Duration::from_secs(1), task)
            .await
            .expect("beating stops promptly")
            .unwrap();
        assert!(!finished);
    }
}
