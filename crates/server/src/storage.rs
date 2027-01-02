//! Controller storage monitoring and store health (features/observability.md, Health): every
//! minute the data directory's free and total bytes and the database's footprint are sampled into
//! [`HealthState`], a low-space condition raises or clears `storage_low`/`storage_ok` events, and
//! a tiny setting write proves the store still accepts writes. A storage or store check failure
//! degrades `/api/v1/health`.

use std::{io, path::Path, path::PathBuf, sync::Arc, time::Duration};

use tokio::sync::watch;
use tracing::{info, warn};
use uniwrt_api::{HealthState, StorageHealth};
use uniwrt_core::Clock;
use uniwrt_engine::Engine;
use uniwrt_model::events::{EventKind, NewEvent, StorageLevel};
use uniwrt_store::{EventRepo as _, SettingsRepo as _, Store};

use crate::{
    fleet_link::FleetLink,
    supervisor::{self, Supervised},
};

/// How often storage and the store are sampled.
const SAMPLE_EVERY: Duration = Duration::from_secs(60);
/// Low space is below this absolute floor or below [`LOW_SPACE_PERCENT`] of the filesystem.
pub(crate) const LOW_SPACE_BYTES: u64 = 100 << 20;
pub(crate) const LOW_SPACE_PERCENT: u64 = 10;
/// The condition the storage events raise and clear.
const STORAGE_CONDITION: &str = "storage";
/// A setting overwritten by the store probe; it has no other meaning.
const STORE_PROBE: &str = "controller_health_probe";

/// Whether `available` of `total` bytes is low.
pub(crate) const fn low_space(available: u64, total: u64) -> bool {
    available < LOW_SPACE_BYTES
        || (total > 0 && available.saturating_mul(100) < total.saturating_mul(LOW_SPACE_PERCENT))
}

/// The bytes used by the database, its WAL/SHM companions and the pre-migration snapshots.
fn db_bytes(db: &Path) -> u64 {
    let mut total = 0u64;
    for path in [db.to_path_buf(), suffixed(db, "-wal"), suffixed(db, "-shm")] {
        if let Ok(meta) = std::fs::metadata(path)
            && meta.is_file()
        {
            total = total.saturating_add(meta.len());
        }
    }
    let snapshots = db
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
        .join("migration-snapshots");
    if let Ok(entries) = std::fs::read_dir(snapshots) {
        for entry in entries.flatten() {
            if let Ok(meta) = entry.metadata()
                && meta.is_file()
            {
                total = total.saturating_add(meta.len());
            }
        }
    }
    total
}

/// The free share of `total` bytes, rounded down to a whole percent.
pub(crate) fn free_percent(available: u64, total: u64) -> u8 {
    if total == 0 {
        return 0;
    }
    let percent = u128::from(available)
        .saturating_mul(100)
        .checked_div(u128::from(total))
        .unwrap_or(0)
        .min(100);
    u8::try_from(percent).unwrap_or(100)
}

fn suffixed(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(suffix);
    PathBuf::from(name)
}

/// Available and total bytes on the filesystem holding `dir`.
fn filesystem_space(dir: &Path) -> io::Result<(u64, u64)> {
    let stat =
        rustix::fs::statvfs(dir).map_err(|err| io::Error::from_raw_os_error(err.raw_os_error()))?;
    Ok((
        stat.f_bavail.saturating_mul(stat.f_frsize),
        stat.f_blocks.saturating_mul(stat.f_frsize),
    ))
}

/// The storage monitor task, stopped with [`Supervised::stop`].
pub(crate) struct StorageMonitor;

#[derive(Clone)]
struct Ctx {
    data_dir: PathBuf,
    db: PathBuf,
    store: Store,
    engine: Engine<FleetLink>,
    health: HealthState,
    clock: Arc<dyn Clock>,
}

impl StorageMonitor {
    pub(crate) fn start(
        data_dir: &Path,
        store: &Store,
        engine: &Engine<FleetLink>,
        health: &HealthState,
        clock: &Arc<dyn Clock>,
    ) -> Supervised {
        let template = Ctx {
            data_dir: data_dir.to_path_buf(),
            db: store.path().to_path_buf(),
            store: store.clone(),
            engine: engine.clone(),
            health: health.clone(),
            clock: Arc::clone(clock),
        };
        supervisor::spawn_observed("storage-monitor", health, true, move |stopped| {
            let ctx = template.clone();
            async move { ctx.run(stopped).await }
        })
    }
}

impl Ctx {
    async fn run(self, mut stopped: watch::Receiver<bool>) {
        let mut tick = tokio::time::interval(SAMPLE_EVERY);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut pulse = supervisor::pulse();
        // Seed from the persisted condition so a storage-low raised before a restart clears on
        // the first healthy sample instead of sticking forever. `None` means it could not be
        // read: the first sample then decides, clearing any stuck condition when healthy and
        // raising the event when space is low.
        let mut last_low = self.persisted_low().await;
        let mut last_store_ok = true;
        loop {
            tokio::select! {
                _ = tick.tick() => self.check(&mut last_low, &mut last_store_ok).await,
                _ = pulse.tick() => self.health.beat("storage-monitor"),
                () = supervisor::wait_stopped(&mut stopped) => return,
            }
        }
    }

    /// Whether the stored events say the `storage` condition is still raised; `None` when it
    /// could not be read.
    async fn persisted_low(&self) -> Option<bool> {
        match self.store.raised_conditions().await {
            Ok(conditions) => Some(conditions.iter().any(|(key, _)| key == STORAGE_CONDITION)),
            Err(err) => {
                warn!(%err, "cannot read the storage condition raised before the restart");
                None
            }
        }
    }

    async fn check(&self, last_low: &mut Option<bool>, last_store_ok: &mut bool) {
        let now = self.clock.now();
        match filesystem_space(&self.data_dir) {
            Ok((available_bytes, total_bytes)) => {
                let db_bytes = db_bytes(&self.db);
                let low = low_space(available_bytes, total_bytes);
                self.health.set_storage(StorageHealth {
                    available_bytes,
                    total_bytes,
                    db_bytes,
                    low,
                    cleanup_pending: self.store.cleanup_pending(),
                });
                // Only suppress the event when the store confirms the condition already has
                // this state; if the earlier write was lost, emit it again on the next sample.
                let persisted = self.persisted_low().await;
                let emit = match persisted {
                    Some(persisted) => persisted != low,
                    // Unknown (the store could not be read): emit once per change in memory so
                    // a stuck condition is cleared, without spamming every sample.
                    None => *last_low != Some(low),
                };
                if emit {
                    let level = StorageLevel {
                        free_percent: free_percent(available_bytes, total_bytes),
                        low,
                    };
                    let what = if low {
                        EventKind::StorageLow(level)
                    } else {
                        EventKind::StorageOk(level)
                    };
                    self.engine
                        .note(NewEvent::new(now, what).condition(STORAGE_CONDITION, low));
                }
                if *last_low != Some(low) {
                    if low {
                        warn!(
                            available_bytes,
                            total_bytes, db_bytes, "controller storage is low"
                        );
                    } else {
                        info!(
                            available_bytes,
                            total_bytes, db_bytes, "controller storage has room"
                        );
                    }
                }
                *last_low = Some(low);
            }
            Err(err) => {
                self.health.storage_failed();
                warn!(%err, "cannot read the controller data directory's free space");
            }
        }
        let store_ok = self
            .store
            .put_setting(STORE_PROBE, serde_json::json!({ "at": now.as_unix_ms() }))
            .await
            .is_ok();
        self.health.set_store(store_ok);
        if store_ok != *last_store_ok {
            if store_ok {
                info!("the controller store accepts writes again");
            } else {
                warn!("the controller store cannot accept a probe write");
            }
            *last_store_ok = store_ok;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use uniwrt_core::{Clock, SystemClock, Timestamp};
    use uniwrt_engine::{Engine, EngineConfig, Event};
    use uniwrt_model::events::{EventKind, EventWrite, NewEvent, StorageLevel};
    use uniwrt_store::{EventRepo as _, Store};

    use super::{Ctx, LOW_SPACE_BYTES, STORAGE_CONDITION, db_bytes, free_percent, low_space};
    use crate::fleet_link::FleetLink;

    #[test]
    fn low_space_is_below_a_tenth_or_a_hundred_mib() {
        let gib = 1u64 << 30;
        let ten_percent_of_1000_mib = 100u64 << 20;
        assert!(low_space(LOW_SPACE_BYTES - 1, 1000 << 20));
        assert!(!low_space(ten_percent_of_1000_mib, 1000 << 20));
        assert!(low_space(99u64 << 20, 1000 << 20));
        assert!(!low_space(100u64 << 20, 1000 << 20));
        let ten_gib = 10u64 << 30;
        assert!(low_space(ten_gib / 10 - 1, ten_gib));
        assert!(!low_space(ten_gib / 10, ten_gib));
        assert!(low_space(80 << 20, gib));
        assert!(low_space(0, 0));
    }

    #[tokio::test]
    async fn a_sample_reports_storage_and_store_health() {
        let dir = tempfile::tempdir().unwrap();
        let clock: Arc<dyn Clock> = Arc::new(SystemClock);
        let store = Store::open(dir.path().join("uniwrt.db"), clock.clone())
            .await
            .unwrap();
        let engine = Engine::<FleetLink>::new(EngineConfig::default(), clock.clone());
        let mut bus = engine.subscribe();
        let health = uniwrt_api::HealthState::default();
        let ctx = Ctx {
            data_dir: dir.path().to_path_buf(),
            db: store.path().to_path_buf(),
            store: store.clone(),
            engine,
            health: health.clone(),
            clock,
        };
        let mut low = Some(false);
        let mut store_ok = true;
        ctx.check(&mut low, &mut store_ok).await;
        let snapshot = health.snapshot();
        assert!(snapshot.ready, "{snapshot:?}");
        let storage = snapshot.storage.expect("storage sampled");
        assert!(storage.total_bytes > 0);
        assert!(storage.db_bytes > 0);
        assert!(!storage.low);
        assert!(snapshot.checks.iter().all(|check| check.ok));
        while let Ok(event) = bus.try_recv() {
            assert!(
                !matches!(
                    event,
                    Event::Noted { event: ref noted }
                        if matches!(
                            noted.what,
                            EventKind::StorageLow { .. } | EventKind::StorageOk { .. }
                        )
                ),
                "a known-healthy startup emits no storage event"
            );
        }
        store.close().await;
    }

    #[tokio::test]
    async fn a_persisted_low_condition_is_seeded_and_cleared_on_a_healthy_sample() {
        let dir = tempfile::tempdir().unwrap();
        let clock: Arc<dyn Clock> = Arc::new(SystemClock);
        let store = Store::open(dir.path().join("uniwrt.db"), clock.clone())
            .await
            .unwrap();
        let engine = Engine::<FleetLink>::new(EngineConfig::default(), clock.clone());
        let health = uniwrt_api::HealthState::default();
        let ctx = Ctx {
            data_dir: dir.path().to_path_buf(),
            db: store.path().to_path_buf(),
            store: store.clone(),
            engine: engine.clone(),
            health: health.clone(),
            clock,
        };
        assert_eq!(ctx.persisted_low().await, Some(false));
        let now = Timestamp::from_unix_secs(1_800_000_000);
        store
            .record_events(vec![EventWrite::Insert(
                NewEvent::new(
                    now,
                    EventKind::StorageLow(StorageLevel {
                        free_percent: 1,
                        low: true,
                    }),
                )
                .condition(STORAGE_CONDITION, true),
            )])
            .await
            .unwrap();
        assert_eq!(ctx.persisted_low().await, Some(true));
        let mut bus = engine.subscribe();
        let mut low = ctx.persisted_low().await;
        let mut store_ok = true;
        ctx.check(&mut low, &mut store_ok).await;
        assert_eq!(low, Some(false));
        let mut cleared = false;
        while let Ok(event) = bus.try_recv() {
            if let Event::Noted { event } = event
                && matches!(event.what, EventKind::StorageOk(_))
            {
                assert_eq!(event.condition.as_ref().map(|c| c.raised), Some(false));
                cleared = true;
            }
        }
        assert!(cleared, "a healthy sample cleared the persisted condition");
        store.close().await;
    }

    #[tokio::test]
    async fn an_unknown_persisted_condition_is_cleared_by_a_healthy_sample() {
        let dir = tempfile::tempdir().unwrap();
        let clock: Arc<dyn Clock> = Arc::new(SystemClock);
        let store = Store::open(dir.path().join("uniwrt.db"), clock.clone())
            .await
            .unwrap();
        let engine = Engine::<FleetLink>::new(EngineConfig::default(), clock.clone());
        let ctx = Ctx {
            data_dir: dir.path().to_path_buf(),
            db: store.path().to_path_buf(),
            store: store.clone(),
            engine: engine.clone(),
            health: uniwrt_api::HealthState::default(),
            clock,
        };
        store
            .record_events(vec![EventWrite::Insert(
                NewEvent::new(
                    Timestamp::from_unix_secs(1_800_000_000),
                    EventKind::StorageLow(StorageLevel {
                        free_percent: 1,
                        low: true,
                    }),
                )
                .condition(STORAGE_CONDITION, true),
            )])
            .await
            .unwrap();
        // Closing the store makes the startup read of the persisted condition fail (unknown).
        store.close().await;
        assert_eq!(ctx.persisted_low().await, None);
        let mut bus = engine.subscribe();
        let mut low = ctx.persisted_low().await;
        let mut store_ok = true;
        ctx.check(&mut low, &mut store_ok).await;
        assert_eq!(low, Some(false), "the temp directory has room");
        let mut cleared = false;
        while let Ok(event) = bus.try_recv() {
            if let Event::Noted { event } = event
                && matches!(event.what, EventKind::StorageOk(_))
            {
                assert_eq!(event.condition.as_ref().map(|c| c.raised), Some(false));
                cleared = true;
            }
        }
        assert!(
            cleared,
            "a healthy first sample clears a stuck persisted condition"
        );
    }

    #[tokio::test]
    async fn an_unreadable_storage_condition_is_unknown_not_raised() {
        let dir = tempfile::tempdir().unwrap();
        let clock: Arc<dyn Clock> = Arc::new(SystemClock);
        let store = Store::open(dir.path().join("uniwrt.db"), clock.clone())
            .await
            .unwrap();
        let engine = Engine::<FleetLink>::new(EngineConfig::default(), clock.clone());
        let ctx = Ctx {
            data_dir: dir.path().to_path_buf(),
            db: store.path().to_path_buf(),
            store: store.clone(),
            engine,
            health: uniwrt_api::HealthState::default(),
            clock,
        };
        store.close().await;
        assert_eq!(ctx.persisted_low().await, None);
    }

    #[test]
    fn free_percent_is_a_rounded_down_share_and_snapshots_are_accounted() {
        assert_eq!(free_percent(0, 0), 0);
        assert_eq!(free_percent(1, 100), 1);
        assert_eq!(free_percent(999, 1000), 99);
        assert_eq!(free_percent(1000, 1000), 100);
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("uniwrt.db");
        std::fs::write(&db, b"db").unwrap();
        assert_eq!(db_bytes(&db), 2);
        let snaps = dir.path().join("migration-snapshots");
        std::fs::create_dir(&snaps).unwrap();
        std::fs::write(snaps.join("uniwrt.db.v1.0.0.db"), b"snapshot").unwrap();
        assert_eq!(db_bytes(&db), 2 + 8);
    }

    #[tokio::test]
    async fn a_lost_condition_write_is_reemitted_while_the_store_still_says_raised() {
        let dir = tempfile::tempdir().unwrap();
        let clock: Arc<dyn Clock> = Arc::new(SystemClock);
        let store = Store::open(dir.path().join("uniwrt.db"), clock.clone())
            .await
            .unwrap();
        let engine = Engine::<FleetLink>::new(EngineConfig::default(), clock.clone());
        let ctx = Ctx {
            data_dir: dir.path().to_path_buf(),
            db: store.path().to_path_buf(),
            store: store.clone(),
            engine: engine.clone(),
            health: uniwrt_api::HealthState::default(),
            clock,
        };
        store
            .record_events(vec![EventWrite::Insert(
                NewEvent::new(
                    Timestamp::from_unix_secs(1_800_000_000),
                    EventKind::StorageLow(StorageLevel {
                        free_percent: 1,
                        low: true,
                    }),
                )
                .condition(STORAGE_CONDITION, true),
            )])
            .await
            .unwrap();
        let mut bus = engine.subscribe();
        let mut low = Some(true);
        let mut store_ok = true;
        let mut emitted = 0;
        // The store still has the raised condition (as if the clear write was lost), so each
        // healthy sample emits the clear again instead of suppressing it forever.
        for _ in 0..2 {
            ctx.check(&mut low, &mut store_ok).await;
            while let Ok(event) = bus.try_recv() {
                if let Event::Noted { event } = event
                    && let EventKind::StorageOk(level) = event.what
                {
                    assert!(!level.low && level.free_percent <= 100);
                    assert_eq!(event.condition.as_ref().map(|c| c.raised), Some(false));
                    emitted += 1;
                }
            }
        }
        assert_eq!(emitted, 2, "the clear was re-emitted until persisted");
    }
}
