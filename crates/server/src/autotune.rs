//! SQM's autotune (features/wan.md, SQM; D-076): with autotune on in the latest revision, a
//! test of the line (SQM bypassed) once a week in the site's night, kept in the history. When
//! it suggests rates more than 10 % away from the site's, it notes an event; the Internet page
//! offers the new rates, which the user reviews and applies. Nothing changes by itself.

use std::{sync::Arc, time::Duration};

use tracing::{info, warn};
use uniwrt_api::HealthState;
use uniwrt_core::{Clock, Timestamp};
use uniwrt_engine::Engine;
use uniwrt_jobs::{Jobs, SpeedTestRequest};
use uniwrt_model::{
    events::{EventKind, NewEvent},
    job::JobState,
    site::tz,
    speed::{AUTOTUNE_EVERY_S, SpeedTests},
};
use uniwrt_store::{RevisionRepo as _, SpeedTestRepo as _, Store};

use crate::{
    auto_update::{UTC_ZONE, daily_window_in},
    fleet_link::FleetLink,
    supervisor::{self, Supervised},
};

/// How often it looks whether a test is due.
const LOOK_EVERY: Duration = Duration::from_mins(10);
/// How long a test may take before it stops waiting for it.
const TEST_TIMEOUT: Duration = Duration::from_mins(3);

pub(crate) struct Autotune {
    task: Supervised,
}

impl Autotune {
    pub(crate) fn start(
        store: Store,
        jobs: Jobs,
        engine: Engine<FleetLink>,
        clock: Arc<dyn Clock>,
        health: &HealthState,
    ) -> Self {
        let task_health = health.clone();
        let task = supervisor::spawn_observed("autotune", health, true, move |mut stopped| {
            let store = store.clone();
            let jobs = jobs.clone();
            let engine = engine.clone();
            let clock = Arc::clone(&clock);
            let health = task_health.clone();
            async move {
                let mut last_try: Option<Timestamp> = None;
                let mut look = tokio::time::interval(LOOK_EVERY);
                look.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                let mut pulse = supervisor::pulse();
                loop {
                    tokio::select! {
                        _ = look.tick() => {
                            if let Some(tried) = once(&store, &jobs, &engine, &*clock, last_try).await {
                                last_try = Some(tried);
                            }
                        }
                        _ = pulse.tick() => health.beat("autotune"),
                        () = supervisor::wait_stopped(&mut stopped) => return,
                    }
                }
            }
        });
        Self { task }
    }

    pub(crate) async fn stop(self) {
        self.task.stop().await;
    }
}

/// Whether autotune's re-check is due at `now` in the zone of a POSIX TZ string: at night
/// (03:00–06:00 local, evaluated with the zone's offset at the candidate window), and a week
/// since the last test of the line and the last try.
fn autotune_due_in(
    zone: &str,
    now: Timestamp,
    last_test: Option<Timestamp>,
    last_try: Option<Timestamp>,
) -> bool {
    let night = daily_window_in(zone, now, 3 * 60, 3 * 60).is_some();
    // A day less than a week, so the night window comes round each week.
    let waited = |at: Option<Timestamp>| {
        at.is_none_or(|at| {
            (now.as_unix_ms() - at.as_unix_ms()).div_euclid(1000) >= AUTOTUNE_EVERY_S - 86_400 / 2
        })
    };
    night && waited(last_test) && waited(last_try)
}

/// Runs the test if it is due; when it tried, the time it did.
async fn once(
    store: &Store,
    jobs: &Jobs,
    engine: &Engine<FleetLink>,
    clock: &dyn Clock,
    last_try: Option<Timestamp>,
) -> Option<Timestamp> {
    let head = store.head_revision().await.ok()??;
    let sqm = head.config.wan.sqm.clone().filter(|sqm| sqm.autotune)?;
    let now = clock.now();
    let zone = tz::posix(&head.config.site.timezone).unwrap_or(UTC_ZONE);
    let tests = store.speed_tests(50).await.ok()?;
    let last_test = tests.iter().find(|test| test.bypassed).map(|test| test.at);
    if !autotune_due_in(zone, now, last_test, last_try) {
        return None;
    }
    info!("autotune: measuring the line");
    let mut updates = jobs.subscribe();
    let started = match jobs
        .speed_test(SpeedTestRequest { bypass_sqm: true }, None)
        .await
    {
        Ok(job) => job,
        Err(err) => {
            warn!(%err, "autotune: cannot start the speed test");
            return Some(now);
        }
    };
    let ended = tokio::time::timeout(TEST_TIMEOUT, async {
        loop {
            match updates.recv().await {
                Ok(job) if job.id == started.id && job.state != JobState::Running => {
                    return Some(job);
                }
                Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                Err(tokio::sync::broadcast::error::RecvError::Closed) => return None,
            }
        }
    })
    .await
    .ok()
    .flatten();
    if ended.is_none_or(|job| job.state != JobState::Succeeded) {
        return Some(now);
    }
    let latest = store.speed_tests(1).await.ok()?;
    let test = latest
        .first()
        .filter(|test| test.job == started.id)?
        .clone();
    let view = SpeedTests::new(vec![test.clone()], Some(&sqm));
    if let Some(suggestion) = view.suggestion.filter(|s| s.drifted) {
        info!(
            download_kbps = suggestion.download_kbps,
            upload_kbps = suggestion.upload_kbps,
            "autotune: the line moved; suggesting new SQM rates"
        );
        engine.note(
            NewEvent::new(
                clock.now(),
                EventKind::SqmRatesDrifted {
                    job: started.id,
                    download_kbps: suggestion.download_kbps,
                    upload_kbps: suggestion.upload_kbps,
                    shaped_download_kbps: sqm.download_kbps,
                    shaped_upload_kbps: sqm.upload_kbps,
                },
            )
            .node(test.node),
        );
    }
    Some(now)
}
