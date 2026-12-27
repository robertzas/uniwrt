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
use uniwrt_model::events::{EventKind, NewEvent};
use uniwrt_store::{SettingsRepo as _, Store};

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

/// The bytes used by the database and its WAL/SHM companions.
fn db_bytes(db: &Path) -> u64 {
    let mut total = 0u64;
    for path in [db.to_path_buf(), suffixed(db, "-wal"), suffixed(db, "-shm")] {
        if let Ok(meta) = std::fs::metadata(path)
            && meta.is_file()
        {
            total = total.saturating_add(meta.len());
        }
    }
    total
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
        supervisor::spawn("storage-monitor", health, true, move |stopped| {
            let ctx = template.clone();
            async move { ctx.run(stopped).await }
        })
    }
}

impl Ctx {
    async fn run(self, mut stopped: watch::Receiver<bool>) {
        let mut tick = tokio::time::interval(SAMPLE_EVERY);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut last_low = None;
        let mut last_store_ok = true;
        loop {
            tokio::select! {
                _ = tick.tick() => self.check(&mut last_low, &mut last_store_ok).await,
                () = supervisor::wait_stopped(&mut stopped) => return,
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
                });
                if low && *last_low != Some(true) {
                    self.engine.note(
                        NewEvent::new(
                            now,
                            EventKind::StorageLow {
                                available_bytes,
                                total_bytes,
                            },
                        )
                        .condition(STORAGE_CONDITION, true),
                    );
                } else if !low && *last_low == Some(true) {
                    self.engine.note(
                        NewEvent::new(
                            now,
                            EventKind::StorageOk {
                                available_bytes,
                                total_bytes,
                            },
                        )
                        .condition(STORAGE_CONDITION, false),
                    );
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

    use uniwrt_core::{Clock, SystemClock};
    use uniwrt_engine::{Engine, EngineConfig};
    use uniwrt_store::Store;

    use super::{Ctx, LOW_SPACE_BYTES, low_space};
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
        let health = uniwrt_api::HealthState::default();
        let ctx = Ctx {
            data_dir: dir.path().to_path_buf(),
            db: store.path().to_path_buf(),
            store: store.clone(),
            engine,
            health: health.clone(),
            clock,
        };
        let mut low = None;
        let mut store_ok = true;
        ctx.check(&mut low, &mut store_ok).await;
        let snapshot = health.snapshot();
        assert!(snapshot.ready, "{snapshot:?}");
        let storage = snapshot.storage.expect("storage sampled");
        assert!(storage.total_bytes > 0);
        assert!(storage.db_bytes > 0);
        assert!(!storage.low);
        assert!(snapshot.checks.iter().all(|check| check.ok));
        store.close().await;
    }
}
