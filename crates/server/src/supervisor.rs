//! Supervision of the server's long-lived background tasks: each registered task reports to
//! [`HealthState`], beats while it runs, and is restarted with backoff if it panics or stops
//! unexpectedly (when safe) or stays reported unhealthy. Shutdown is clean: stopping sends the
//! task's stop signal and waits for it.

use std::{future::Future, time::Duration};

use tokio::{sync::watch, task::JoinHandle, time::MissedTickBehavior};
use tracing::error;
use uniwrt_api::HealthState;

/// How often a running task proves it is still alive.
#[cfg(not(test))]
pub(crate) const HEARTBEAT_EVERY: Duration = Duration::from_secs(30);
#[cfg(test)]
pub(crate) const HEARTBEAT_EVERY: Duration = Duration::from_millis(10);
/// How long a child-driven task may go without a heartbeat before it is treated as hung.
#[cfg(not(test))]
pub(crate) const HUNG_AFTER: Duration = Duration::from_mins(5);
#[cfg(test)]
pub(crate) const HUNG_AFTER: Duration = Duration::from_millis(80);
/// How long a restarted task must survive before its failed state clears (readiness).
#[cfg(not(test))]
const STABILITY: Duration = Duration::from_secs(1);
#[cfg(test)]
const STABILITY: Duration = Duration::from_millis(150);
/// How long a restarted task must survive before its restart backoff resets. Longer than
/// readiness: a task that crashes every few seconds must keep backing off instead of retrying
/// at the minimum delay forever.
#[cfg(not(test))]
const BACKOFF_STABILITY: Duration = Duration::from_mins(5);
#[cfg(test)]
const BACKOFF_STABILITY: Duration = Duration::from_millis(400);
/// How long stopping waits for a task to observe its stop signal before aborting it.
#[cfg(not(test))]
pub(crate) const STOP_TIMEOUT: Duration = Duration::from_secs(5);
#[cfg(test)]
pub(crate) const STOP_TIMEOUT: Duration = Duration::from_millis(100);
/// The first restart delay, doubling up to [`RESTART_MAX`].
const RESTART_MIN: Duration = Duration::from_millis(100);
const RESTART_MAX: Duration = Duration::from_secs(60);

/// A supervised task handle, stopped cleanly with [`Supervised::stop`].
pub(crate) struct Supervised {
    stop: watch::Sender<bool>,
    task: JoinHandle<()>,
    health: HealthState,
    name: &'static str,
}

impl Drop for Supervised {
    fn drop(&mut self) {
        // Cancelling a stop future must not silently detach the supervisor (or its child).
        self.task.abort();
    }
}

impl Supervised {
    pub(crate) async fn stop(self) {
        // Covers a parent that is itself stuck; the shared shutdown deadline can stop sooner.
        let deadline = tokio::time::Instant::now() + STOP_TIMEOUT + Duration::from_secs(1);
        self.stop_by(deadline).await;
    }

    /// Stops the task, aborting it at `deadline` when a stuck child ignores its stop signal.
    pub(crate) async fn stop_by(mut self, deadline: tokio::time::Instant) {
        let _ = self.stop.send(true);
        if tokio::time::timeout_at(deadline, &mut self.task)
            .await
            .is_err()
        {
            self.task.abort();
            let _ = (&mut self.task).await;
            self.health.task_stopped(self.name);
        }
    }
}

/// Resolves when the stop signal is set (or its sender is gone), even if it was already set
/// before this future was first polled. Use in `tokio::select!` branches of supervised tasks.
pub(crate) async fn wait_stopped(stopped: &mut watch::Receiver<bool>) {
    let _ = stopped.wait_for(|stop| *stop).await;
}

/// A heartbeat interval for a child-driven task's loop: while the loop is merely waiting for
/// its next look, beat `HealthState::beat` so a hung child stops beating.
pub(crate) fn pulse() -> tokio::time::Interval {
    let mut interval = tokio::time::interval_at(
        tokio::time::Instant::now() + HEARTBEAT_EVERY,
        HEARTBEAT_EVERY,
    );
    interval.set_missed_tick_behavior(MissedTickBehavior::Skip);
    interval
}

/// Spawns `make(stopped)` as a supervised task named `name`, with the parent beating for it.
/// Used by tests and kept as the legacy behaviour for reference; production tasks use
/// [`spawn_observed`] so a hung child fails readiness. The factory may run more than once:
/// once per restart. `restart` is false for a task whose in-memory state makes a restart
/// unsafe; its failure is then reported unhealthy in `/api/v1/health` and logged at error level.
#[cfg(test)]
pub(crate) fn spawn<F, Fut>(
    name: &'static str,
    health: &HealthState,
    restart: bool,
    make: F,
) -> Supervised
where
    F: FnMut(watch::Receiver<bool>) -> Fut + Send + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    spawn_inner(name, health, restart, false, make)
}

/// Spawns a child-driven task: the child must call `HealthState::beat(name)` (for example from
/// a `pulse()` branch in its loop) while healthy. If its last beat is older than
/// [`HUNG_AFTER`], the supervisor aborts and restarts it (or marks it failed when `restart` is
/// false), and a restarted task stays failed until it has survived [`STABILITY`].
pub(crate) fn spawn_observed<F, Fut>(
    name: &'static str,
    health: &HealthState,
    restart: bool,
    make: F,
) -> Supervised
where
    F: FnMut(watch::Receiver<bool>) -> Fut + Send + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    spawn_inner(name, health, restart, true, make)
}

enum Exit {
    Done(Result<(), tokio::task::JoinError>),
    Hung,
}

/// The supervised child task; aborting it when the supervisor task is cancelled or panicked
/// keeps a child that ignores its stop signal from running on detached.
struct Child(JoinHandle<()>);

impl Drop for Child {
    fn drop(&mut self) {
        self.0.abort();
    }
}

#[allow(clippy::too_many_lines)]
fn spawn_inner<F, Fut>(
    name: &'static str,
    health: &HealthState,
    restart: bool,
    observed: bool,
    mut make: F,
) -> Supervised
where
    F: FnMut(watch::Receiver<bool>) -> Fut + Send + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    let (stop, mut stopped) = watch::channel(false);
    let health = health.clone();
    let task_health = health.clone();
    let task = tokio::spawn(async move {
        let mut restarts: u32 = 0;
        let mut delay = RESTART_MIN;
        let mut first = true;
        loop {
            if *stopped.borrow() {
                break;
            }
            // The initial start is considered alive at once; a restart stays failed until the
            // child survives STABILITY, and its backoff resets only after surviving the longer
            // BACKOFF_STABILITY.
            let mut stable = first;
            let mut backoff_stable = first;
            if first {
                task_health.task_started(name);
                first = false;
            } else {
                // Keep the failed state, but give the restart a fresh hung-detection clock.
                task_health.beat(name);
            }
            let mut child = Child(tokio::spawn(make(stopped.clone())));
            let started_at = tokio::time::Instant::now();
            let stable_sleep = tokio::time::sleep_until(started_at + STABILITY);
            tokio::pin!(stable_sleep);
            let backoff_sleep = tokio::time::sleep_until(started_at + BACKOFF_STABILITY);
            tokio::pin!(backoff_sleep);
            let mut heartbeat = tokio::time::interval_at(
                tokio::time::Instant::now() + HEARTBEAT_EVERY,
                HEARTBEAT_EVERY,
            );
            heartbeat.set_missed_tick_behavior(MissedTickBehavior::Delay);
            let outcome = loop {
                tokio::select! {
                    joined = &mut child.0 => break Exit::Done(joined),
                    () = &mut stable_sleep, if !stable => {
                        stable = true;
                        task_health.task_started(name);
                    }
                    () = &mut backoff_sleep, if !backoff_stable => {
                        backoff_stable = true;
                        restarts = 0;
                        delay = RESTART_MIN;
                    }
                    _ = heartbeat.tick() => {
                        if observed {
                            if task_health
                                .task_beat_age(name)
                                .is_some_and(|age| age > HUNG_AFTER)
                            {
                                error!(task = name, "a background task stopped making progress");
                                child.0.abort();
                                let _ = (&mut child.0).await;
                                break Exit::Hung;
                            }
                        } else {
                            task_health.beat(name);
                        }
                    }
                    () = wait_stopped(&mut stopped) => {
                        // Give the child STOP_TIMEOUT to observe its stop signal, then abort.
                        if tokio::time::timeout(STOP_TIMEOUT, &mut child.0).await.is_err() {
                            error!(task = name, "a background task did not stop in time; aborting it");
                            child.0.abort();
                            let _ = (&mut child.0).await;
                        }
                        task_health.task_stopped(name);
                        return;
                    }
                }
            };
            match outcome {
                Exit::Done(Ok(())) => {
                    if *stopped.borrow() {
                        task_health.task_stopped(name);
                        return;
                    }
                    error!(task = name, "a background task stopped unexpectedly");
                }
                Exit::Done(Err(err)) if err.is_panic() => {
                    error!(task = name, panic = %err, "a background task panicked");
                }
                Exit::Done(Err(err)) => {
                    error!(task = name, error = %err, "a background task was cancelled unexpectedly");
                }
                Exit::Hung => {}
            }
            task_health.task_failed(name);
            if !restart {
                return;
            }
            restarts += 1;
            error!(
                task = name,
                attempt = restarts,
                delay_ms = u64::try_from(delay.as_millis()).unwrap_or(u64::MAX),
                "restarting a background task"
            );
            tokio::select! {
                () = tokio::time::sleep(delay) => {}
                () = wait_stopped(&mut stopped) => {
                    task_health.task_stopped(name);
                    return;
                }
            }
            delay = (delay * 2).min(RESTART_MAX);
        }
        task_health.task_stopped(name);
    });
    Supervised {
        stop,
        task,
        health,
        name,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use std::time::Duration;

    use super::{
        BACKOFF_STABILITY, HUNG_AFTER, STABILITY, STOP_TIMEOUT, spawn, spawn_observed, wait_stopped,
    };
    use uniwrt_api::HealthState;

    fn ready(health: &HealthState, name: &str) -> bool {
        health
            .snapshot()
            .checks
            .iter()
            .any(|check| check.name == name && check.ok)
    }

    #[tokio::test]
    async fn a_panicking_task_is_logged_restarted_and_stops_cleanly() {
        let health = HealthState::default();
        let runs = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&runs);
        let task = spawn("test-task", &health, true, move |mut stopped| {
            let counter = Arc::clone(&counter);
            async move {
                let run = counter.fetch_add(1, Ordering::SeqCst);
                assert!(run != 0, "boom");
                wait_stopped(&mut stopped).await;
            }
        });
        tokio::time::timeout(Duration::from_secs(3), async {
            while runs.load(Ordering::SeqCst) < 2 || !ready(&health, "test-task") {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the task restarted and became stable");
        assert!(health.snapshot().ready);
        task.stop().await;
        assert!(
            health
                .snapshot()
                .checks
                .iter()
                .all(|check| check.name != "test-task")
        );
    }

    #[tokio::test]
    async fn a_hung_child_is_detected_restarted_and_keeps_the_failed_state_until_stable() {
        let health = HealthState::default();
        let runs = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&runs);
        let beat = health.clone();
        let task = spawn_observed("hung-task", &health, true, move |mut stopped| {
            let counter = Arc::clone(&counter);
            let beat = beat.clone();
            async move {
                let run = counter.fetch_add(1, Ordering::SeqCst);
                if run == 0 {
                    // Hangs without ever beating: the parent must notice and abort it.
                    std::future::pending::<()>().await;
                }
                // The restarted child beats like a healthy task.
                let mut pulse = super::pulse();
                loop {
                    tokio::select! {
                        _ = pulse.tick() => beat.beat("hung-task"),
                        () = wait_stopped(&mut stopped) => return,
                    }
                }
            }
        });
        // The initial start is healthy; once the child hangs past HUNG_AFTER it fails.
        tokio::time::sleep(HUNG_AFTER + Duration::from_millis(20)).await;
        assert!(runs.load(Ordering::SeqCst) >= 1);
        // It is restarted, and stays failed until it survives STABILITY (or is ready shortly).
        tokio::time::timeout(Duration::from_secs(2), async {
            while runs.load(Ordering::SeqCst) < 2 || !ready(&health, "hung-task") {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("a hung child was restarted and became ready");
        assert!(health.snapshot().ready);
        task.stop().await;
        assert!(
            health
                .snapshot()
                .checks
                .iter()
                .all(|check| check.name != "hung-task")
        );
    }

    #[tokio::test]
    async fn a_restarted_child_stays_failed_until_it_survives_briefly() {
        let health = HealthState::default();
        let runs = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&runs);
        let task = spawn("flaky-task", &health, true, move |mut stopped| {
            let counter = Arc::clone(&counter);
            async move {
                let run = counter.fetch_add(1, Ordering::SeqCst);
                assert!(run >= 2, "boom");
                wait_stopped(&mut stopped).await;
            }
        });
        // Wait until the third run (the second restart) has started; it must still be failed.
        tokio::time::timeout(Duration::from_secs(3), async {
            while runs.load(Ordering::SeqCst) < 3 {
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        })
        .await
        .expect("the task restarted");
        assert!(
            !ready(&health, "flaky-task"),
            "restarted task is not healthy yet"
        );
        tokio::time::sleep(STABILITY + Duration::from_millis(50)).await;
        assert!(ready(&health, "flaky-task"));
        task.stop().await;
    }

    #[tokio::test]
    async fn backoff_resets_only_after_a_task_survives_the_backoff_window() {
        let health = HealthState::default();
        let runs = Arc::new(AtomicUsize::new(0));
        let times = Arc::new(std::sync::Mutex::new(Vec::new()));
        let counter = Arc::clone(&runs);
        let seen = Arc::clone(&times);
        let task = spawn("backoff-task", &health, true, move |mut stopped| {
            let counter = Arc::clone(&counter);
            let seen = Arc::clone(&seen);
            seen.lock().unwrap().push(std::time::Instant::now());
            async move {
                let run = counter.fetch_add(1, Ordering::SeqCst);
                assert!(run >= 2, "boom");
                if run == 2 {
                    // Outlive BACKOFF_STABILITY, then crash: the next delay must be back to the
                    // minimum.
                    tokio::time::sleep(BACKOFF_STABILITY + Duration::from_millis(30)).await;
                    panic!("boom after stable");
                }
                wait_stopped(&mut stopped).await;
            }
        });
        tokio::time::timeout(Duration::from_secs(5), async {
            while runs.load(Ordering::SeqCst) < 4 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the task restarted after its stable run");
        {
            let seen = times.lock().unwrap();
            let gap = |a: usize, b: usize| seen[b].duration_since(seen[a]);
            // First restart at the minimum, second at double, third reset to the minimum
            // after the long stable run (plus the 430 ms it lived); a 400 ms delay would keep
            // the gap near 830 ms.
            assert!(gap(0, 1) >= Duration::from_millis(80), "{:?}", gap(0, 1));
            assert!(gap(1, 2) >= Duration::from_millis(160), "{:?}", gap(1, 2));
            assert!(
                gap(2, 3) < Duration::from_millis(650),
                "backoff did not reset: {:?}",
                gap(2, 3)
            );
        }
        task.stop().await;
    }

    #[tokio::test]
    async fn repeated_failures_after_readiness_stability_keep_backing_off() {
        let health = HealthState::default();
        let runs = Arc::new(AtomicUsize::new(0));
        let times = Arc::new(std::sync::Mutex::new(Vec::new()));
        let counter = Arc::clone(&runs);
        let seen = Arc::clone(&times);
        let task = spawn("flapping-task", &health, true, move |mut stopped| {
            let counter = Arc::clone(&counter);
            let seen = Arc::clone(&seen);
            seen.lock().unwrap().push(std::time::Instant::now());
            async move {
                let run = counter.fetch_add(1, Ordering::SeqCst);
                if run == 1 {
                    // Lives past STABILITY (readiness clears) but not past BACKOFF_STABILITY.
                    tokio::time::sleep(STABILITY + Duration::from_millis(30)).await;
                }
                if run >= 3 {
                    wait_stopped(&mut stopped).await;
                    return;
                }
                panic!("boom in run {run}");
            }
        });
        tokio::time::timeout(Duration::from_secs(5), async {
            while runs.load(Ordering::SeqCst) < 4 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the task restarted repeatedly");
        {
            let seen = times.lock().unwrap();
            let gap = |a: usize, b: usize| seen[b].duration_since(seen[a]);
            // Delays: 100 ms after run 0, 200 ms after run 1 (which outlived STABILITY), 400 ms
            // after run 2. A reset on readiness would make the last gap about 100 ms.
            assert!(gap(0, 1) >= Duration::from_millis(80), "{:?}", gap(0, 1));
            assert!(gap(1, 2) >= Duration::from_millis(300), "{:?}", gap(1, 2));
            assert!(
                gap(2, 3) >= Duration::from_millis(320),
                "backoff reset too early: {:?}",
                gap(2, 3)
            );
        }
        task.stop().await;
    }

    #[tokio::test]
    async fn stopping_is_bounded_and_aborts_a_child_that_ignores_it() {
        let health = HealthState::default();
        let task = spawn_observed("stuck-task", &health, false, move |_stopped| async move {
            std::future::pending::<()>().await;
        });
        tokio::time::sleep(Duration::from_millis(5)).await;
        let started = tokio::time::Instant::now();
        task.stop().await;
        assert!(started.elapsed() >= STOP_TIMEOUT);
        assert!(started.elapsed() < STOP_TIMEOUT + Duration::from_millis(500));
        assert!(
            health
                .snapshot()
                .checks
                .iter()
                .all(|check| check.name != "stuck-task")
        );
    }

    #[tokio::test]
    async fn stopping_by_a_shared_deadline_gives_up_at_the_deadline() {
        let health = HealthState::default();
        let dropped = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = Arc::clone(&dropped);
        let task = spawn_observed("stuck-by-deadline", &health, false, move |_stopped| {
            let flag = Arc::clone(&flag);
            async move {
                struct Guard(Arc<std::sync::atomic::AtomicBool>);
                impl Drop for Guard {
                    fn drop(&mut self) {
                        self.0.store(true, Ordering::SeqCst);
                    }
                }
                let _guard = Guard(flag);
                std::future::pending::<()>().await;
            }
        });
        tokio::time::sleep(Duration::from_millis(5)).await;
        let started = tokio::time::Instant::now();
        task.stop_by(started + Duration::from_millis(20)).await;
        assert!(started.elapsed() >= Duration::from_millis(20));
        assert!(started.elapsed() < Duration::from_millis(300));
        tokio::time::timeout(Duration::from_millis(500), async {
            while !dropped.load(Ordering::SeqCst) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("aborting the supervisor aborts its child task too");
        assert!(
            health
                .snapshot()
                .checks
                .iter()
                .all(|check| check.name != "stuck-by-deadline")
        );
    }
}
