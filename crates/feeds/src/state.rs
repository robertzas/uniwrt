//! What the mirror remembers between starts, in `<root>/.state.json`: each feed's
//! validators and times, why its last refresh failed, the names nodes fetched through the
//! mirror per feed set (kept from then on, D-147), and the last sync. Host directories can't
//! start with a dot, so `.state.json` and `.partial/` (downloads in progress) never meet
//! one.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use uniwrt_core::Timestamp;
use uniwrt_model::{facts::PackageManager, feeds::FeedSet};

use crate::{Error, source::Validators};

pub(crate) const STATE: &str = ".state.json";
pub(crate) const PARTIAL: &str = ".partial";

/// One feed's state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct FeedState {
    pub manager: PackageManager,
    #[serde(default)]
    pub validators: Validators,
    /// When upstream was last asked for the index, successfully.
    #[serde(default)]
    pub checked_at: Option<Timestamp>,
    /// When the index kept was written.
    #[serde(default)]
    pub changed_at: Option<Timestamp>,
    /// Why the last refresh failed, until one succeeds.
    #[serde(default)]
    pub error: Option<String>,
}

/// The last sync.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SyncRecord {
    pub at: Timestamp,
    /// What failed, if anything did: feeds that couldn't be refreshed, packages that couldn't
    /// be had.
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct State {
    /// By mirror path.
    #[serde(default)]
    pub feeds: BTreeMap<String, FeedState>,
    /// The names nodes fetched through the mirror, per feed set.
    #[serde(default)]
    pub requested: BTreeMap<String, BTreeSet<String>>,
    #[serde(default)]
    pub synced: Option<SyncRecord>,
}

/// The key a feed set's requested names are kept under.
pub(crate) fn set_key(set: &FeedSet) -> String {
    format!("{}/{}/{}", set.release, set.target, set.arch)
}

/// The most requested package names remembered for one feed set, and across all sets, so a node
/// (or an unauthenticated caller reaching the mirror) cannot grow `.state.json` without bound.
pub(crate) const MAX_REQUESTED_PER_SET: usize = 4096;
pub(crate) const MAX_REQUESTED_TOTAL: usize = 16384;

/// Remembers that a node asked for `name` in the feed set `key`; false when it was already
/// remembered or when a cap is full.
pub(crate) fn remember_requested(state: &mut State, key: String, name: &str) -> bool {
    let total: usize = state.requested.values().map(BTreeSet::len).sum();
    let set = state.requested.entry(key).or_default();
    if set.contains(name) {
        return false;
    }
    if set.len() >= MAX_REQUESTED_PER_SET || total >= MAX_REQUESTED_TOTAL {
        return false;
    }
    set.insert(name.to_owned());
    true
}

pub(crate) fn load(root: &Path) -> State {
    match std::fs::read(root.join(STATE)) {
        Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|err| {
            tracing::warn!("the feed mirror's state is unreadable, starting afresh: {err}");
            State::default()
        }),
        Err(_) => State::default(),
    }
}

/// Writes `state` whole through a unique temporary file renamed over the old one.
pub(crate) async fn save(root: &Path, state: &State) -> Result<(), Error> {
    let bytes = encode(state)?;
    let partial = root.join(PARTIAL);
    tokio::fs::create_dir_all(&partial)
        .await
        .map_err(|err| storage(root, &err))?;
    let mut guard = crate::partial::PartialFile::new(temp_path(root));
    if let Err(err) = tokio::fs::write(guard.path(), bytes).await {
        return Err(storage(root, &err));
    }
    if let Err(err) = tokio::fs::rename(guard.path(), root.join(STATE)).await {
        return Err(storage(root, &err));
    }
    guard.disarm();
    Ok(())
}

/// [`save`] without an async runtime, for a mirror dropped without a graceful stop.
pub(crate) fn save_sync(root: &Path, state: &State) -> Result<(), Error> {
    let bytes = encode(state)?;
    let partial = root.join(PARTIAL);
    std::fs::create_dir_all(&partial).map_err(|err| storage(root, &err))?;
    let mut guard = crate::partial::PartialFile::new(temp_path(root));
    std::fs::write(guard.path(), bytes).map_err(|err| storage(root, &err))?;
    std::fs::rename(guard.path(), root.join(STATE)).map_err(|err| storage(root, &err))?;
    guard.disarm();
    Ok(())
}

fn encode(state: &State) -> Result<Vec<u8>, Error> {
    serde_json::to_vec(state).map_err(|err| Error::Storage(err.to_string()))
}

fn temp_path(root: &Path) -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    root.join(PARTIAL).join(format!(
        "state-{}-{}.json",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ))
}

fn storage(root: &Path, err: &std::io::Error) -> Error {
    Error::Storage(format!("{}: {err}", root.display()))
}

/// A feed's directory.
pub(crate) fn feed_dir(root: &Path, mirror_path: &str) -> PathBuf {
    let mut dir = root.to_path_buf();
    dir.extend(mirror_path.split('/'));
    dir
}

#[cfg(test)]
mod tests {
    use std::{path::Path, sync::Arc};

    use super::{MAX_REQUESTED_PER_SET, State, load, remember_requested};
    use crate::{BoxFuture, Error, Fetched, Mirror, Source, Validators};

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

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_saves_keep_every_update_and_write_whole_state() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("feeds");
        let mirror = Mirror::open(
            root.clone(),
            Arc::new(NoSource),
            Arc::new(uniwrt_core::SystemClock),
        )
        .await
        .unwrap();
        let mut tasks = Vec::new();
        for i in 0..32 {
            let mirror = mirror.clone();
            tasks.push(tokio::spawn(async move {
                mirror.inner.with_state(|state| {
                    state
                        .requested
                        .entry("set".to_owned())
                        .or_default()
                        .insert(format!("p{i}"));
                });
                mirror.inner.save_state().await.unwrap();
            }));
        }
        for task in tasks {
            task.await.unwrap();
        }
        let loaded = load(&root);
        let names = loaded.requested.get("set").unwrap();
        for i in 0..32 {
            assert!(names.contains(&format!("p{i}")), "p{i} was lost");
        }
        assert_eq!(names.len(), 32);
        // No temporary state file was left behind.
        let leftovers: Vec<_> = std::fs::read_dir(root.join(super::PARTIAL))
            .unwrap()
            .flatten()
            .filter(|item| {
                item.file_name()
                    .to_str()
                    .is_some_and(|name| name.starts_with("state"))
            })
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
    }

    #[test]
    fn requested_names_are_capped_per_set_and_in_total() {
        let mut state = State::default();
        for i in 0..MAX_REQUESTED_PER_SET + 10 {
            let name = format!("package-{i}");
            let inserted = remember_requested(&mut state, "set".to_owned(), &name);
            assert_eq!(inserted, i < MAX_REQUESTED_PER_SET, "{name}");
        }
        let set = state.requested.get("set").unwrap();
        assert_eq!(set.len(), MAX_REQUESTED_PER_SET);
        assert!(!remember_requested(
            &mut state,
            "set".to_owned(),
            "package-0"
        ));
        // Another set still has room until the total cap, and a duplicate never grows the set.
        assert!(remember_requested(&mut state, "other".to_owned(), "a"));
        assert!(!remember_requested(&mut state, "other".to_owned(), "a"));
    }
}
