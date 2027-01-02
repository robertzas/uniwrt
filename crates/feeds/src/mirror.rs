//! [`Mirror`]: the feeds kept in a directory of the controller's, what is planned for them
//! ([`Plan`]), and what they hold ([`Mirror::status`]). The sync is in [`crate::sync`], the
//! serving in [`crate::serve`].

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

use uniwrt_core::{Clock, Timestamp};
use uniwrt_model::{
    facts::PackageManager,
    feeds::{FeedSet, FeedStatus, ImageStatus, MirrorStatus, SetStatus},
    firmware::FirmwareImage,
};

use crate::{
    Error,
    feed::Feed,
    index::{self, Index},
    source::Source,
    state::{self, PARTIAL, State},
};

/// Space kept free on the mirror's filesystem when it has a free-space provider.
pub const RESERVE_BYTES: u64 = 16 << 20;
/// How many downloads (pull-through and sync together) may run at once.
const DEFAULT_FETCH_LIMIT: usize = 8;
/// How long requested package names wait for more changes before the state is written.
const STATE_SAVE_DEBOUNCE: Duration = Duration::from_millis(100);
/// How long to wait before retrying a failed background save, doubling up to
/// [`STATE_SAVE_RETRY_MAX`].
const STATE_SAVE_RETRY_MIN: Duration = Duration::from_millis(250);
const STATE_SAVE_RETRY_MAX: Duration = Duration::from_secs(30);

/// A free-space probe for the mirror's filesystem.
pub(crate) type FreeSpace = Arc<dyn Fn(&Path) -> Option<u64> + Send + Sync>;

/// What to keep (D-147).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Plan {
    pub sets: Vec<SetPlan>,
    /// Every package of every feed (the *Keep whole feeds* setting).
    pub whole: bool,
    /// OpenWrt's own images for the upgrades on offer (M9.0c1b2).
    pub images: Vec<FirmwareImage>,
}

/// One feed set to keep: its feeds and the names wanted of them (the packages uniwrt can
/// install and those installed on its nodes); the mirror adds what nodes fetched through it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetPlan {
    pub set: FeedSet,
    pub feeds: Vec<Feed>,
    pub wanted: BTreeSet<String>,
    /// Kept for an upgrade on offer: no node runs it yet.
    pub offered: bool,
}

/// A planned feed, as serving looks it up by its mirror path.
#[derive(Debug, Clone)]
pub(crate) struct Planned {
    pub feed: Feed,
    pub set: FeedSet,
}

/// What the last sync found of a feed set.
#[derive(Debug, Clone, Default)]
pub(crate) struct SetReport {
    pub missing: Vec<String>,
    pub failed: Vec<String>,
}

/// What is kept of a feed: packages and their bytes.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Kept {
    pub files: u32,
    pub bytes: u64,
}

/// An index read, with when it was written.
pub(crate) type ReadIndex = (Option<Timestamp>, Arc<Index>);

pub(crate) struct Inner {
    pub root: PathBuf,
    pub source: Arc<dyn Source>,
    pub clock: Arc<dyn Clock>,
    pub state: Mutex<State>,
    pub plan: Mutex<Arc<Plan>>,
    /// The planned feeds by mirror path.
    pub planned: Mutex<Arc<HashMap<String, Planned>>>,
    /// The indexes read, by mirror path, with when they were written.
    pub indexes: Mutex<HashMap<String, ReadIndex>>,
    /// One lock per feed (its index) and per package file being downloaded.
    pub locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    pub sync: tokio::sync::Mutex<()>,
    /// Serializes writing `.state.json`, so a stale snapshot cannot overwrite a newer one.
    pub state_save: tokio::sync::Mutex<()>,
    /// Whether the state changed since the last successful save.
    pub state_dirty: AtomicBool,
    /// Incremented under the state lock on every change, so a save clears `state_dirty` only
    /// when nothing changed while it wrote.
    state_version: AtomicU64,
    /// Whether a background state-save task is running.
    pub state_saving: AtomicBool,
    /// The running background state-save task, aborted when the mirror drops.
    state_task: Mutex<Option<tokio::task::AbortHandle>>,
    #[cfg(test)]
    pub state_saves: AtomicU64,
    #[cfg(test)]
    pub state_failures: AtomicU64,
    #[cfg(test)]
    pub sweep_gate: Mutex<Option<(Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)>>,
    #[cfg(test)]
    pub state_save_gate: Mutex<Option<(Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)>>,
    #[cfg(test)]
    pub fetch_before_keep: Mutex<Option<Arc<tokio::sync::Notify>>>,
    pub syncing: AtomicBool,
    pub reports: Mutex<BTreeMap<FeedSet, SetReport>>,
    pub kept: Mutex<HashMap<String, Kept>>,
    /// Whether `kept` reflects a full sweep of the mirror's directory.
    pub kept_known: AtomicBool,
    /// Why the last sync couldn't keep an image, by its URL.
    pub image_errors: Mutex<BTreeMap<String, String>>,
    pub partial: AtomicU64,
    /// Total bytes of packages kept; enforced by LRU eviction in [`crate::cache`].
    pub budget: AtomicU64,
    /// Free space of the mirror's filesystem, when known.
    pub free_space: Mutex<Option<FreeSpace>>,
    /// Bytes reserved by downloads currently in progress.
    pub inflight: AtomicU64,
    /// The global limit on concurrent downloads.
    pub fetches: Mutex<Arc<tokio::sync::Semaphore>>,
    /// When each served package was last used (a monotonic tick), for LRU eviction.
    pub access: Mutex<HashMap<PathBuf, u64>>,
    pub access_tick: AtomicU64,
    /// Files a request is fetching or has just opened, with how many requests hold each;
    /// eviction leaves them alone.
    pub active: Mutex<HashMap<PathBuf, usize>>,
    /// Serializes sweeping/evicting the package cache with adding or removing a kept file, so
    /// the kept accounting cannot lose a concurrent pull-through download.
    pub keep_lock: tokio::sync::Mutex<()>,
    /// Serializes free-space reservations with the evictions that make room for them.
    pub reserve_lock: tokio::sync::Mutex<()>,
}

impl Drop for Inner {
    fn drop(&mut self) {
        let slot = self
            .state_task
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(handle) = slot.take() {
            handle.abort();
        }
        // A graceful stop flushes asynchronously before the last clone goes; if the mirror is
        // dropped with unsaved changes, write them here as a last synchronous attempt.
        if *self.state_dirty.get_mut() {
            let state = self
                .state
                .get_mut()
                .unwrap_or_else(PoisonError::into_inner)
                .clone();
            match state::save_sync(&self.root, &state) {
                Ok(()) => *self.state_dirty.get_mut() = false,
                Err(err) => tracing::warn!(%err, "cannot save the feed mirror's state as it drops"),
            }
        }
    }
}

/// A package download's hold on the free-space accounting.
pub(crate) struct DownloadReservation<'a> {
    inner: &'a Inner,
    bytes: u64,
}

impl Drop for DownloadReservation<'_> {
    fn drop(&mut self) {
        self.inner
            .inflight
            .fetch_sub(self.bytes, std::sync::atomic::Ordering::AcqRel);
    }
}

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Inner {
    pub(crate) fn guard(&self, key: String) -> Arc<tokio::sync::Mutex<()>> {
        lock(&self.locks).entry(key).or_default().clone()
    }

    /// A fresh path for a download in progress.
    pub(crate) fn partial(&self) -> PathBuf {
        let n = self.partial.fetch_add(1, Ordering::Relaxed);
        self.root.join(PARTIAL).join(n.to_string())
    }

    pub(crate) fn with_state<R>(&self, f: impl FnOnce(&mut State) -> R) -> R {
        let mut state = lock(&self.state);
        let result = f(&mut state);
        self.state_version.fetch_add(1, Ordering::AcqRel);
        self.state_dirty.store(true, Ordering::Release);
        result
    }

    pub(crate) fn state(&self) -> State {
        lock(&self.state).clone()
    }

    /// Writes the current state to `.state.json`, serialized behind the save lock so concurrent
    /// saves cannot write stale snapshots or share a temporary file.
    pub(crate) async fn save_state(&self) -> Result<(), Error> {
        let _save = self.state_save.lock().await;
        self.save_state_locked().await
    }

    /// Writes the state if it is dirty, serialized behind the save lock. Returns whether a
    /// write was attempted.
    pub(crate) async fn save_state_if_dirty(&self) -> Result<bool, Error> {
        let _save = self.state_save.lock().await;
        if !self.state_dirty.load(Ordering::Acquire) {
            return Ok(false);
        }
        self.save_state_locked().await?;
        Ok(true)
    }

    async fn save_state_locked(&self) -> Result<(), Error> {
        let (version, state) = {
            let state = lock(&self.state);
            (self.state_version.load(Ordering::Acquire), state.clone())
        };
        #[cfg(test)]
        self.state_saves.fetch_add(1, Ordering::Relaxed);
        #[cfg(test)]
        {
            let gate = lock(&self.state_save_gate).clone();
            if let Some((entered, release)) = gate {
                entered.notify_one();
                release.notified().await;
            }
        }
        state::save(&self.root, &state).await?;
        // Clear dirty only when no change happened since the snapshot; a failure above leaves
        // it set so the background task retries.
        let _state = lock(&self.state);
        if self.state_version.load(Ordering::Acquire) == version {
            self.state_dirty.store(false, Ordering::Release);
        }
        Ok(())
    }

    /// Marks the state changed and schedules one debounced background save, coalescing a burst
    /// of requests into a single whole-file write without blocking them. A failed save keeps
    /// the state dirty and retries with backoff.
    pub(crate) fn schedule_state_save(self: &Arc<Self>) {
        self.state_dirty.store(true, Ordering::Release);
        if self
            .state_saving
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        let weak = Arc::downgrade(self);
        let task = tokio::spawn(async move {
            let mut delay = STATE_SAVE_DEBOUNCE;
            loop {
                tokio::time::sleep(delay).await;
                let Some(inner) = weak.upgrade() else { break };
                if !inner.state_dirty.load(Ordering::Acquire) {
                    inner.state_saving.store(false, Ordering::Release);
                    if inner.state_dirty.load(Ordering::Acquire) {
                        if inner
                            .state_saving
                            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                            .is_err()
                        {
                            break;
                        }
                        delay = STATE_SAVE_DEBOUNCE;
                        drop(inner);
                        continue;
                    }
                    break;
                }
                match inner.save_state_if_dirty().await {
                    Ok(_) => delay = STATE_SAVE_DEBOUNCE,
                    Err(err) => {
                        #[cfg(test)]
                        inner.state_failures.fetch_add(1, Ordering::Relaxed);
                        tracing::warn!(%err, "cannot save the feed mirror's state");
                        delay = if delay < STATE_SAVE_RETRY_MIN {
                            STATE_SAVE_RETRY_MIN
                        } else {
                            (delay * 2).min(STATE_SAVE_RETRY_MAX)
                        };
                    }
                }
                if inner.state_dirty.load(Ordering::Acquire) {
                    drop(inner);
                    continue;
                }
                inner.state_saving.store(false, Ordering::Release);
                if inner.state_dirty.load(Ordering::Acquire) {
                    if inner
                        .state_saving
                        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                        .is_err()
                    {
                        break;
                    }
                    delay = STATE_SAVE_DEBOUNCE;
                    drop(inner);
                    continue;
                }
                break;
            }
        });
        *lock(&self.state_task) = Some(task.abort_handle());
    }

    pub(crate) fn plan(&self) -> Arc<Plan> {
        lock(&self.plan).clone()
    }

    pub(crate) fn set_image_errors(&self, errors: BTreeMap<String, String>) {
        *lock(&self.image_errors) = errors;
    }

    pub(crate) fn planned(&self) -> Arc<HashMap<String, Planned>> {
        lock(&self.planned).clone()
    }

    pub(crate) fn set_plan(&self, plan: Plan) {
        let mut planned = HashMap::new();
        for set in &plan.sets {
            for feed in &set.feeds {
                planned.insert(
                    feed.mirror_path(),
                    Planned {
                        feed: feed.clone(),
                        set: set.set.clone(),
                    },
                );
            }
        }
        *lock(&self.planned) = Arc::new(planned);
        *lock(&self.plan) = Arc::new(plan);
    }

    pub(crate) fn set_reports(&self, reports: BTreeMap<FeedSet, SetReport>) {
        *lock(&self.reports) = reports;
    }

    pub(crate) fn set_kept(&self, kept: HashMap<String, Kept>) {
        *lock(&self.kept) = kept;
        self.kept_known
            .store(true, std::sync::atomic::Ordering::Release);
    }

    /// The package bytes the mirror tracks as kept.
    pub(crate) fn kept_bytes(&self) -> u64 {
        lock(&self.kept).values().map(|kept| kept.bytes).sum()
    }

    pub(crate) fn set_free_space(
        &self,
        provider: impl Fn(&Path) -> Option<u64> + Send + Sync + 'static,
    ) {
        *lock(&self.free_space) = Some(Arc::new(provider));
    }

    /// The currently available bytes on the mirror's filesystem, when a provider is set.
    pub(crate) fn free_space(&self) -> Option<u64> {
        let provider = lock(&self.free_space).clone()?;
        provider(&self.root)
    }

    /// The package budget in force: the configured one clamped so that the packages kept plus
    /// the free space beyond the reserve limit the cache total (`kept + free - reserve`), when
    /// free space is known. Free space already excludes the kept packages, so this is the total
    /// bytes the kept packages may reach without crossing the reserve.
    pub(crate) fn effective_budget(&self) -> u64 {
        let configured = self.budget.load(std::sync::atomic::Ordering::Relaxed);
        match self.free_space() {
            Some(free) => configured.min(
                self.kept_bytes()
                    .saturating_add(free)
                    .saturating_sub(RESERVE_BYTES),
            ),
            None => configured,
        }
    }

    pub(crate) fn set_fetch_limit(&self, limit: usize) {
        *lock(&self.fetches) = Arc::new(tokio::sync::Semaphore::new(limit.max(1)));
    }

    /// One of the global download permits.
    pub(crate) async fn acquire_fetch(&self) -> Option<tokio::sync::OwnedSemaphorePermit> {
        let semaphore = lock(&self.fetches).clone();
        semaphore.acquire_owned().await.ok()
    }

    /// Reserves `bytes` of free space and package budget for a package download, evicting the
    /// least recently used packages when needed so the download fits and the reserve stays free.
    pub(crate) async fn reserve_download_evicting(
        self: &Arc<Self>,
        bytes: u64,
        protect: Option<&Path>,
    ) -> Result<DownloadReservation<'_>, String> {
        self.reserve_evicting(bytes, protect, true).await
    }

    /// Reserves `bytes` of free space for an image or index download (not counted in the package
    /// budget), evicting packages when needed to make room.
    pub(crate) async fn reserve_space_evicting(
        self: &Arc<Self>,
        bytes: u64,
        protect: Option<&Path>,
    ) -> Result<DownloadReservation<'_>, String> {
        self.reserve_evicting(bytes, protect, false).await
    }

    async fn reserve_evicting(
        self: &Arc<Self>,
        bytes: u64,
        protect: Option<&Path>,
        budgeted: bool,
    ) -> Result<DownloadReservation<'_>, String> {
        let _lock = self.reserve_lock.lock().await;
        let initial_free = self.free_space();
        let mut reclaimed = 0u64;
        loop {
            let configured = self.budget.load(std::sync::atomic::Ordering::Relaxed);
            if budgeted && bytes > configured {
                return Err(format!(
                    "the package is larger than the feed mirror's cache budget ({bytes}, {configured} bytes)"
                ));
            }
            let reserved = self.inflight.load(std::sync::atomic::Ordering::Acquire);
            let observed = self.free_space();
            let free = match (initial_free, observed) {
                (Some(start), Some(now)) => Some(now.max(start.saturating_add(reclaimed))),
                (Some(start), None) => Some(start.saturating_add(reclaimed)),
                (None, _) => None,
            };
            let need = match free {
                Some(free) => RESERVE_BYTES
                    .saturating_add(reserved)
                    .saturating_add(bytes)
                    .saturating_sub(free),
                None => 0,
            };
            if need > 0 {
                let freed = crate::cache::reclaim(self, protect, need).await;
                if freed == 0 {
                    return Err(format!(
                        "the feed mirror has no room for the download ({bytes} bytes needed)"
                    ));
                }
                reclaimed = reclaimed.saturating_add(freed);
                continue;
            }
            if self
                .inflight
                .compare_exchange(
                    reserved,
                    reserved.saturating_add(bytes),
                    std::sync::atomic::Ordering::AcqRel,
                    std::sync::atomic::Ordering::Acquire,
                )
                .is_ok()
            {
                return Ok(DownloadReservation { inner: self, bytes });
            }
        }
    }

    pub(crate) fn add_kept(&self, mirror_path: &str, bytes: u64) {
        let mut kept = lock(&self.kept);
        let entry = kept.entry(mirror_path.to_owned()).or_default();
        entry.files += 1;
        entry.bytes += bytes;
    }

    /// Notes that `path` was just used, so LRU eviction keeps it longer than colder files.
    pub(crate) fn touch(&self, path: &Path) {
        let tick = self.access_tick.fetch_add(1, Ordering::Relaxed) + 1;
        lock(&self.access).insert(path.to_path_buf(), tick);
    }

    /// Protects `path` from eviction while a request fetches and opens it. The protection is
    /// refcounted: concurrent same-path requests each hold it until they have opened it.
    pub(crate) fn protect(&self, path: &Path) {
        *lock(&self.active).entry(path.to_path_buf()).or_insert(0) += 1;
    }

    pub(crate) fn unprotect(&self, path: &Path) {
        let mut active = lock(&self.active);
        if let Some(count) = active.get_mut(path) {
            if *count <= 1 {
                active.remove(path);
            } else {
                *count -= 1;
            }
        }
    }

    /// Whether any request currently protects `path`.
    #[cfg(test)]
    pub(crate) fn is_protected(&self, path: &Path) -> bool {
        lock(&self.active).contains_key(path)
    }

    /// Forgets access ticks of files removed from the cache.
    pub(crate) fn forget_access(&self, paths: &[PathBuf]) {
        let mut access = lock(&self.access);
        for path in paths {
            access.remove(path);
        }
    }

    /// Drops one evicted package from what the status reports.
    pub(crate) fn remove_kept(&self, mirror_path: &str, bytes: u64) {
        let mut kept = lock(&self.kept);
        if let Some(entry) = kept.get_mut(mirror_path) {
            entry.files = entry.files.saturating_sub(1);
            entry.bytes = entry.bytes.saturating_sub(bytes);
            if entry.files == 0 {
                kept.remove(mirror_path);
            }
        }
    }

    /// The feed's index, read from disk when it changed since it was last read.
    pub(crate) async fn index(
        &self,
        mirror_path: &str,
        manager: PackageManager,
    ) -> Option<Arc<Index>> {
        let changed = lock(&self.state)
            .feeds
            .get(mirror_path)
            .and_then(|feed| feed.changed_at);
        if let Some((at, index)) = lock(&self.indexes).get(mirror_path)
            && *at == changed
        {
            return Some(index.clone());
        }
        let path = state::feed_dir(&self.root, mirror_path).join(index::files(manager)[0]);
        let read = tokio::task::spawn_blocking(move || {
            std::fs::read(&path)
                .ok()
                .and_then(|bytes| index::parse(manager, &bytes).ok())
        })
        .await
        .ok()
        .flatten()?;
        let read = Arc::new(read);
        lock(&self.indexes).insert(mirror_path.to_owned(), (changed, read.clone()));
        Some(read)
    }

    pub(crate) fn remember(&self, mirror_path: &str, changed: Option<Timestamp>, index: Index) {
        lock(&self.indexes).insert(mirror_path.to_owned(), (changed, Arc::new(index)));
    }
}

/// The feeds kept in a directory of the controller's.
#[derive(Clone)]
pub struct Mirror {
    pub(crate) inner: Arc<Inner>,
}

impl Mirror {
    /// Opens the mirror in `root` (made if missing; downloads a previous run left unfinished
    /// are removed). Nothing is served until a [`Plan`] is given ([`Mirror::sync`]).
    pub async fn open(
        root: PathBuf,
        source: Arc<dyn Source>,
        clock: Arc<dyn Clock>,
    ) -> Result<Self, Error> {
        let partial = root.join(PARTIAL);
        let storage = |err: std::io::Error| Error::Storage(format!("{}: {err}", root.display()));
        let _ = tokio::fs::remove_dir_all(&partial).await;
        tokio::fs::create_dir_all(&partial).await.map_err(storage)?;
        let state = state::load(&root);
        Ok(Self {
            inner: Arc::new(Inner {
                root,
                source,
                clock,
                state: Mutex::new(state),
                plan: Mutex::default(),
                planned: Mutex::default(),
                indexes: Mutex::default(),
                locks: Mutex::default(),
                sync: tokio::sync::Mutex::new(()),
                state_save: tokio::sync::Mutex::new(()),
                state_dirty: AtomicBool::new(false),
                state_version: AtomicU64::new(0),
                state_saving: AtomicBool::new(false),
                state_task: Mutex::default(),
                #[cfg(test)]
                state_saves: AtomicU64::new(0),
                #[cfg(test)]
                state_failures: AtomicU64::new(0),
                #[cfg(test)]
                sweep_gate: Mutex::default(),
                #[cfg(test)]
                state_save_gate: Mutex::default(),
                #[cfg(test)]
                fetch_before_keep: Mutex::default(),
                syncing: AtomicBool::new(false),
                reports: Mutex::default(),
                kept: Mutex::default(),
                kept_known: AtomicBool::new(false),
                image_errors: Mutex::default(),
                partial: AtomicU64::new(0),
                budget: AtomicU64::new(crate::cache::DEFAULT_BUDGET_BYTES),
                free_space: Mutex::default(),
                inflight: AtomicU64::new(0),
                fetches: Mutex::new(Arc::new(tokio::sync::Semaphore::new(DEFAULT_FETCH_LIMIT))),
                access: Mutex::default(),
                access_tick: AtomicU64::new(0),
                active: Mutex::default(),
                keep_lock: tokio::sync::Mutex::new(()),
                reserve_lock: tokio::sync::Mutex::new(()),
            }),
        })
    }

    pub fn root(&self) -> &Path {
        &self.inner.root
    }

    /// The most bytes of packages the mirror keeps; LRU eviction enforces it as packages are
    /// fetched and served. Defaults to [`crate::cache::DEFAULT_BUDGET_BYTES`].
    pub fn budget(&self) -> u64 {
        self.inner.budget.load(Ordering::Relaxed)
    }

    /// Changes the package cache budget (at least one byte); enforced on the next fetch.
    pub fn set_budget(&self, bytes: u64) {
        self.inner.budget.store(bytes.max(1), Ordering::Relaxed);
    }

    /// Changes how many downloads may run at once (at least one); enforced on the next fetch.
    pub fn set_fetch_limit(&self, limit: usize) {
        self.inner.set_fetch_limit(limit);
    }

    /// Writes pending state to `.state.json` now (for a graceful stop); a failure leaves it
    /// dirty so a later background retry can persist it.
    pub async fn flush_state(&self) -> Result<(), Error> {
        self.inner.save_state_if_dirty().await.map(|_| ())
    }

    /// Sets how the mirror reads the free space of its filesystem, so downloads can keep
    /// [`RESERVE_BYTES`] free and the effective budget can be clamped to it.
    pub fn set_free_space(&self, provider: impl Fn(&Path) -> Option<u64> + Send + Sync + 'static) {
        self.inner.set_free_space(provider);
    }

    /// What the mirror holds of the plan last given.
    pub fn status(&self) -> MirrorStatus {
        let inner = &self.inner;
        let plan = lock(&inner.plan).clone();
        let state = inner.state();
        let reports = lock(&inner.reports).clone();
        let kept = lock(&inner.kept).clone();
        let indexes = lock(&inner.indexes).clone();
        let mut total = 0;
        let sets = plan
            .sets
            .iter()
            .map(|set| {
                let feeds: Vec<FeedStatus> = set
                    .feeds
                    .iter()
                    .map(|feed| {
                        let path = feed.mirror_path();
                        let own = state.feeds.get(&path);
                        let held = kept.get(&path).copied().unwrap_or_default();
                        FeedStatus {
                            url: feed.url(),
                            index_at: own.and_then(|feed| feed.changed_at),
                            checked_at: own.and_then(|feed| feed.checked_at),
                            error: own.and_then(|feed| feed.error.clone()),
                            listed: indexes.get(&path).map_or(0, |(_, index)| {
                                u32::try_from(index.entries.len()).unwrap_or(u32::MAX)
                            }),
                            kept: held.files,
                            bytes: held.bytes,
                        }
                    })
                    .collect();
                let report = reports.get(&set.set).cloned().unwrap_or_default();
                let bytes = feeds.iter().map(|feed| feed.bytes).sum();
                total += bytes;
                SetStatus {
                    set: set.set.clone(),
                    kept: feeds.iter().map(|feed| feed.kept).sum(),
                    bytes,
                    feeds,
                    missing: report.missing,
                    failed: report.failed,
                    offered: set.offered,
                }
            })
            .collect();
        let errors = lock(&inner.image_errors).clone();
        let images = plan
            .images
            .iter()
            .map(|image| {
                let kept = self.image(image).is_some();
                if kept {
                    total += image.size_bytes.unwrap_or(0);
                }
                ImageStatus {
                    url: image.url.clone(),
                    name: image.name.clone(),
                    bytes: image.size_bytes,
                    kept,
                    error: errors.get(&image.url).cloned(),
                }
            })
            .collect();
        MirrorStatus {
            sets,
            images,
            bytes: total,
            synced_at: state.synced.as_ref().map(|sync| sync.at),
            sync_error: state.synced.and_then(|sync| sync.error),
            syncing: inner.syncing.load(Ordering::Relaxed),
        }
    }
}
