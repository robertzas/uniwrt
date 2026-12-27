//! Supervision of the server's long-lived background tasks: each registered task reports to
//! [`HealthState`], beats while it runs, and is restarted with backoff if it panics or stops
//! unexpectedly (when safe) or stays reported unhealthy. Shutdown is clean: stopping sends the
//! task's stop signal and waits for it.

use std::{future::Future, time::Duration};

use tokio::{sync::watch, task::JoinHandle, time::MissedTickBehavior};
use tracing::error;
use uniwrt_api::HealthState;

/// How often a running task proves it is still alive.
const HEARTBEAT_EVERY: Duration = Duration::from_secs(30);
/// The first restart delay, doubling up to [`RESTART_MAX`].
const RESTART_MIN: Duration = Duration::from_millis(100);
const RESTART_MAX: Duration = Duration::from_secs(60);

/// A supervised task handle, stopped cleanly with [`Supervised::stop`].
pub(crate) struct Supervised {
    stop: watch::Sender<bool>,
    task: JoinHandle<()>,
}

impl Supervised {
    pub(crate) async fn stop(self) {
        let _ = self.stop.send(true);
        let _ = self.task.await;
    }
}

/// Resolves when the stop signal is set (or its sender is gone), even if it was already set
/// before this future was first polled. Use in `tokio::select!` branches of supervised tasks.
pub(crate) async fn wait_stopped(stopped: &mut watch::Receiver<bool>) {
    let _ = stopped.wait_for(|stop| *stop).await;
}

/// Spawns `make(stopped)` as a supervised task named `name`. The factory may run more than once:
/// once per restart. `restart` is false for a task whose in-memory state makes a restart unsafe;
/// its failure is then reported unhealthy in `/api/v1/health` and logged at error level.
pub(crate) fn spawn<F, Fut>(
    name: &'static str,
    health: &HealthState,
    restart: bool,
    mut make: F,
) -> Supervised
where
    F: FnMut(watch::Receiver<bool>) -> Fut + Send + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    let (stop, mut stopped) = watch::channel(false);
    let health = health.clone();
    let task = tokio::spawn(async move {
        let mut restarts: u32 = 0;
        let mut delay = RESTART_MIN;
        loop {
            if *stopped.borrow() {
                break;
            }
            health.task_started(name);
            let mut child = tokio::spawn(make(stopped.clone()));
            let mut heartbeat = tokio::time::interval_at(
                tokio::time::Instant::now() + HEARTBEAT_EVERY,
                HEARTBEAT_EVERY,
            );
            heartbeat.set_missed_tick_behavior(MissedTickBehavior::Delay);
            let outcome = loop {
                tokio::select! {
                    joined = &mut child => break Some(joined),
                    _ = heartbeat.tick() => health.beat(name),
                    () = wait_stopped(&mut stopped) => {
                        let _ = child.await;
                        break None;
                    }
                }
            };
            match outcome {
                None => {
                    health.task_stopped(name);
                    return;
                }
                Some(Ok(())) => {
                    if *stopped.borrow() {
                        health.task_stopped(name);
                        return;
                    }
                    error!(task = name, "a background task stopped unexpectedly");
                }
                Some(Err(err)) if err.is_panic() => {
                    error!(task = name, panic = %err, "a background task panicked");
                }
                Some(Err(err)) => {
                    error!(task = name, error = %err, "a background task was cancelled unexpectedly");
                }
            }
            health.task_failed(name);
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
                    health.task_stopped(name);
                    return;
                }
            }
            delay = (delay * 2).min(RESTART_MAX);
        }
        health.task_stopped(name);
    });
    Supervised { stop, task }
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use std::time::Duration;

    use super::{spawn, wait_stopped};
    use uniwrt_api::HealthState;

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
            while runs.load(Ordering::SeqCst) < 2 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the task restarted");
        assert!(health.snapshot().ready);
        assert!(
            health
                .snapshot()
                .checks
                .iter()
                .any(|check| check.name == "test-task" && check.ok)
        );
        task.stop().await;
        assert!(
            health
                .snapshot()
                .checks
                .iter()
                .all(|check| check.name != "test-task")
        );
    }
}
