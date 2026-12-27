//! Serving the mirror to nodes (D-147): a planned feed's index (refreshed first when upstream
//! was last asked over an hour ago and answers within 30 s; else the copy kept), or a package
//! its index lists: kept, or downloaded now, checked, kept and remembered as wanted (pull
//! through). Nothing else is served, so the mirror is no proxy to anywhere else.

use std::{path::Path, time::Duration};

use crate::{
    feed::valid_segment,
    index,
    mirror::Mirror,
    state,
    sync::{fetch_package, refresh_index},
};

/// How long an index is served without asking upstream again.
const FRESH: Duration = Duration::from_hours(1);
/// How long a node's request waits for upstream's index.
const ASK: Duration = Duration::from_secs(30);

/// A file to send: open, so a refresh or sweep after this doesn't change what is sent.
#[derive(Debug)]
pub struct Served {
    pub file: tokio::fs::File,
    pub len: u64,
}

/// Why a request isn't served.
#[derive(Debug, thiserror::Error)]
pub enum ServeError {
    #[error("not in the feed mirror")]
    NotFound,
    #[error("{0}")]
    Unavailable(String),
}

impl Mirror {
    /// The file at `path` (below `/feeds/`: a planned feed's mirror path, then a file).
    pub async fn serve(&self, path: &str) -> Result<Served, ServeError> {
        let inner = &self.inner;
        let (dir, file) = path.rsplit_once('/').ok_or(ServeError::NotFound)?;
        if !valid_segment(file) {
            return Err(ServeError::NotFound);
        }
        let planned = inner.planned();
        let planned = planned.get(dir).ok_or(ServeError::NotFound)?;
        let manager = planned.set.manager;
        let files = index::files(manager);
        let dest = state::feed_dir(&inner.root, dir).join(file);
        if files.contains(&file) {
            if file == files[0] {
                let checked = inner
                    .state()
                    .feeds
                    .get(dir)
                    .and_then(|feed| feed.checked_at);
                let now = inner.clock.now();
                let stale = checked.is_none_or(|at| now.saturating_duration_since(at) > FRESH);
                if stale {
                    let _ = tokio::time::timeout(ASK, refresh_index(inner, &planned.feed, manager))
                        .await;
                }
            }
            let guard = inner.guard(format!("feed:{dir}"));
            let _held = guard.lock().await;
            return open_protected(inner, &dest).await;
        }
        if let Ok(served) = open_protected(inner, &dest).await {
            return Ok(served);
        }
        let index = inner
            .index(dir, manager)
            .await
            .ok_or_else(|| ServeError::Unavailable("the feed's index isn't kept yet".to_owned()))?;
        let entry = index
            .entries
            .iter()
            .find(|entry| entry.file == file)
            .ok_or(ServeError::NotFound)?;
        if entry.size > inner.effective_budget() {
            return Err(ServeError::Unavailable(
                "the package is larger than the feed mirror's cache budget".to_owned(),
            ));
        }
        let key = state::set_key(&planned.set);
        let new = inner.with_state(|state| state::remember_requested(state, key, &entry.name));
        if new && let Err(err) = inner.save_state().await {
            tracing::warn!(%err, "cannot save the feed mirror's state");
        }
        // Keep the fetched file from another request's eviction until this one has opened it.
        // The protection is refcounted, and retrying a NotFound once after fetching covers a
        // concurrent eviction that completed just before the protection took hold.
        let protection = Protection::new(inner, &dest);
        let opened = async {
            fetch_package(inner, &planned.feed, entry)
                .await
                .map_err(ServeError::Unavailable)?;
            match open(&dest).await {
                Err(ServeError::NotFound) => {
                    fetch_package(inner, &planned.feed, entry)
                        .await
                        .map_err(ServeError::Unavailable)?;
                    open(&dest).await
                }
                other => other,
            }
        }
        .await;
        if opened.is_ok() {
            inner.touch(&dest);
        }
        drop(protection);
        let served = opened?;
        crate::cache::enforce(inner, Some(&dest)).await;
        Ok(served)
    }
}

/// Holds a path's eviction protection until dropped, including on a cancelled request.
struct Protection<'a> {
    inner: &'a crate::mirror::Inner,
    path: &'a Path,
}

impl<'a> Protection<'a> {
    fn new(inner: &'a crate::mirror::Inner, path: &'a Path) -> Self {
        inner.protect(path);
        Self { inner, path }
    }
}

impl Drop for Protection<'_> {
    fn drop(&mut self) {
        self.inner.unprotect(self.path);
    }
}

/// Opens `path` while holding its eviction protection, so another request's `enforce` cannot
/// remove it between the protection check and the open. Records the LRU access tick on success.
async fn open_protected(inner: &crate::mirror::Inner, path: &Path) -> Result<Served, ServeError> {
    let _protection = Protection::new(inner, path);
    let opened = open(path).await;
    if opened.is_ok() {
        inner.touch(path);
    }
    opened
}

async fn open(path: &Path) -> Result<Served, ServeError> {
    let file = tokio::fs::File::open(path)
        .await
        .map_err(|_| ServeError::NotFound)?;
    let len = file
        .metadata()
        .await
        .map_err(|err| ServeError::Unavailable(err.to_string()))?
        .len();
    Ok(Served { file, len })
}
