//! A spawned task that is aborted when its handle is dropped, so cancelling a stop future
//! cannot leave the task running detached.

use std::{
    future::Future,
    pin::Pin,
    task::{Context, Poll},
};

use tokio::task::{JoinError, JoinHandle};

/// A spawned task, aborted when its handle is dropped.
#[derive(Debug)]
pub(crate) struct AbortTask(JoinHandle<()>);

impl From<JoinHandle<()>> for AbortTask {
    fn from(handle: JoinHandle<()>) -> Self {
        Self(handle)
    }
}

impl Future for AbortTask {
    type Output = Result<(), JoinError>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        Pin::new(&mut self.0).poll(cx)
    }
}

impl Drop for AbortTask {
    fn drop(&mut self) {
        self.0.abort();
    }
}
