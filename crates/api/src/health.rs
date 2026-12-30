//! `GET /api/v1/health`: liveness, build identity and coarse readiness.
//!
//! The handler never probes storage or the database itself: long-lived server tasks keep the
//! shared [`HealthState`] up to date (the storage monitor, the store probe, the supervised task
//! registry). Public fields are deliberately coarse: no paths, error strings or secrets are
//! exposed to unauthenticated clients.

use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant},
};

use axum::{Json, extract::State};
use serde::Serialize;
use ts_rs::TS;

use crate::Api;

/// A task whose heartbeat is older than this is reported unhealthy.
const TASK_STALE: Duration = Duration::from_mins(5);

/// The build identity, from the server's build script.
#[derive(Clone, Copy, Debug)]
pub struct BuildInfo {
    /// The release version; local builds report `0.0.0-dev`.
    pub version: &'static str,
    /// The commit the binary was built from, or `unknown`.
    pub commit: &'static str,
    /// When the binary was built, in RFC 3339 UTC.
    pub built_at: &'static str,
}

/// One readiness check, named coarsely (for example `storage` or `tls-renewer`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[ts(export)]
pub struct HealthCheck {
    pub name: &'static str,
    pub ok: bool,
}

/// Storage health of the controller's data directory for readiness and the support bundle.
/// Exact sizes are admin-only and are not exported as a TypeScript type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct StorageHealth {
    pub available_bytes: u64,
    pub total_bytes: u64,
    pub db_bytes: u64,
    /// True below 10 % free or below 100 MiB free.
    pub low: bool,
    /// True while a failed legacy plaintext cleanup waits for the next start.
    pub cleanup_pending: bool,
}

/// The public, coarse storage health: whether space is low or a cleanup is pending. Exact
/// volume and database sizes stay behind an admin's session in the support bundle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS)]
#[ts(export)]
pub struct StorageStatus {
    /// True below 10 % free or below 100 MiB free.
    pub low: bool,
    /// True while a failed legacy plaintext cleanup waits for the next start.
    pub cleanup_pending: bool,
}

/// The controller's liveness, build identity and readiness.
#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub(crate) struct Health {
    /// `ok` while ready, `degraded` when a readiness check fails.
    pub(crate) status: &'static str,
    /// The release version; local builds report `0.0.0-dev`.
    pub(crate) version: &'static str,
    /// The commit the binary was built from, or `unknown`.
    pub(crate) commit: &'static str,
    /// When the binary was built, in RFC 3339 UTC.
    pub(crate) built_at: &'static str,
    /// Whether every readiness check passes.
    pub(crate) ready: bool,
    /// True when any readiness check fails (the same condition as `!ready`).
    pub(crate) degraded: bool,
    /// The checks behind `ready`, without internal details.
    pub(crate) checks: Vec<HealthCheck>,
    /// Coarse storage status when the monitor has run.
    pub(crate) storage: Option<StorageStatus>,
}

/// A point-in-time view of readiness, for the health route and the support bundle.
#[derive(Debug, Clone)]
pub struct HealthSnapshot {
    pub ready: bool,
    pub checks: Vec<HealthCheck>,
    pub storage: Option<StorageHealth>,
}

/// Readiness shared by the server's background tasks and the API.
#[derive(Clone)]
pub struct HealthState {
    inner: Arc<Inner>,
}

#[derive(Default)]
struct Inner {
    tasks: Mutex<BTreeMap<&'static str, TaskState>>,
    storage: Mutex<StorageState>,
    store: Mutex<bool>,
}

impl Default for HealthState {
    fn default() -> Self {
        Self {
            inner: Arc::new(Inner {
                tasks: Mutex::default(),
                storage: Mutex::default(),
                store: Mutex::new(true),
            }),
        }
    }
}

#[derive(Clone, Copy)]
struct TaskState {
    beat: Instant,
    ok: bool,
}

#[derive(Default)]
struct StorageState {
    checked: bool,
    ok: bool,
    stats: Option<StorageHealth>,
}

impl HealthState {
    /// A supervised task started (or restarted): mark it alive and beat now.
    pub fn task_started(&self, name: &'static str) {
        let now = Instant::now();
        self.tasks().insert(
            name,
            TaskState {
                beat: now,
                ok: true,
            },
        );
    }

    /// A heartbeat from a running task. It advances the beat time without clearing a failed
    /// state; [`task_started`](Self::task_started) marks a (re)started task healthy again once
    /// the supervisor has seen it survive briefly.
    pub fn beat(&self, name: &'static str) {
        if let Some(task) = self.tasks().get_mut(name) {
            task.beat = Instant::now();
        }
    }

    /// How long ago `name` last beat, if it is a known task.
    pub fn task_beat_age(&self, name: &'static str) -> Option<Duration> {
        self.tasks()
            .get(name)
            .map(|task| Instant::now().saturating_duration_since(task.beat))
    }

    /// A task stopped unexpectedly or panicked; keep it in the checks as failed.
    pub fn task_failed(&self, name: &'static str) {
        let mut tasks = self.tasks();
        let task = tasks.entry(name).or_insert(TaskState {
            beat: Instant::now(),
            ok: true,
        });
        task.ok = false;
        task.beat = Instant::now();
    }

    /// A task stopped cleanly during shutdown; it is no longer checked.
    pub fn task_stopped(&self, name: &'static str) {
        self.tasks().remove(name);
    }

    /// The storage monitor's latest sample.
    pub fn set_storage(&self, stats: StorageHealth) {
        let mut storage = self.storage();
        storage.checked = true;
        storage.ok = true;
        storage.stats = Some(stats);
    }

    /// The storage monitor could not read the data directory's filesystem.
    pub fn storage_failed(&self) {
        let mut storage = self.storage();
        storage.checked = true;
        storage.ok = false;
    }

    /// Whether the store read/write probe succeeded.
    pub fn set_store(&self, ok: bool) {
        *self
            .inner
            .store
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = ok;
    }

    /// The current readiness, with no internal paths or errors.
    pub fn snapshot(&self) -> HealthSnapshot {
        let mut checks = vec![HealthCheck {
            name: "store",
            ok: *self
                .inner
                .store
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        }];
        let storage = {
            let storage_state = self.storage();
            if storage_state.checked {
                // Low space and a pending cleanup are warnings (storage status), not readiness:
                // the controller still serves, and restarting it does not free space.
                checks.push(HealthCheck {
                    name: "storage",
                    ok: storage_state.ok,
                });
            }
            storage_state.stats
        };
        let now = Instant::now();
        for (name, task) in self.tasks().iter() {
            checks.push(HealthCheck {
                name,
                ok: task.ok && now.saturating_duration_since(task.beat) <= TASK_STALE,
            });
        }
        let ready = checks.iter().all(|check| check.ok);
        HealthSnapshot {
            ready,
            checks,
            storage,
        }
    }

    fn tasks(&self) -> std::sync::MutexGuard<'_, BTreeMap<&'static str, TaskState>> {
        self.inner
            .tasks
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn storage(&self) -> std::sync::MutexGuard<'_, StorageState> {
        self.inner
            .storage
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

pub(crate) async fn get(State(api): State<Api>) -> Json<Health> {
    let build = api.build();
    let snapshot = api.health_state().snapshot();
    Json(Health {
        status: if snapshot.ready { "ok" } else { "degraded" },
        version: build.version,
        commit: build.commit,
        built_at: build.built_at,
        ready: snapshot.ready,
        degraded: !snapshot.ready,
        checks: snapshot.checks,
        storage: snapshot.storage.map(|stats| StorageStatus {
            low: stats.low,
            cleanup_pending: stats.cleanup_pending,
        }),
    })
}

#[cfg(test)]
mod tests {
    use super::{HealthCheck, HealthState, StorageHealth, TASK_STALE};

    #[test]
    fn a_failing_task_degrades_readiness_and_low_storage_is_only_a_warning() {
        let health = HealthState::default();
        assert!(health.snapshot().ready);

        health.task_started("tls-renewer");
        assert!(health.snapshot().ready);

        health.task_failed("tls-renewer");
        let snapshot = health.snapshot();
        assert!(!snapshot.ready);
        assert!(snapshot.checks.contains(&HealthCheck {
            name: "tls-renewer",
            ok: false
        }));

        health.task_started("tls-renewer");
        health.set_storage(StorageHealth {
            available_bytes: 50 << 20,
            total_bytes: 10 << 30,
            db_bytes: 1 << 20,
            low: true,
            cleanup_pending: true,
        });
        let snapshot = health.snapshot();
        assert!(snapshot.ready, "low space and cleanup are warnings");
        assert!(snapshot.checks.contains(&HealthCheck {
            name: "storage",
            ok: true
        }));
        assert!(snapshot.storage.unwrap().low);
        health.set_storage(StorageHealth {
            available_bytes: 5 << 30,
            total_bytes: 10 << 30,
            db_bytes: 1 << 20,
            low: false,
            cleanup_pending: false,
        });
        assert!(health.snapshot().ready);
        health.storage_failed();
        assert!(
            !health.snapshot().ready,
            "a filesystem that cannot be read still degrades readiness"
        );
    }

    #[test]
    fn a_silent_task_is_unhealthy() {
        let health = HealthState::default();
        health.task_started("storage-monitor");
        let stale = TASK_STALE + std::time::Duration::from_secs(1);
        health.tasks().get_mut("storage-monitor").unwrap().beat = std::time::Instant::now()
            .checked_sub(stale)
            .expect("the test process has been up long enough");
        assert!(!health.snapshot().ready);
    }
}
