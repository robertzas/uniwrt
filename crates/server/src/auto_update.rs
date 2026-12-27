//! The controller's automatic install (features/lifecycle.md, Firmware; M7.1b2, D-123): with
//! `auto` on in the `controller_updates` setting, the nightly window (02:30 site time for an
//! hour by default, before the RF optimizer's) installs the newest release published at least
//! a day ago ([`SOAK_S`]) through the [`Updater`], once a night. It waits while a job runs
//! (looking again every ten minutes within the window) and skips the night when GitHub can't
//! be read by its end. A release that fails its trial is rejected by the launcher, so the next
//! night takes nothing older than what runs and nothing rejected.

use std::{sync::Arc, time::Duration};

use tokio::sync::watch;
use tracing::{info, warn};
use uniwrt_api::HealthState;
use uniwrt_api::controller_update::{self, SelfUpdate as _};
use uniwrt_core::{Clock, Timestamp};
use uniwrt_firmware::{CONTROLLER_REPO, ControllerRelease, GitHub, Releases, Version};
use uniwrt_jobs::Jobs;
use uniwrt_model::{
    controller::{SOAK_S, WINDOW_MIN},
    site::tz,
};
use uniwrt_store::{RevisionRepo as _, Store};

use crate::{
    build_info,
    launcher::Updater,
    supervisor::{self, Supervised},
};

/// How often it looks whether the window is open.
const LOOK_EVERY: Duration = Duration::from_mins(10);

/// The task, stopped with [`AutoUpdate::stop`].
pub(crate) struct AutoUpdate(Supervised);

struct Ctx {
    updater: Updater,
    github: GitHub,
    store: Store,
    clock: Arc<dyn Clock>,
}

impl AutoUpdate {
    pub(crate) fn start(
        updater: Updater,
        github: GitHub,
        store: &Store,
        _jobs: &Jobs,
        clock: &Arc<dyn Clock>,
        health: &HealthState,
    ) -> Self {
        let ctx = Arc::new(Ctx {
            updater,
            github,
            store: store.clone(),
            clock: Arc::clone(clock),
        });
        let task_health = health.clone();
        let task = supervisor::spawn_observed("auto-update", health, true, move |stopped| {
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
    let mut done = None;
    let mut look = tokio::time::interval(LOOK_EVERY);
    look.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut pulse = supervisor::pulse();
    loop {
        tokio::select! {
            _ = look.tick() => ctx.look(&mut done).await,
            _ = pulse.tick() => health.beat("auto-update"),
            () = supervisor::wait_stopped(&mut stopped) => return,
        }
    }
}

impl Ctx {
    /// One look: in the window of a night not yet `done`, installs what [`pick`] finds.
    async fn look(&self, done: &mut Option<i64>) {
        let settings = match controller_update::settings(&self.store).await {
            Ok(settings) => settings,
            Err(err) => return warn!(%err, "automatic install: cannot read the setting"),
        };
        if !settings.auto {
            return;
        }
        let now = self.clock.now();
        let zone = site_posix(&self.store).await;
        let Some(night) = daily_window_in(zone, now, settings.at_min, WINDOW_MIN) else {
            return;
        };
        if *done == Some(night) || self.updater.progress().busy() {
            return;
        }
        if let Some(why) = self.updater.blocked() {
            *done = Some(night);
            return info!(%why, "automatic install: skipped");
        }
        if self.job_running().await {
            return info!("automatic install: waiting for the running job");
        }
        let releases = match self.github.releases(CONTROLLER_REPO, None).await {
            Ok(releases) => releases,
            Err(err) => return warn!(%err, "automatic install: cannot read uniwrt's releases"),
        };
        *done = Some(night);
        let Ok(current) = build_info::VERSION.parse::<Version>() else {
            return;
        };
        let rejected = self.updater.trials().rejected;
        match pick(&releases, build_info::TARGET, current, &rejected, now) {
            None => info!(%current, "automatic install: no newer release out for a day"),
            Some(release) => {
                info!(version = %release.version, "automatic install: installing");
                if let Err(why) = self.updater.install(release) {
                    warn!(%why, "automatic install: cannot install");
                }
            }
        }
    }

    async fn job_running(&self) -> bool {
        job_running(&self.store).await
    }
}

/// Whether any job is still running, failing closed when the store cannot be read.
pub(crate) async fn job_running(store: &Store) -> bool {
    match store.any_job_running().await {
        Ok(running) => running,
        Err(err) => {
            warn!(%err, "cannot check for a running job; waiting as if one runs");
            true
        }
    }
}

const DAY_S: i64 = 86_400;
/// The zone used when the site has no readable time zone.
pub(crate) const UTC_ZONE: &str = "UTC0";

/// The POSIX TZ string of the site's time zone, falling back to UTC when there is no site or
/// the zone cannot be read.
pub(crate) async fn site_posix(store: &Store) -> &'static str {
    match store.head_revision().await {
        Ok(Some(head)) => tz::posix(&head.config.site.timezone).unwrap_or(UTC_ZONE),
        Ok(None) => UTC_ZONE,
        Err(err) => {
            warn!(%err, "cannot read the site's time zone");
            UTC_ZONE
        }
    }
}

/// The zone's offset from UTC at the UTC instant `at_s`, in seconds east.
fn offset_s(zone: &str, at_s: i64) -> i64 {
    i64::from(tz::offset_s(zone, Timestamp::from_unix_secs(at_s)).unwrap_or(0))
}

/// The local civil day (days since the local epoch) containing `at` in `zone`.
pub(crate) fn local_day_in(zone: &str, at: Timestamp) -> i64 {
    let utc_s = at.as_unix_ms().div_euclid(1_000);
    (utc_s + offset_s(zone, utc_s)).div_euclid(DAY_S)
}

/// The UTC second whose local wall clock in `zone` first reaches `local_s`, solving with the
/// zone's offset at candidate instants. On a spring-forward gap (a wall time that never occurs)
/// this is the transition instant; on a fall-back repeat (a wall time occurring twice) it is the
/// earlier occurrence. A zone that does not parse is treated as UTC.
fn wall_to_utc_s(zone: &str, local_s: i64) -> i64 {
    let mut offsets: Vec<i64> = Vec::new();
    for delta in [-2 * DAY_S, -DAY_S, 0, DAY_S, 2 * DAY_S] {
        let off = offset_s(zone, local_s + delta);
        if !offsets.contains(&off) {
            offsets.push(off);
        }
    }
    // Add the offsets at the candidate UTC instants themselves, then keep any candidate that
    // really shows the requested wall time.
    for &off in &offsets.clone() {
        let utc = local_s.saturating_sub(off);
        let off_at = offset_s(zone, utc);
        if !offsets.contains(&off_at) {
            offsets.push(off_at);
        }
    }
    let first = offsets
        .iter()
        .filter_map(|&off| {
            let utc = local_s.saturating_sub(off);
            (offset_s(zone, utc) == off).then_some(utc)
        })
        .min();
    if let Some(first) = first {
        return first;
    }
    // The local time falls in a spring-forward gap: find the transition instant between the
    // candidate range the two offsets bracket.
    let max_off = offsets.iter().copied().max().unwrap_or(0);
    let min_off = offsets.iter().copied().min().unwrap_or(0);
    let lo = local_s.saturating_sub(max_off);
    let hi = local_s.saturating_sub(min_off);
    let off_lo = offset_s(zone, lo);
    let off_hi = offset_s(zone, hi);
    if off_lo == off_hi {
        // No offset change around the target (unexpected for a gap): map with the current
        // offset so the caller still gets a deterministic instant.
        return local_s.saturating_sub(off_hi);
    }
    if lo >= hi {
        return hi;
    }
    let (mut a, mut b) = (lo, hi);
    while b - a > 1 {
        let mid = a + (b - a) / 2;
        if offset_s(zone, mid) == off_lo {
            a = mid;
        } else {
            b = mid;
        }
    }
    b
}

/// The UTC instant the local day `day`'s window opens at `at_min` minutes after local midnight,
/// in `zone` (the transition instant when that wall time is skipped; the earlier one when it is
/// repeated).
pub(crate) fn window_start_in(zone: &str, day: i64, at_min: u16) -> Timestamp {
    let local_s = day.saturating_mul(DAY_S) + i64::from(at_min) * 60;
    Timestamp::from_unix_secs(wall_to_utc_s(zone, local_s))
}

/// The local day whose daily window holds `now` in `zone`, for a window opening `at_min`
/// minutes after local midnight and lasting `len_min` real minutes.
pub(crate) fn daily_window_in(
    zone: &str,
    now: Timestamp,
    at_min: u16,
    len_min: u16,
) -> Option<i64> {
    let now_ms = now.as_unix_ms();
    let today = local_day_in(zone, now);
    for day in [today, today - 1] {
        let open = window_start_in(zone, day, at_min).as_unix_ms();
        let close = open.saturating_add(i64::from(len_min) * 60 * 1_000);
        if now_ms >= open && now_ms < close {
            return Some(day);
        }
    }
    None
}

/// The most recent night whose window (opening at `at_min` local time in `zone`) has opened at
/// or before `now`, and the UTC instant its window opened: before today's window it is
/// yesterday's.
pub(crate) fn due_night_in(zone: &str, now: Timestamp, at_min: u16) -> (i64, Timestamp) {
    let today = local_day_in(zone, now);
    let today_open = window_start_in(zone, today, at_min);
    if now.as_unix_ms() >= today_open.as_unix_ms() {
        (today, today_open)
    } else {
        let yesterday = today - 1;
        (yesterday, window_start_in(zone, yesterday, at_min))
    }
}

/// The newest release for `target` newer than `current`, not `rejected`, published at least
/// [`SOAK_S`] before `now`, and, from 1.0 on, of `current`'s major version: the next major may
/// break the compatibility promise (D-152), so only a person installs it.
fn pick(
    releases: &Releases,
    target: &str,
    current: Version,
    rejected: &[Version],
    now: Timestamp,
) -> Option<ControllerRelease> {
    let soaked = now.saturating_sub(Duration::from_secs(SOAK_S));
    releases.controller_where(target, |release| {
        release.version > current
            && (current.0 == 0 || release.version.0 == current.0)
            && !rejected.contains(&release.version)
            && release.published_at.is_some_and(|at| at <= soaked)
    })
}

#[cfg(test)]
mod tests {
    use uniwrt_firmware::testing::FakeReleases;

    use super::*;

    const TARGET: &str = "x86_64-unknown-linux-musl";

    #[tokio::test]
    async fn the_newest_release_out_for_a_day_is_picked() {
        let fake = FakeReleases::start().await;
        fake.publish("1.2.2", TARGET, b"older");
        fake.publish("1.2.4", TARGET, b"newer");
        fake.publish("1.2.5", TARGET, b"newest");
        let github = GitHub::new(fake.url(), "uniwrt/test").unwrap();
        let releases = github.releases(CONTROLLER_REPO, None).await.unwrap();
        // The fake publishes every release at 2026-11-16T12:00:00Z.
        let published = Timestamp::parse_utc("2026-11-16T12:00:00Z").unwrap();
        let hours = |h: u64| published.saturating_add(Duration::from_secs(h * 3_600));
        let current = Version(1, 2, 3);
        let picked = |now, rejected: &[Version]| {
            pick(&releases, TARGET, current, rejected, now).map(|release| release.version)
        };
        assert_eq!(picked(hours(23), &[]), None);
        assert_eq!(picked(hours(24), &[]), Some(Version(1, 2, 5)));
        assert_eq!(
            picked(hours(25), &[Version(1, 2, 5)]),
            Some(Version(1, 2, 4))
        );
        assert_eq!(
            picked(hours(25), &[Version(1, 2, 5), Version(1, 2, 4)]),
            None
        );
        assert_eq!(
            pick(&releases, TARGET, Version(1, 2, 5), &[], hours(25)),
            None
        );
    }

    #[test]
    fn daily_windows_follow_the_zone_across_dst_changes() {
        let berlin = "CET-1CEST,M3.5.0,M10.5.0/3";
        // Spring forward, 2026-03-29: 02:00 jumps to 03:00, so a 02:30 window is clamped to the
        // transition instant (01:00 UTC) instead of vanishing.
        let day = local_day_in(
            berlin,
            Timestamp::parse_utc("2026-03-29T12:00:00Z").unwrap(),
        );
        let at = |text: &str| Timestamp::parse_utc(text).unwrap();
        assert_eq!(
            window_start_in(berlin, day, 150),
            at("2026-03-29T01:00:00Z")
        );
        assert_eq!(
            daily_window_in(berlin, at("2026-03-29T00:50:00Z"), 150, 60),
            None
        );
        assert_eq!(
            daily_window_in(berlin, at("2026-03-29T01:00:00Z"), 150, 60),
            Some(day)
        );
        assert_eq!(
            daily_window_in(berlin, at("2026-03-29T01:59:00Z"), 150, 60),
            Some(day)
        );
        assert_eq!(
            daily_window_in(berlin, at("2026-03-29T02:00:00Z"), 150, 60),
            None
        );

        // Fall back, 2026-10-25: 03:00 goes back to 02:00. The window opens at its first
        // occurrence (00:30 UTC) and is not offered a second time at 01:30 UTC.
        let day = local_day_in(
            berlin,
            Timestamp::parse_utc("2026-10-25T12:00:00Z").unwrap(),
        );
        assert_eq!(
            window_start_in(berlin, day, 150),
            at("2026-10-25T00:30:00Z")
        );
        assert_eq!(
            daily_window_in(berlin, at("2026-10-25T00:30:00Z"), 150, 60),
            Some(day)
        );
        assert_eq!(
            daily_window_in(berlin, at("2026-10-25T01:30:00Z"), 150, 60),
            None
        );
        // The night's due instant is the same before and after the repeated hour.
        assert_eq!(
            due_night_in(berlin, at("2026-10-25T00:35:00Z"), 150).1,
            at("2026-10-25T00:30:00Z")
        );
        assert_eq!(
            due_night_in(berlin, at("2026-10-25T01:35:00Z"), 150).1,
            at("2026-10-25T00:30:00Z")
        );
        // An unparsable zone falls back to UTC.
        assert_eq!(
            daily_window_in("bad", at("2026-03-29T02:30:00Z"), 150, 60),
            Some(local_day_in("bad", at("2026-03-29T02:30:00Z")))
        );
    }

    #[tokio::test]
    async fn job_running_fails_closed_and_finds_old_running_jobs() {
        let dir = tempfile::tempdir().unwrap();
        let clock = std::sync::Arc::new(uniwrt_core::ManualClock::new(Timestamp::from_unix_secs(
            1_800_000_000,
        )));
        let store = Store::open(dir.path().join("test.db"), clock)
            .await
            .unwrap();
        assert!(!job_running(&store).await);
        store.close().await;
        assert!(
            job_running(&store).await,
            "a store error must be treated as a running job"
        );
    }

    #[tokio::test]
    async fn from_1_0_the_next_major_is_left_to_a_person() {
        let fake = FakeReleases::start().await;
        fake.publish("1.0.0", TARGET, b"one");
        fake.publish("1.4.0", TARGET, b"one later");
        fake.publish("2.0.0", TARGET, b"two");
        let github = GitHub::new(fake.url(), "uniwrt/test").unwrap();
        let releases = github.releases(CONTROLLER_REPO, None).await.unwrap();
        let later = Timestamp::parse_utc("2026-11-20T00:00:00Z").unwrap();
        let picked = |current| pick(&releases, TARGET, current, &[], later).map(|r| r.version);
        assert_eq!(picked(Version(1, 2, 0)), Some(Version(1, 4, 0)));
        assert_eq!(picked(Version(1, 4, 0)), None);
        assert_eq!(picked(Version(2, 0, 0)), None);
        // 0.x has no promise to keep: it moves to the newest.
        assert_eq!(picked(Version(0, 40, 0)), Some(Version(2, 0, 0)));
    }
}
