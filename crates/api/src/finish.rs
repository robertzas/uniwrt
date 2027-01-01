//! [`writes`]: a request that changes state runs to its end, even when its client goes away.
//! hyper drops a handler's future with its connection, at whichever `await` it is: a revision
//! would be committed without its audit entry or word to the engine, or a job's targets held for
//! a job that never starts. So writes run in a task of their own, which the connection only
//! waits for. Reads are dropped as before: nobody wants their answer.
//!
//! Because that task outlives the connection, the API also keeps a count of writes in flight
//! ([`WriteTracker`]) and [`crate::Api::drain_writes`] lets the server wait a bounded time for
//! them before it closes the store and the jobs. The writes are bounded too: a flood of requests
//! cannot pile up detached tasks without end, and writes to public unauthenticated routes have
//! a small share of the slots.

use std::{sync::Arc, time::Duration};

use axum::{
    extract::{Request, State},
    middleware::Next,
    response::{IntoResponse as _, Response},
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, watch};
use tracing::Instrument as _;

use crate::{Api, ApiError, auth::roles, security};

/// The writes in flight at once, all routes together.
pub(crate) const MAX_IN_FLIGHT: usize = 64;
/// The share of those slots writes to public unauthenticated routes may hold.
pub(crate) const MAX_PUBLIC_IN_FLIGHT: usize = 8;

/// The writes in flight, so shutdown can wait for detached handlers and a flood is refused.
#[derive(Clone)]
pub(crate) struct WriteTracker {
    in_flight: watch::Sender<usize>,
    total: Arc<Semaphore>,
    public: Arc<Semaphore>,
}

impl Default for WriteTracker {
    fn default() -> Self {
        Self {
            in_flight: watch::channel(0).0,
            total: Arc::new(Semaphore::new(MAX_IN_FLIGHT)),
            public: Arc::new(Semaphore::new(MAX_PUBLIC_IN_FLIGHT)),
        }
    }
}

impl WriteTracker {
    /// Counts one more write until the returned guard drops; `None` when the write slots are
    /// full (`public` writes take a slot from both budgets).
    pub(crate) fn begin(&self, public: bool) -> Option<WriteGuard> {
        let public_permit = if public {
            Some(Arc::clone(&self.public).try_acquire_owned().ok()?)
        } else {
            None
        };
        let total_permit = Arc::clone(&self.total).try_acquire_owned().ok()?;
        self.in_flight
            .send_modify(|count| *count = count.saturating_add(1));
        Some(WriteGuard {
            tracker: self.clone(),
            _total: total_permit,
            _public: public_permit,
        })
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

pub(crate) struct WriteGuard {
    tracker: WriteTracker,
    _total: OwnedSemaphorePermit,
    _public: Option<OwnedSemaphorePermit>,
}

impl Drop for WriteGuard {
    fn drop(&mut self) {
        self.tracker
            .in_flight
            .send_modify(|count| *count = count.saturating_sub(1));
    }
}

pub(crate) async fn writes(State(api): State<Api>, request: Request, next: Next) -> Response {
    if security::reads(request.method()) {
        return next.run(request).await;
    }
    let path = request.uri().path();
    let path = path.strip_prefix("/api").unwrap_or(path);
    let public = roles::open_write(&api, request.method(), path);
    // Counted before the task starts, so a shutdown draining immediately cannot miss it.
    let Some(guard) = api.write_tracker().begin(public) else {
        return ApiError::TooManyRequests(Duration::from_secs(1)).into_response();
    };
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
        http::{Method, StatusCode, header},
        middleware,
        routing::{get, post},
    };
    use tokio::sync::{Notify, Semaphore, mpsc};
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

    #[test]
    fn the_write_tracker_bounds_writes_in_all_and_publicly() {
        let tracker = super::WriteTracker::default();
        let public: Vec<_> = (0..super::MAX_PUBLIC_IN_FLIGHT)
            .map(|_| tracker.begin(true).expect("a public slot"))
            .collect();
        assert!(tracker.begin(true).is_none(), "the public budget is full");
        let private = tracker
            .begin(false)
            .expect("a private write still has its share");
        let more: Vec<_> = (0..super::MAX_IN_FLIGHT - public.len() - 1)
            .map(|_| tracker.begin(false).expect("a total slot"))
            .collect();
        assert_eq!(tracker.in_flight(), super::MAX_IN_FLIGHT);
        assert!(tracker.begin(false).is_none(), "the total budget is full");
        assert!(tracker.begin(true).is_none());
        drop(private);
        assert_eq!(tracker.in_flight(), super::MAX_IN_FLIGHT - 1);
        drop(more);
        drop(public);
        assert_eq!(tracker.in_flight(), 0);
        assert!(tracker.begin(true).is_some());
    }

    #[tokio::test]
    async fn public_writes_over_the_budget_are_refused_without_spawning() {
        let (_dir, api) = api().await;
        let gate = Arc::new(Semaphore::new(0));
        let slow = {
            let gate = Arc::clone(&gate);
            move || {
                let gate = Arc::clone(&gate);
                async move {
                    let _permit = gate.acquire().await;
                }
            }
        };
        let app = Router::new()
            .route("/v1/auth/setup", post(slow))
            .route("/", post(|| async {}))
            .layer(middleware::from_fn_with_state(api.clone(), super::writes));
        let send = |uri: &'static str| {
            let app = app.clone();
            async move {
                app.oneshot(
                    Request::builder()
                        .method(Method::POST)
                        .uri(uri)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap()
            }
        };
        let mut running = Vec::new();
        for _ in 0..super::MAX_PUBLIC_IN_FLIGHT {
            let future = send("/v1/auth/setup");
            running.push(tokio::spawn(future));
        }
        for _ in 0..200 {
            if api.writes_in_flight() == super::MAX_PUBLIC_IN_FLIGHT {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(api.writes_in_flight(), super::MAX_PUBLIC_IN_FLIGHT);
        let refused = send("/v1/auth/setup").await;
        assert_eq!(refused.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(api.writes_in_flight(), super::MAX_PUBLIC_IN_FLIGHT);
        // Other routes still have their share of the write slots.
        assert_eq!(send("/").await.status(), StatusCode::OK);
        gate.add_permits(super::MAX_PUBLIC_IN_FLIGHT);
        for task in running {
            assert_eq!(task.await.unwrap().status(), StatusCode::OK);
        }
        assert_eq!(api.writes_in_flight(), 0);
    }
}
