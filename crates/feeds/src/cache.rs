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
    let budget = inner.effective_budget();
    // Fast path: the tracked kept total is authoritative after a sweep and updated on every
    // fetch and eviction; within budget there is nothing to scan or clone.
    if inner.kept_known.load(std::sync::atomic::Ordering::Acquire) && inner.kept_bytes() <= budget {
        return;
    }
    let mut feeds = Vec::new();
    for (path, planned) in inner.planned().iter() {
        let dir = state::feed_dir(&inner.root, path);
        feeds.push((path.clone(), dir, planned.set.manager));
    }
    if feeds.is_empty() {
        return;
    }
    let mut protected: HashSet<PathBuf> = lock(&inner.active).keys().cloned().collect();
    for image in &inner.plan().images {
        if let Some(path) = crate::images::place(&inner.root, &image.url) {
            protected.insert(path);
        }
    }
    let access = lock(&inner.access).clone();
    let scanned = tokio::task::spawn_blocking(move || scan(&feeds, &access, &protected)).await;
    let Ok(mut candidates) = scanned else {
        tracing::warn!("the feed mirror cannot scan its cache to enforce the budget");
        return;
    };
    let total: u64 = candidates.iter().map(|candidate| candidate.size).sum();
    if total <= budget {
        return;
    }
    candidates.sort_by(|a, b| (a.tick, a.mtime, &a.path).cmp(&(b.tick, b.mtime, &b.path)));
    let protect = protect.map(Path::to_path_buf);
    let inner = Arc::clone(inner);
    let evicted = tokio::task::spawn_blocking(move || {
        evict(&inner, candidates, total, budget, protect.as_deref());
    })
    .await;
    if evicted.is_err() {
        tracing::warn!("the feed mirror cannot evict from its cache to enforce the budget");
    }
}

/// Evicts candidates oldest first until `total` fits `budget`. The active check and the file
/// removal happen under the active map's lock, so a concurrent `protect` either happens before
/// this check (and the file is kept) or after the removal (and the request fetches it again).
fn evict(
    inner: &Arc<Inner>,
    candidates: Vec<Candidate>,
    mut total: u64,
    budget: u64,
    protect: Option<&Path>,
) {
    for candidate in candidates {
        if total <= budget {
            break;
        }
        if protect == Some(candidate.path.as_path()) {
            continue;
        }
        let removed = {
            let active = lock(&inner.active);
            if active.contains_key(&candidate.path) {
                continue;
            }
            std::fs::remove_file(&candidate.path)
        };
        match removed {
            Ok(()) => {
                total = total.saturating_sub(candidate.size);
                lock(&inner.access).remove(&candidate.path);
                inner.remove_kept(&candidate.feed, candidate.size);
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                total = total.saturating_sub(candidate.size);
                lock(&inner.access).remove(&candidate.path);
                inner.remove_kept(&candidate.feed, candidate.size);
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

#[cfg(test)]
mod tests {
    use std::{
        collections::HashMap,
        fs,
        path::{Path, PathBuf},
        sync::Arc,
    };

    use super::{Candidate, enforce, evict};
    use crate::{
        BoxFuture, Error, Feed, Fetched, Mirror, Plan, Source, Validators,
        mirror::{Kept, lock},
    };
    use uniwrt_model::{facts::PackageManager, feeds::FeedSet};

    struct NoSource;

    impl Source for NoSource {
        fn fetch<'a>(
            &'a self,
            url: &'a str,
            _: &'a Validators,
            _: &'a Path,
            _: u64,
        ) -> BoxFuture<'a, Result<Fetched, Error>> {
            Box::pin(async move {
                Err(Error::Status {
                    url: url.to_owned(),
                    status: 404,
                })
            })
        }
    }

    #[tokio::test]
    async fn eviction_prunes_access_ticks_of_removed_and_missing_candidates() {
        let root = tempfile::tempdir().unwrap();
        let mirror = Mirror::open(
            root.path().join("feeds"),
            Arc::new(NoSource),
            Arc::new(uniwrt_core::SystemClock),
        )
        .await
        .unwrap();
        let inner = &mirror.inner;
        let dir = root.path().join("feeds").join("feed");
        fs::create_dir_all(&dir).unwrap();
        let kept = dir.join("kept.ipk");
        fs::write(&kept, b"123456789").unwrap();
        let missing = dir.join("missing.ipk");
        inner.touch(&kept);
        inner.touch(&missing);
        inner.add_kept("feed", 9);
        inner.add_kept("feed", 9);
        let candidate = |path: PathBuf, tick: u64| Candidate {
            path,
            feed: "feed".to_owned(),
            size: 9,
            tick,
            mtime: None,
        };
        // The missing candidate is tried first: its NotFound removal still forgets its access
        // tick and its kept accounting, then the kept file is evicted to satisfy the budget.
        evict(
            inner,
            vec![candidate(missing.clone(), 1), candidate(kept.clone(), 2)],
            18,
            0,
            None,
        );
        assert!(!kept.exists());
        let access = lock(&inner.access);
        assert!(!access.contains_key(&kept));
        assert!(!access.contains_key(&missing));
        assert_eq!(
            inner.kept_bytes(),
            0,
            "both were removed from the kept totals"
        );
        assert!(lock(&inner.kept).is_empty());
    }

    #[tokio::test]
    async fn enforce_uses_the_tracked_total_fast_path_and_clamps_to_free_space() {
        let root = tempfile::tempdir().unwrap();
        let mirror = Mirror::open(
            root.path().join("feeds"),
            Arc::new(NoSource),
            Arc::new(uniwrt_core::SystemClock),
        )
        .await
        .unwrap();
        let inner = &mirror.inner;
        let feed =
            Feed::parse("https://downloads.openwrt.org/releases/24.10.8/packages/x86_64/base")
                .unwrap();
        let path = feed.mirror_path();
        inner.set_plan(Plan {
            sets: vec![crate::SetPlan {
                set: FeedSet {
                    release: "24.10.8".to_owned(),
                    target: "x86/64".to_owned(),
                    arch: "x86_64".to_owned(),
                    manager: PackageManager::Opkg,
                },
                feeds: vec![feed],
                wanted: std::collections::BTreeSet::default(),
                offered: false,
            }],
            whole: false,
            images: Vec::new(),
        });
        let dir = crate::state::feed_dir(&inner.root, &path);
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("old.ipk");
        fs::write(&file, b"0123456789").unwrap();
        inner.set_kept(HashMap::from([(
            path,
            Kept {
                files: 1,
                bytes: 10,
            },
        )]));
        let free = Arc::new(std::sync::atomic::AtomicU64::new(u64::MAX / 2));
        let probe = Arc::clone(&free);
        mirror.set_free_space(move |_| Some(probe.load(std::sync::atomic::Ordering::Relaxed)));
        mirror.set_budget(100);
        // Tracked total (10) is within budget: the fast path leaves the file alone.
        enforce(inner, None).await;
        assert!(file.exists());
        // Free space drops below the reserve plus five bytes: the effective budget is 5, so
        // the slow path evicts the ten-byte file.
        free.store(
            super::super::RESERVE_BYTES + 5,
            std::sync::atomic::Ordering::Relaxed,
        );
        enforce(inner, None).await;
        assert!(!file.exists());
        assert_eq!(inner.kept_bytes(), 0);
        assert!(lock(&inner.kept).is_empty());
    }
}
