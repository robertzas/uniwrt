//! [`writes`]: a request that changes state runs to its end, even when its client goes away.
//! hyper drops a handler's future with its connection, at whichever `await` it is: a revision
//! would be committed without its audit entry or word to the engine, or a job's targets held for
//! a job that never starts. So writes run in a task of their own, which the connection only
//! waits for. Reads are dropped as before: nobody wants their answer.
//!
//! Because that task outlives the connection, the API also keeps a count of writes in flight
//! ([`WriteTracker`]) and [`crate::Api::drain_writes`] lets the server wait a bounded time for
//! them before it closes the store and the jobs.

use std::time::Duration;

use axum::{
    extract::{Request, State},
    middleware::Next,
    response::{IntoResponse as _, Response},
};
use tokio::sync::watch;
use tracing::Instrument as _;

use crate::{Api, ApiError, security};

/// The writes in flight, so shutdown can wait for detached handlers.
#[derive(Clone)]
pub(crate) struct WriteTracker {
    in_flight: watch::Sender<usize>,
}

impl Default for WriteTracker {
    fn default() -> Self {
        Self {
            in_flight: watch::channel(0).0,
        }
    }
}

impl WriteTracker {
    /// Counts one more write until the returned guard drops.
    pub(crate) fn begin(&self) -> WriteGuard {
        self.in_flight
            .send_modify(|count| *count = count.saturating_add(1));
        WriteGuard(self.clone())
    }

    pub(crate) fn in_flight(&self) -> usize {
        *self.in_flight.borrow()
    }

    /// Waits up to `timeout` for every write in flight to finish; true when none is left.
    pub(crate) async fn drain(&self, timeout: Duration) -> bool {
        self.drain_until(tokio::time::Instant::now() + timeout)
            .await
    }

    /// Waits until an absolute `deadline` for every write in flight to finish.
    pub(crate) async fn drain_until(&self, deadline: tokio::time::Instant) -> bool {
        if self.in_flight() == 0 {
            return true;
        }
        let mut changed = self.in_flight.subscribe();
        matches!(
            tokio::time::timeout_at(deadline, changed.wait_for(|count| *count == 0)).await,
            Ok(Ok(_))
        )
    }
}

pub(crate) struct WriteGuard(WriteTracker);

impl Drop for WriteGuard {
    fn drop(&mut self) {
        self.0
            .in_flight
            .send_modify(|count| *count = count.saturating_sub(1));
    }
}

pub(crate) async fn writes(State(api): State<Api>, request: Request, next: Next) -> Response {
    if security::reads(request.method()) {
        return next.run(request).await;
    }
    // Counted before the task starts, so a shutdown draining immediately cannot miss it.
    let guard = api.write_tracker().begin();
    let handled = tokio::spawn(
        async move {
            let _guard = guard;
            next.run(request).await
        }
        .in_current_span(),
    )
    .await;
    handled.unwrap_or_else(|err| match err.try_into_panic() {
        // The server's panic layer answers it, as for a read.
        Ok(panic) => std::panic::resume_unwind(panic),
        Err(err) => ApiError::Internal(format!("a request was stopped: {err}")).into_response(),
    })
}

#[cfg(test)]
mod tests {
    use std::{sync::Arc, time::Duration};

    use axum::{
        Router,
        body::Body,
        extract::Request,
        http::{Method, header},
        middleware,
        routing::get,
    };
    use tokio::sync::{Notify, mpsc};
    use tower::ServiceExt as _;
    use uniwrt_core::SystemClock;
    use uniwrt_engine::{Engine, EngineConfig};
    use uniwrt_sim::SimLink;
    use uniwrt_store::Store;

    use crate::{Api, testing};

    async fn api() -> (tempfile::TempDir, Api) {
        let dir = tempfile::tempdir().unwrap();
        let clock = Arc::new(SystemClock);
        let store = Store::open(dir.path().join("uniwrt.db"), clock.clone())
            .await
            .unwrap();
        let fleet = Engine::<SimLink>::new(EngineConfig::default(), clock.clone());
        let api = testing::api(store, Arc::new(fleet), clock).await;
        (dir, api)
    }

    /// Whether a handler of `method` still ends after its client left while it waited.
    async fn ends(method: Method) -> (bool, bool) {
        let (_dir, api) = api().await;
        let (steps, mut step) = mpsc::unbounded_channel();
        let go = Arc::new(Notify::new());
        let gate = Arc::clone(&go);
        let handler = move || async move {
            let _ = steps.send("started");
            gate.notified().await;
            let _ = steps.send("ended");
        };
        let app = Router::new()
            .route("/", get(handler.clone()).post(handler))
            .layer(middleware::from_fn_with_state(api.clone(), super::writes));
        let request = Request::builder()
            .method(method)
            .uri("/")
            .body(Body::empty())
            .unwrap();
        let client = tokio::spawn(app.oneshot(request));
        assert_eq!(step.recv().await, Some("started"));
        client.abort();
        assert!(client.await.unwrap_err().is_cancelled());
        go.notify_one();
        let ended = tokio::time::timeout(Duration::from_secs(5), step.recv()).await;
        (
            ended.expect("the handler ends or is dropped") == Some("ended"),
            api.writes_in_flight() == 1,
        )
    }

    #[tokio::test]
    async fn a_write_ends_without_its_client_and_a_read_is_dropped() {
        let (post_ended, _) = ends(Method::POST).await;
        assert!(post_ended);
        let (get_ended, _) = ends(Method::GET).await;
        assert!(!get_ended);
    }

    #[tokio::test]
    async fn shutdown_waits_for_detached_writes_and_times_out_when_stuck() {
        let (_dir, api) = api().await;
        let gate = Arc::new(Notify::new());
        let handler = {
            let gate = Arc::clone(&gate);
            move || async move {
                gate.notified().await;
            }
        };
        let app = Router::new()
            .route("/slow", axum::routing::post(handler))
            .layer(middleware::from_fn_with_state(api.clone(), super::writes));
        let request = Request::builder()
            .method(Method::POST)
            .uri("/slow")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::empty())
            .unwrap();
        let client = tokio::spawn(app.oneshot(request));
        // Wait until the detached handler has begun.
        for _ in 0..100 {
            if api.writes_in_flight() == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(api.writes_in_flight(), 1);
        client.abort();
        let _ = client.await;
        // A bounded drain times out while the write is stuck, then succeeds once it finishes.
        let deadline = tokio::time::Instant::now() + Duration::from_millis(20);
        assert!(!api.drain_writes_until(deadline).await);
        assert!(tokio::time::Instant::now() >= deadline);
        assert!(!api.drain_writes(Duration::from_millis(20)).await);
        let drain = tokio::spawn({
            let api = api.clone();
            async move { api.drain_writes(Duration::from_secs(2)).await }
        });
        gate.notify_one();
        assert!(drain.await.unwrap());
        assert_eq!(api.writes_in_flight(), 0);
    }
}
