//! The mirror's package cache budget, enforced by evicting the least recently used package.
//! Indexes and official images are kept separately and are not evicted; packages are the
//! pull-through cache an unauthenticated node request can grow.

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::Arc,
    time::SystemTime,
};

use uniwrt_model::facts::PackageManager;

use crate::{
    index,
    mirror::{Inner, lock},
    state,
};

/// The default total package budget: enough for a few feed sets without letting pull-through
/// fill a small controller's storage. Configurable through [`crate::Mirror::set_budget`].
pub const DEFAULT_BUDGET_BYTES: u64 = 3 << 30;

/// Evicts the least recently used packages until the total package bytes are within the
/// configured budget. `protect` is the file being served now, which is never evicted.
pub(crate) async fn enforce(inner: &Arc<Inner>, protect: Option<&Path>) {
    let budget = inner.budget.load(std::sync::atomic::Ordering::Relaxed);
    let mut feeds = Vec::new();
    for (path, planned) in inner.planned().iter() {
        let dir = state::feed_dir(&inner.root, path);
        feeds.push((path.clone(), dir, planned.set.manager));
    }
    if feeds.is_empty() {
        return;
    }
    let mut protected = lock(&inner.active).clone();
    for image in &inner.plan().images {
        if let Some(path) = crate::images::place(&inner.root, &image.url) {
            protected.insert(path);
        }
    }
    let access = lock(&inner.access).clone();
    let scanned = tokio::task::spawn_blocking(move || scan(&feeds, &access, &protected)).await;
    let Ok(candidates) = scanned else {
        tracing::warn!("the feed mirror cannot scan its cache to enforce the budget");
        return;
    };
    let mut total: u64 = candidates.iter().map(|candidate| candidate.size).sum();
    if total <= budget {
        return;
    }
    let mut candidates = candidates;
    candidates.sort_by(|a, b| (a.tick, a.mtime, &a.path).cmp(&(b.tick, b.mtime, &b.path)));
    for candidate in candidates {
        if total <= budget {
            break;
        }
        if protect.is_some_and(|protect| protect == candidate.path)
            || lock(&inner.active).contains(&candidate.path)
        {
            continue;
        }
        match tokio::fs::remove_file(&candidate.path).await {
            Ok(()) => {
                total = total.saturating_sub(candidate.size);
                lock(&inner.access).remove(&candidate.path);
                inner.remove_kept(&candidate.feed, candidate.size);
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                total = total.saturating_sub(candidate.size);
                lock(&inner.access).remove(&candidate.path);
            }
            Err(err) => {
                tracing::warn!(
                    path = %candidate.path.display(),
                    %err,
                    "cannot evict a package from the feed mirror"
                );
            }
        }
    }
}

struct Candidate {
    path: PathBuf,
    feed: String,
    size: u64,
    tick: u64,
    mtime: Option<SystemTime>,
}

fn scan(
    feeds: &[(String, PathBuf, PackageManager)],
    access: &HashMap<PathBuf, u64>,
    protected_images: &HashSet<PathBuf>,
) -> Vec<Candidate> {
    let mut candidates = Vec::new();
    for (feed, dir, manager) in feeds {
        let Ok(read) = std::fs::read_dir(dir) else {
            continue;
        };
        let index_files = index::files(*manager);
        for item in read.flatten() {
            let path = item.path();
            let name = item.file_name();
            let Some(name) = name.to_str() else { continue };
            if index_files.contains(&name) || protected_images.contains(&path) {
                continue;
            }
            let Ok(meta) = item.metadata() else { continue };
            if !meta.is_file() {
                continue;
            }
            candidates.push(Candidate {
                tick: access.get(&path).copied().unwrap_or(0),
                mtime: meta.modified().ok(),
                path: path.clone(),
                feed: feed.clone(),
                size: meta.len(),
            });
        }
    }
    candidates
}
