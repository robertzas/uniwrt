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
use tracing::{info, warn};
use uniwrt_api::HealthState;
use uniwrt_core::{Clock, Timestamp};
use uniwrt_engine::Engine;
use uniwrt_model::{
    controller_backup::{AT_MIN, BackupOutcome},
    events::{EventKind, NewEvent},
};
use uniwrt_store::{Error, SettingsRepo as _, Store, Vault, controller_backup::ControllerBackups};

use crate::{
    auto_update::site_offset,
    build_info,
    fleet_link::FleetLink,
    supervisor::{self, Supervised},
};

/// How often it looks whether a backup is due.
const LOOK_EVERY: Duration = Duration::from_mins(5);
/// Left free on the backup filesystem after the snapshot and its encrypted copy.
const RESERVE_BYTES: u64 = 16 << 20;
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
        let ctx = Arc::new(Ctx {
            store: store.clone(),
            vault: vault.clone(),
            backups: backups.clone(),
            clock: Arc::clone(clock),
            note: Arc::new(move |event| engine.note(event)),
        });
        let task = supervisor::spawn("nightly-backups", health, true, move |stopped| {
            let ctx = Arc::clone(&ctx);
            async move { run(ctx, stopped).await }
        });
        Self(task)
    }

    pub(crate) async fn stop(self) {
        self.0.stop().await;
    }
}

async fn run(ctx: Arc<Ctx>, mut stopped: watch::Receiver<bool>) {
    let mut state = LookState::default();
    let mut look = tokio::time::interval(LOOK_EVERY);
    look.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = look.tick() => {}
            () = supervisor::wait_stopped(&mut stopped) => return,
        }
        ctx.look(&mut state).await;
    }
}

impl Ctx {
    /// One look: takes the most recent night's backup if none is held yet (in its window, or
    /// catching up after the window); records the outcome when one fails and notes failure or
    /// staleness as events.
    async fn look(&self, state: &mut LookState) {
        let now = self.clock.now();
        let offset = site_offset(&self.store, now).await;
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
            self.failed(now, EventKind::ControllerBackupStale);
            state.stale = true;
        } else if !is_stale {
            state.stale = false;
        }
        let Some((night, _due)) = needs_backup(now, offset, latest) else {
            state.done = Some(due_night(now, offset).0);
            return;
        };
        if state.done == Some(night) {
            return;
        }
        if let Err(why) = self.preflight().await {
            state.done = Some(night);
            self.record_outcome(now, Some(why.clone())).await;
            warn!(%why, "controller backup: not enough room or cannot check it");
            self.failed(now, EventKind::ControllerBackupFailed);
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
                self.ok(now);
            }
            Err(Error::Conflict { .. }) => info!("controller backup: waiting for the one running"),
            Err(Error::NotFound { .. }) => {
                state.done = Some(night);
                let why = "no controller backup tonight: no backup passphrase is set (Settings → Backups)";
                self.record_outcome(now, Some(why.to_owned())).await;
                warn!("{why}");
            }
            Err(err) => {
                state.done = Some(night);
                warn!(
                    err = format!("{:#}", anyhow::Error::from(err)),
                    "controller backup failed"
                );
                self.failed(now, EventKind::ControllerBackupFailed);
            }
        }
    }

    fn failed(&self, now: Timestamp, what: EventKind) {
        (self.note)(NewEvent::new(now, what).condition("controller-backup", true));
    }

    fn ok(&self, now: Timestamp) {
        (self.note)(
            NewEvent::new(now, EventKind::ControllerBackupOk).condition("controller-backup", false),
        );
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

/// The local day whose backup is the most recent due one, and the window's opening (in UTC).
fn due_night(now: Timestamp, offset_s: i32) -> (i64, Timestamp) {
    let local_s = now.as_unix_ms().div_euclid(1_000) + i64::from(offset_s);
    let local_day = local_s.div_euclid(86_400);
    let local_min = local_s.rem_euclid(86_400) / 60;
    let (night, start_local_s) = if local_min >= i64::from(AT_MIN) {
        (local_day, local_day * 86_400 + i64::from(AT_MIN) * 60)
    } else {
        (
            local_day - 1,
            (local_day - 1) * 86_400 + i64::from(AT_MIN) * 60,
        )
    };
    let start_utc_ms = (start_local_s - i64::from(offset_s)) * 1_000;
    (night, Timestamp::from_unix_ms(start_utc_ms))
}

/// The night to back up now, or `None` when a backup at or after its window already exists.
fn needs_backup(
    now: Timestamp,
    offset_s: i32,
    latest: Option<Timestamp>,
) -> Option<(i64, Timestamp)> {
    let (night, due) = due_night(now, offset_s);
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
    use uniwrt_model::controller_backup::PASSPHRASE_SECRET;
    use uniwrt_store::{MasterKey, VaultRepo as _};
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
        let (night_before, due_before) = due_night(before, 0);
        assert_eq!(due_before, yesterday);
        assert_eq!(night_before, due_night(yesterday, 0).0);
        // In and after today's window it is today's, until a backup at/after it exists.
        assert_eq!(due_night(open, 0).1, due);
        assert_eq!(due_night(after, 0).1, due);
        assert!(needs_backup(after, 0, None).is_some());
        assert!(needs_backup(after, 0, Some(at("2026-11-14T02:10:00Z"))).is_some());
        assert!(
            needs_backup(
                after,
                0,
                Some(yesterday.saturating_add(Duration::from_mins(10)))
            )
            .is_some()
        );
        assert!(needs_backup(after, 0, Some(due)).is_none());
        assert!(needs_backup(after, 0, Some(open)).is_none());
    }

    #[test]
    fn due_night_follows_the_sites_offset() {
        // 01:05 UTC is 02:05 in a zone one hour east: today's local window is open.
        let now = at("2026-11-15T01:05:00Z");
        let (_, due) = due_night(now, 3_600);
        assert_eq!(due, at("2026-11-15T01:00:00Z"));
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
}
