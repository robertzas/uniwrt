//! The mirror against a fake upstream: an opkg feed made up per test.

use std::{
    collections::{BTreeSet, HashMap},
    fmt::Write as _,
    io::Write as _,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    time::Duration,
};

use flate2::{Compression, write::GzEncoder};
use sha2::{Digest as _, Sha256};
use tokio::io::AsyncReadExt as _;
use uniwrt_core::{ManualClock, Timestamp};
use uniwrt_model::{facts::PackageManager, feeds::FeedSet};

use crate::{
    BoxFuture, Error, Feed, Fetched, Mirror, Plan, ServeError, SetPlan, Source, Validators,
    index::hex,
};

const BASE: &str = "https://downloads.openwrt.org/releases/24.10.8/packages/x86_64/base";
const PATH: &str = "downloads.openwrt.org/releases/24.10.8/packages/x86_64/base";

/// Upstream: files by URL, each with an `ETag`; down when told.
#[derive(Default)]
struct Upstream {
    files: Mutex<HashMap<String, (Vec<u8>, String)>>,
    down: AtomicBool,
    asked: Mutex<Vec<String>>,
    /// Delay each fetch by this many milliseconds, for concurrency tests.
    delay: AtomicU64,
    /// Write partial bytes to `dest` before the delay, for cancelled-download tests.
    partial_first: AtomicBool,
    active: AtomicUsize,
    max_active: AtomicUsize,
}

impl Upstream {
    fn put(&self, url: &str, body: &[u8]) {
        let etag = format!("\"{}\"", hex(&Sha256::digest(body)));
        self.files
            .lock()
            .unwrap()
            .insert(url.to_owned(), (body.to_vec(), etag));
    }

    fn asked(&self, file: &str) -> usize {
        let url = format!("{BASE}/{file}");
        self.asked
            .lock()
            .unwrap()
            .iter()
            .filter(|u| **u == url)
            .count()
    }

    /// Publishes a feed of `packages` (name, version, depends, contents); `lie` names a
    /// package whose index entry gives another hash.
    fn publish(&self, packages: &[(&str, &str, &str, &[u8])], lie: Option<&str>) {
        let mut text = String::new();
        for (name, version, depends, body) in packages {
            let file = format!("{name}_{version}_x86_64.ipk");
            let hash = if lie == Some(name) {
                Sha256::digest(b"something else")
            } else {
                Sha256::digest(body)
            };
            let _ = write!(
                text,
                "Package: {name}\nVersion: {version}\nDepends: {depends}\nFilename: {file}\nSize: {}\nSHA256sum: {}\nDescription: {name}\n continued\n\n",
                body.len(),
                hex(&hash)
            );
            self.put(&format!("{BASE}/{file}"), body);
        }
        let mut gz = GzEncoder::new(Vec::new(), Compression::default());
        gz.write_all(text.as_bytes()).unwrap();
        let gz = gz.finish().unwrap();
        self.put(&format!("{BASE}/Packages.sig"), &Sha256::digest(&gz));
        self.put(&format!("{BASE}/Packages.gz"), &gz);
    }
}

impl Source for Upstream {
    fn fetch<'a>(
        &'a self,
        url: &'a str,
        validators: &'a Validators,
        dest: &'a Path,
        max: u64,
    ) -> BoxFuture<'a, Result<Fetched, Error>> {
        Box::pin(async move {
            self.asked.lock().unwrap().push(url.to_owned());
            let delay = self.delay.load(Ordering::Relaxed);
            if delay > 0 {
                let active = self.active.fetch_add(1, Ordering::AcqRel) + 1;
                self.max_active.fetch_max(active, Ordering::AcqRel);
                if self.partial_first.load(Ordering::Relaxed) {
                    tokio::fs::write(dest, b"partial").await.unwrap();
                }
                tokio::time::sleep(Duration::from_millis(delay)).await;
                self.active.fetch_sub(1, Ordering::AcqRel);
            }
            if self.down.load(Ordering::Relaxed) {
                return Err(Error::Unreachable {
                    url: url.to_owned(),
                    why: "no route to host".to_owned(),
                });
            }
            let found = self.files.lock().unwrap().get(url).cloned();
            let Some((body, etag)) = found else {
                return Err(Error::Status {
                    url: url.to_owned(),
                    status: 404,
                });
            };
            if validators.etag.as_deref() == Some(etag.as_str()) {
                return Ok(Fetched::NotModified);
            }
            if body.len() as u64 > max {
                return Err(Error::TooLarge {
                    url: url.to_owned(),
                    max_mib: max >> 20,
                });
            }
            tokio::fs::write(dest, &body).await.unwrap();
            Ok(Fetched::Written {
                bytes: body.len() as u64,
                validators: Validators {
                    etag: Some(etag),
                    last_modified: None,
                },
            })
        })
    }
}

struct Harness {
    root: std::path::PathBuf,
    upstream: Arc<Upstream>,
    clock: ManualClock,
    mirror: Mirror,
    _dir: tempfile::TempDir,
}

async fn harness() -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("feeds");
    let upstream = Arc::new(Upstream::default());
    let clock = ManualClock::new(Timestamp::from_unix_secs(1_800_000_000));
    let mirror = Mirror::open(root.clone(), upstream.clone(), Arc::new(clock.clone()))
        .await
        .unwrap();
    Harness {
        root,
        upstream,
        clock,
        mirror,
        _dir: dir,
    }
}

fn set() -> FeedSet {
    FeedSet {
        release: "24.10.8".to_owned(),
        target: "x86/64".to_owned(),
        arch: "x86_64".to_owned(),
        manager: PackageManager::Opkg,
    }
}

fn plan(wanted: &[&str]) -> Plan {
    Plan {
        sets: vec![SetPlan {
            set: set(),
            feeds: vec![Feed::parse(BASE).unwrap()],
            wanted: wanted.iter().map(|&name| name.to_owned()).collect(),
            offered: false,
        }],
        whole: false,
        images: Vec::new(),
    }
}

fn kept(root: &Path) -> BTreeSet<String> {
    std::fs::read_dir(root.join(PATH)).map_or_else(
        |_| BTreeSet::new(),
        |read| {
            read.flatten()
                .map(|item| item.file_name().to_string_lossy().into_owned())
                .collect()
        },
    )
}

async fn body(mirror: &Mirror, file: &str) -> Result<Vec<u8>, ServeError> {
    let mut served = mirror.serve(&format!("{PATH}/{file}")).await?;
    let mut out = Vec::new();
    served.file.read_to_end(&mut out).await.unwrap();
    assert_eq!(out.len() as u64, served.len);
    Ok(out)
}

const FEED: &[(&str, &str, &str, &[u8])] = &[
    ("a", "1", "libc, b (>= 1)", b"package a"),
    ("b", "1", "libc", b"package b"),
    ("c", "1", "libc", b"package c"),
];

#[tokio::test]
async fn an_apk_feed_round_trips_through_the_mirror() {
    let h = harness().await;
    let apk = "https://downloads.openwrt.org/releases/25.12.6/packages/x86_64/base";
    let mut entries = Vec::new();
    for (name, depends, data) in [("a", "b", &b"package a"[..]), ("b", "", b"package b")] {
        let (file, hash) = crate::index::adb::package(name, "1-r1", data).unwrap();
        entries.push(crate::index::Entry {
            name: name.to_owned(),
            version: "1-r1".to_owned(),
            file: format!("{name}-1-r1.apk"),
            size: file.len() as u64,
            check: Some(crate::index::Check::ApkControl(hash)),
            depends: (!depends.is_empty())
                .then(|| vec![depends.to_owned()])
                .into_iter()
                .collect(),
            provides: Vec::new(),
        });
        h.upstream.put(&format!("{apk}/{name}-1-r1.apk"), &file);
    }
    let index = crate::index::Index::new(entries);
    h.upstream.put(
        &format!("{apk}/packages.adb"),
        &crate::index::adb::write(&index).unwrap(),
    );
    let mut plan = plan(&["a"]);
    plan.sets[0].set.release = "25.12.6".to_owned();
    plan.sets[0].set.manager = PackageManager::Apk;
    plan.sets[0].feeds = vec![Feed::parse(&format!("{apk}/packages.adb")).unwrap()];
    h.mirror.sync(plan, true).await.unwrap();
    let status = h.mirror.status();
    assert!(status.sync_error.is_none(), "{status:?}");
    assert_eq!(
        (status.sets[0].kept, status.sets[0].feeds[0].listed),
        (2, 2)
    );
    let path = "downloads.openwrt.org/releases/25.12.6/packages/x86_64/base";
    let mut served = h.mirror.serve(&format!("{path}/a-1-r1.apk")).await.unwrap();
    let mut out = Vec::new();
    served.file.read_to_end(&mut out).await.unwrap();
    assert_eq!(out.len() as u64, index.entries[0].size);
    assert!(
        h.mirror
            .serve(&format!("{path}/packages.adb"))
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn a_sync_keeps_what_is_wanted_with_its_dependencies_and_serves_it() {
    let h = harness().await;
    h.upstream.publish(FEED, None);
    h.mirror.sync(plan(&["a"]), true).await.unwrap();
    let old_a = h.root.join(PATH).join("a_1_x86_64.ipk");
    assert_eq!(
        kept(&h.root),
        BTreeSet::from(
            [
                "Packages.gz",
                "Packages.sig",
                "a_1_x86_64.ipk",
                "b_1_x86_64.ipk"
            ]
            .map(String::from)
        )
    );
    let status = h.mirror.status();
    assert_eq!(status.sets[0].kept, 2);
    assert_eq!(status.sets[0].feeds[0].listed, 3);
    assert_eq!(status.bytes, 18);
    assert!(status.sync_error.is_none(), "{status:?}");
    assert_eq!(
        body(&h.mirror, "a_1_x86_64.ipk").await.unwrap(),
        b"package a"
    );
    assert!(
        crate::mirror::lock(&h.mirror.inner.access).contains_key(&old_a),
        "serving records the access tick"
    );
    let sig = body(&h.mirror, "Packages.sig").await.unwrap();
    assert_eq!(sig.len(), 32);

    // A package nobody wanted yet comes through, and is wanted from then on.
    assert_eq!(
        body(&h.mirror, "c_1_x86_64.ipk").await.unwrap(),
        b"package c"
    );
    assert_eq!(h.mirror.status().sets[0].kept, 3);

    // A new index: the newest versions follow, the old ones go.
    h.upstream.publish(
        &[
            ("a", "2", "libc, b", b"package a, 2"),
            ("b", "1", "libc", b"package b"),
            ("c", "2", "libc", b"package c, 2"),
        ],
        None,
    );
    h.mirror.sync(plan(&["a"]), true).await.unwrap();
    assert!(!old_a.exists(), "the sweep removed the old package");
    assert!(
        !crate::mirror::lock(&h.mirror.inner.access).contains_key(&old_a),
        "the sweep pruned its access tick"
    );
    assert_eq!(
        kept(&h.root),
        BTreeSet::from(
            [
                "Packages.gz",
                "Packages.sig",
                "a_2_x86_64.ipk",
                "b_1_x86_64.ipk",
                "c_2_x86_64.ipk"
            ]
            .map(String::from)
        )
    );
    // Unchanged files weren't downloaded again.
    assert_eq!(h.upstream.asked("b_1_x86_64.ipk"), 1);
}

#[tokio::test]
async fn corrupted_kept_packages_are_repaired_and_unindexed_files_are_not_served() {
    let h = harness().await;
    h.upstream.publish(FEED, None);
    h.mirror.sync(plan(&["a"]), true).await.unwrap();
    let dir = h.root.join(PATH);

    // A same-size corrupted file fails its hash check and is fetched again when served.
    let a = dir.join("a_1_x86_64.ipk");
    std::fs::write(&a, vec![b'x'; b"package a".len()]).unwrap();
    let asked = h.upstream.asked("a_1_x86_64.ipk");
    assert_eq!(
        body(&h.mirror, "a_1_x86_64.ipk").await.unwrap(),
        b"package a"
    );
    assert_eq!(h.upstream.asked("a_1_x86_64.ipk"), asked + 1);
    assert_eq!(std::fs::read(&a).unwrap(), b"package a");

    // A sync revalidates the files it already keeps, repairing a corrupted one too.
    let b = dir.join("b_1_x86_64.ipk");
    std::fs::write(&b, vec![b'x'; b"package b".len()]).unwrap();
    let asked = h.upstream.asked("b_1_x86_64.ipk");
    h.mirror.sync(plan(&["a"]), false).await.unwrap();
    assert_eq!(h.upstream.asked("b_1_x86_64.ipk"), asked + 1);
    assert_eq!(std::fs::read(&b).unwrap(), b"package b");
    let status = h.mirror.status();
    assert_eq!((status.sets[0].kept, status.bytes), (2, 18));

    // A file under a planned feed that the index doesn't list is never served.
    let extra = dir.join("leftover_1_x86_64.ipk");
    std::fs::write(&extra, b"leftover").unwrap();
    assert!(matches!(
        body(&h.mirror, "leftover_1_x86_64.ipk").await,
        Err(ServeError::NotFound)
    ));
    assert!(extra.exists());
}

#[tokio::test]
async fn a_package_that_doesn_t_match_its_index_is_never_kept() {
    let h = harness().await;
    h.upstream.publish(FEED, Some("b"));
    h.mirror.sync(plan(&["a"]), true).await.unwrap();
    assert!(!kept(&h.root).contains("b_1_x86_64.ipk"));
    let status = h.mirror.status();
    assert!(status.sets[0].failed[0].contains("b 1"), "{status:?}");
    assert!(status.sync_error.unwrap().contains("couldn't be had"));
    assert!(matches!(
        body(&h.mirror, "b_1_x86_64.ipk").await,
        Err(ServeError::Unavailable(why)) if why.contains("hash")
    ));
    // Nothing half-written stays behind.
    assert_eq!(
        std::fs::read_dir(h.root.join(".partial")).unwrap().count(),
        0
    );
}

#[tokio::test]
async fn offline_the_copies_kept_are_served_and_the_failure_is_shown() {
    let h = harness().await;
    h.upstream.publish(FEED, None);
    h.mirror.sync(plan(&["a"]), true).await.unwrap();
    h.upstream.down.store(true, Ordering::Relaxed);
    h.clock.advance(Duration::from_hours(13));
    h.mirror.sync(plan(&["a"]), true).await.unwrap();
    let status = h.mirror.status();
    assert!(
        status.sets[0].feeds[0]
            .error
            .as_deref()
            .unwrap()
            .contains("no route")
    );
    assert!(status.sets[0].feeds[0].index_at.is_some());
    assert_eq!(status.sets[0].kept, 2);
    assert!(body(&h.mirror, "Packages.gz").await.is_ok());
    assert_eq!(
        body(&h.mirror, "b_1_x86_64.ipk").await.unwrap(),
        b"package b"
    );
    assert!(matches!(
        body(&h.mirror, "c_1_x86_64.ipk").await,
        Err(ServeError::Unavailable(_))
    ));
}

#[tokio::test]
async fn an_index_over_an_hour_old_is_asked_for_again_when_a_node_asks() {
    let h = harness().await;
    h.upstream.publish(FEED, None);
    h.mirror.sync(plan(&["a"]), true).await.unwrap();
    let first = body(&h.mirror, "Packages.gz").await.unwrap();
    h.upstream.publish(&FEED[..2], None);
    h.clock.advance(Duration::from_mins(10));
    assert_eq!(body(&h.mirror, "Packages.gz").await.unwrap(), first);
    h.clock.advance(Duration::from_hours(1));
    assert_ne!(body(&h.mirror, "Packages.gz").await.unwrap(), first);
    assert!(matches!(
        body(&h.mirror, "c_1_x86_64.ipk").await,
        Err(ServeError::NotFound)
    ));
}

#[tokio::test]
async fn only_planned_feeds_and_listed_files_are_served() {
    let h = harness().await;
    h.upstream.publish(FEED, None);
    assert!(matches!(
        h.mirror.serve(&format!("{PATH}/Packages.gz")).await,
        Err(ServeError::NotFound)
    ));
    h.mirror.sync(plan(&[]), true).await.unwrap();
    for path in [
        format!("{PATH}/../../../../etc/passwd"),
        format!("{PATH}/nope.ipk"),
        format!("{PATH}/.."),
        "downloads.openwrt.org/releases/24.10.8/packages/x86_64/luci/Packages.gz".to_owned(),
        ".state.json".to_owned(),
        String::new(),
    ] {
        assert!(
            matches!(h.mirror.serve(&path).await, Err(ServeError::NotFound)),
            "{path}"
        );
    }
}

#[tokio::test]
async fn whole_feeds_keep_everything_and_an_empty_plan_keeps_nothing() {
    let h = harness().await;
    h.upstream.publish(FEED, None);
    let mut whole = plan(&[]);
    whole.whole = true;
    h.mirror.sync(whole, true).await.unwrap();
    assert_eq!(h.mirror.status().sets[0].kept, 3);
    h.mirror.sync(Plan::default(), true).await.unwrap();
    let left: BTreeSet<String> = std::fs::read_dir(&h.root)
        .unwrap()
        .flatten()
        .map(|item| item.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        left,
        BTreeSet::from([".partial", ".state.json"].map(String::from))
    );

    // The state survives a restart.
    let again = Mirror::open(
        h.root.clone(),
        h.upstream.clone(),
        Arc::new(h.clock.clone()),
    )
    .await
    .unwrap();
    assert!(again.inner.state().synced.is_some());
}

#[path = "images_tests.rs"]
mod images;

#[tokio::test]
async fn the_cache_budget_evicts_the_least_recently_used_package() {
    let h = harness().await;
    h.upstream.publish(FEED, None);
    h.mirror.sync(plan(&["a"]), true).await.unwrap();
    // a and b are kept (9 bytes each); serve them in a known order so b is older than a.
    h.mirror.set_budget(26);
    assert_eq!(
        body(&h.mirror, "b_1_x86_64.ipk").await.unwrap(),
        b"package b"
    );
    assert_eq!(
        body(&h.mirror, "a_1_x86_64.ipk").await.unwrap(),
        b"package a"
    );
    // Fetching c brings the cache to 27 bytes, one over budget: b (LRU) is evicted.
    assert_eq!(
        body(&h.mirror, "c_1_x86_64.ipk").await.unwrap(),
        b"package c"
    );
    let files = kept(&h.root);
    assert!(!files.contains("b_1_x86_64.ipk"), "{files:?}");
    assert!(files.contains("a_1_x86_64.ipk"));
    assert!(files.contains("c_1_x86_64.ipk"));
    let evicted = h.root.join(PATH).join("b_1_x86_64.ipk");
    assert!(
        !crate::mirror::lock(&h.mirror.inner.access).contains_key(&evicted),
        "eviction prunes the access map"
    );
    let status = h.mirror.status();
    assert_eq!((status.sets[0].kept, status.bytes), (2, 18));

    // A package larger than the whole budget is refused instead of emptying the cache for it.
    h.mirror.set_budget(5);
    assert!(matches!(
        body(&h.mirror, "b_1_x86_64.ipk").await,
        Err(ServeError::Unavailable(why)) if why.contains("budget")
    ));
    assert!(kept(&h.root).contains("a_1_x86_64.ipk"));
}

#[tokio::test]
async fn concurrent_serves_open_fetched_files_before_another_evicts_them() {
    let h = harness().await;
    // 12-byte packages; the budget holds only one, so every fetch evicts an older one.
    let packages: Vec<(String, String, String, Vec<u8>)> = (0..16)
        .map(|i| {
            let name = format!("p{i}");
            let body = format!("package {i:04}").into_bytes();
            (name.clone(), "1".to_owned(), "libc".to_owned(), body)
        })
        .collect();
    let refs: Vec<(&str, &str, &str, &[u8])> = packages
        .iter()
        .map(|(n, v, d, b)| (n.as_str(), v.as_str(), d.as_str(), b.as_slice()))
        .collect();
    h.upstream.publish(&refs, None);
    h.mirror.sync(plan(&[]), true).await.unwrap();
    h.mirror.set_budget(20);
    for i in (0..16).step_by(2) {
        let first = format!("p{i}_1_x86_64.ipk");
        let second = format!("p{}_1_x86_64.ipk", i + 1);
        let (a, b) = tokio::join!(body(&h.mirror, &first), body(&h.mirror, &second));
        assert_eq!(a.unwrap(), packages[i].3, "{first}");
        assert_eq!(b.unwrap(), packages[i + 1].3, "{second}");
    }
}

#[tokio::test]
async fn active_files_are_protected_from_eviction() {
    let h = harness().await;
    h.upstream.publish(FEED, None);
    h.mirror.set_budget(1_000);
    h.mirror.sync(plan(&["a"]), true).await.unwrap();
    let dir = h.root.join(PATH);
    let a = dir.join("a_1_x86_64.ipk");
    let b = dir.join("b_1_x86_64.ipk");
    // a is newer by tick, so b would be evicted first if neither were protected.
    body(&h.mirror, "b_1_x86_64.ipk").await.unwrap();
    body(&h.mirror, "a_1_x86_64.ipk").await.unwrap();
    h.mirror.set_budget(9);
    h.mirror.inner.protect(&a);
    crate::cache::enforce(&h.mirror.inner, Some(&b)).await;
    assert!(a.exists() && b.exists(), "both protected files survive");
    h.mirror.inner.unprotect(&a);
    crate::cache::enforce(&h.mirror.inner, Some(&a)).await;
    assert!(
        a.exists() && !b.exists(),
        "the unprotected LRU file is evicted"
    );
    assert!(!crate::mirror::lock(&h.mirror.inner.access).contains_key(&b));
}

#[tokio::test]
async fn eviction_protection_is_refcounted_and_prunes_access_ticks() {
    let h = harness().await;
    h.upstream.publish(FEED, None);
    h.mirror.sync(plan(&["a"]), true).await.unwrap();
    let dir = h.root.join(PATH);
    let a = dir.join("a_1_x86_64.ipk");
    let b = dir.join("b_1_x86_64.ipk");
    body(&h.mirror, "b_1_x86_64.ipk").await.unwrap();
    body(&h.mirror, "a_1_x86_64.ipk").await.unwrap();
    h.mirror.set_budget(9);
    h.mirror.inner.protect(&a);
    h.mirror.inner.protect(&a);
    assert_eq!(
        crate::mirror::lock(&h.mirror.inner.active).get(&a),
        Some(&2),
        "two requests protect the same path"
    );
    h.mirror.inner.unprotect(&a);
    assert!(h.mirror.inner.is_protected(&a));
    // Only b's direct protection guards it; a must still be protected by its second count.
    crate::cache::enforce(&h.mirror.inner, Some(&b)).await;
    assert!(
        a.exists() && b.exists(),
        "a second holder keeps a protected"
    );
    h.mirror.inner.unprotect(&a);
    assert!(!h.mirror.inner.is_protected(&a));
    h.mirror.set_budget(1);
    crate::cache::enforce(&h.mirror.inner, None).await;
    assert!(!a.exists() && !b.exists());
    let access = crate::mirror::lock(&h.mirror.inner.access);
    assert!(!access.contains_key(&a), "eviction prunes a's access tick");
    assert!(!access.contains_key(&b), "eviction prunes b's access tick");
}

#[tokio::test]
async fn free_space_clamps_the_budget_reserves_downloads_and_evicts() {
    let h = harness().await;
    h.upstream.publish(FEED, None);
    h.mirror.sync(plan(&["a"]), true).await.unwrap();
    // a and b are kept (9 bytes each). With reserve + 5 bytes free, the effective budget is
    // kept (18) + free (reserve + 5) - reserve = 23, so a 9-byte package fits by evicting the
    // least recently used old package instead of being refused.
    let free = Arc::new(AtomicU64::new(crate::RESERVE_BYTES + 5));
    let probe = Arc::clone(&free);
    h.mirror
        .set_free_space(move |_| Some(probe.load(Ordering::Relaxed)));
    assert_eq!(h.mirror.inner.effective_budget(), 23);
    assert_eq!(
        body(&h.mirror, "c_1_x86_64.ipk").await.unwrap(),
        b"package c"
    );
    let status = h.mirror.status();
    assert_eq!(status.sets[0].kept, 2, "{status:?}");
    assert_eq!(status.sets[0].bytes, 18);
    assert_eq!(
        h.mirror.inner.kept_bytes(),
        18,
        "the evicted package left the kept accounting"
    );
    let files = kept(&h.root);
    assert!(files.contains("c_1_x86_64.ipk"));
    assert_eq!(
        u8::from(files.contains("a_1_x86_64.ipk")) + u8::from(files.contains("b_1_x86_64.ipk")),
        1,
        "one old package was evicted: {files:?}"
    );

    // A package larger than the configured budget is refused instead of emptying the cache.
    let evicted = if kept(&h.root).contains("a_1_x86_64.ipk") {
        "b_1_x86_64.ipk"
    } else {
        "a_1_x86_64.ipk"
    };
    h.mirror.set_budget(5);
    assert!(matches!(
        body(&h.mirror, evicted).await,
        Err(ServeError::Unavailable(why)) if why.contains("budget")
    ));
    assert_eq!(
        kept(&h.root)
            .iter()
            .filter(|name| std::path::Path::new(name)
                .extension()
                .is_some_and(|ext| ext == "ipk"))
            .count(),
        2
    );

    // Enforcement keeps the reserve: free below the reserve evicts packages until it fits.
    h.mirror.set_budget(100);
    free.store(crate::RESERVE_BYTES - 5, Ordering::Relaxed);
    assert_eq!(h.mirror.inner.effective_budget(), 13);
    crate::cache::enforce(&h.mirror.inner, None).await;
    assert_eq!(h.mirror.status().sets[0].kept, 1);
    assert_eq!(h.mirror.status().sets[0].bytes, 9);
    assert_eq!(h.mirror.inner.kept_bytes(), 9);
}

#[tokio::test]
async fn configured_budget_rejects_oversized_downloads_without_a_free_space_provider() {
    let h = harness().await;
    h.mirror.set_budget(10);
    assert!(
        h.mirror
            .inner
            .reserve_download_evicting(11, None)
            .await
            .is_err(),
        "a package over the configured budget is refused"
    );
    let reservation = h
        .mirror
        .inner
        .reserve_download_evicting(10, None)
        .await
        .unwrap();
    assert_eq!(h.mirror.inner.inflight.load(Ordering::Relaxed), 10);
    drop(reservation);
    assert_eq!(h.mirror.inner.inflight.load(Ordering::Relaxed), 0);
    // Images and indexes reserve space but are not counted in the package budget.
    let space = h
        .mirror
        .inner
        .reserve_space_evicting(100, None)
        .await
        .unwrap();
    assert_eq!(h.mirror.inner.inflight.load(Ordering::Relaxed), 100);
    drop(space);
    assert_eq!(h.mirror.inner.inflight.load(Ordering::Relaxed), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_reservations_count_inflight_against_free_space() {
    let h = harness().await;
    h.mirror.set_budget(100);
    let free = Arc::new(AtomicU64::new(crate::RESERVE_BYTES + 4));
    let probe = Arc::clone(&free);
    h.mirror
        .set_free_space(move |_| Some(probe.load(Ordering::Relaxed)));
    let barrier = Arc::new(tokio::sync::Barrier::new(9));
    let successes = Arc::new(AtomicUsize::new(0));
    let mut tasks = Vec::new();
    for _ in 0..8 {
        let inner = Arc::clone(&h.mirror.inner);
        let barrier = Arc::clone(&barrier);
        let successes = Arc::clone(&successes);
        tasks.push(tokio::spawn(async move {
            let held = inner.reserve_download_evicting(4, None).await.ok();
            if held.is_some() {
                successes.fetch_add(1, Ordering::AcqRel);
            }
            barrier.wait().await;
            drop(held);
        }));
    }
    barrier.wait().await;
    for task in tasks {
        task.await.unwrap();
    }
    assert_eq!(
        successes.load(Ordering::Acquire),
        1,
        "only one reservation fits the four free bytes"
    );
    assert_eq!(h.mirror.inner.inflight.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn a_known_free_space_budget_does_not_refuse_a_package_that_eviction_makes_room_for() {
    let h = harness().await;
    h.upstream.publish(FEED, None);
    h.mirror.sync(plan(&["a"]), true).await.unwrap();
    // Free is only 5 bytes beyond the reserve, but evicting one old package makes room.
    let free = Arc::new(AtomicU64::new(crate::RESERVE_BYTES + 5));
    let probe = Arc::clone(&free);
    h.mirror
        .set_free_space(move |_| Some(probe.load(Ordering::Relaxed)));
    assert_eq!(h.mirror.inner.effective_budget(), 23);
    assert_eq!(
        body(&h.mirror, "c_1_x86_64.ipk").await.unwrap(),
        b"package c"
    );
    assert!(kept(&h.root).contains("c_1_x86_64.ipk"));
    assert_eq!(h.mirror.inner.kept_bytes(), 18);
    assert_eq!(h.mirror.status().sets[0].kept, 2);
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_global_fetch_limit_bounds_concurrent_downloads() {
    let h = harness().await;
    let packages: Vec<(String, String, String, Vec<u8>)> = (0..6)
        .map(|i| {
            (
                format!("p{i}"),
                "1".to_owned(),
                "libc".to_owned(),
                format!("package {i:04}").into_bytes(),
            )
        })
        .collect();
    let refs: Vec<(&str, &str, &str, &[u8])> = packages
        .iter()
        .map(|(n, v, d, b)| (n.as_str(), v.as_str(), d.as_str(), b.as_slice()))
        .collect();
    h.upstream.publish(&refs, None);
    h.mirror.sync(plan(&[]), true).await.unwrap();
    h.mirror.set_budget(1_000_000);
    h.mirror.set_fetch_limit(2);
    h.upstream.delay.store(80, Ordering::Relaxed);
    let mut tasks = tokio::task::JoinSet::new();
    for i in 0..6 {
        let mirror = h.mirror.clone();
        let file = format!("p{i}_1_x86_64.ipk");
        tasks.spawn(async move { body(&mirror, &file).await.unwrap() });
    }
    while let Some(done) = tasks.join_next().await {
        assert_eq!(done.unwrap().len(), "package 0000".len());
    }
    let max = h.upstream.max_active.load(Ordering::Acquire);
    assert!((1..=2).contains(&max), "max concurrent downloads {max}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_same_path_serves_survive_eviction_under_a_tight_budget() {
    let h = harness().await;
    h.upstream.publish(FEED, None);
    h.mirror.set_budget(1_000);
    h.mirror.sync(plan(&["a"]), true).await.unwrap();
    // One 9-byte package fits; every fetch's enforce evicts the other path if it isn't held.
    h.mirror.set_budget(9);
    let dir = h.root.join(PATH);
    let files = [
        ("a_1_x86_64.ipk", b"package a".to_vec()),
        ("c_1_x86_64.ipk", b"package c".to_vec()),
    ];
    for _ in 0..10 {
        for (file, _) in &files {
            let path = dir.join(file);
            let _ = std::fs::remove_file(&path);
        }
        h.mirror.inner.forget_access(
            &files
                .iter()
                .map(|(file, _)| dir.join(file))
                .collect::<Vec<_>>(),
        );
        let barrier = std::sync::Arc::new(tokio::sync::Barrier::new(12));
        let mut tasks = tokio::task::JoinSet::new();
        for i in 0..12 {
            let mirror = h.mirror.clone();
            let barrier = std::sync::Arc::clone(&barrier);
            let (file, expect) = files[i % files.len()].clone();
            tasks.spawn(async move {
                barrier.wait().await;
                assert_eq!(body(&mirror, file).await.unwrap(), expect, "{file}");
            });
        }
        while let Some(task) = tasks.join_next().await {
            task.unwrap();
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancelling_an_index_refresh_releases_its_reservation_and_permit() {
    let h = harness().await;
    h.upstream.publish(FEED, None);
    h.upstream.delay.store(5_000, Ordering::Relaxed);
    h.upstream.partial_first.store(true, Ordering::Relaxed);
    h.mirror.set_fetch_limit(1);
    let feed = Feed::parse(BASE).unwrap();
    let inner = h.mirror.inner.clone();
    let task = tokio::spawn(async move {
        crate::sync::refresh_index(&inner, &feed, PackageManager::Opkg).await
    });
    tokio::time::timeout(Duration::from_secs(5), async {
        while h.mirror.inner.inflight.load(Ordering::Relaxed) == 0 || partials(&h.root).is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the index download wrote a partial file");
    task.abort();
    let _ = task.await;
    assert_eq!(h.mirror.inner.inflight.load(Ordering::Relaxed), 0);
    assert!(partials(&h.root).is_empty(), "{:?}", partials(&h.root));
    let semaphore = crate::mirror::lock(&h.mirror.inner.fetches).clone();
    assert_eq!(semaphore.available_permits(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancelling_a_package_download_removes_its_partial_file() {
    let h = harness().await;
    h.upstream.publish(FEED, None);
    h.mirror.sync(plan(&["a"]), true).await.unwrap();
    let entry = h
        .mirror
        .inner
        .index(PATH, PackageManager::Opkg)
        .await
        .unwrap()
        .entry_by_file("c_1_x86_64.ipk")
        .unwrap()
        .clone();
    let feed = Feed::parse(BASE).unwrap();
    h.upstream.delay.store(5_000, Ordering::Relaxed);
    h.upstream.partial_first.store(true, Ordering::Relaxed);
    h.mirror.set_fetch_limit(1);
    let inner = h.mirror.inner.clone();
    let task = tokio::spawn(async move { crate::sync::fetch_package(&inner, &feed, &entry).await });
    tokio::time::timeout(Duration::from_secs(5), async {
        while h.mirror.inner.inflight.load(Ordering::Relaxed) == 0 || partials(&h.root).is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the package download wrote a partial file");
    task.abort();
    let _ = task.await;
    assert!(partials(&h.root).is_empty(), "{:?}", partials(&h.root));
    assert_eq!(h.mirror.inner.inflight.load(Ordering::Relaxed), 0);
    let semaphore = crate::mirror::lock(&h.mirror.inner.fetches).clone();
    assert_eq!(semaphore.available_permits(), 1);
}

/// Names of the files currently in `.partial/`.
fn partials(root: &Path) -> Vec<String> {
    std::fs::read_dir(root.join(".partial")).map_or_else(
        |_| Vec::new(),
        |read| {
            read.flatten()
                .map(|item| item.file_name().to_string_lossy().into_owned())
                .collect()
        },
    )
}

#[tokio::test]
async fn pull_through_and_a_sweep_keep_the_accounting_consistent_under_the_keep_lock() {
    let h = harness().await;
    h.upstream.publish(FEED, None);
    h.mirror.sync(plan(&["a"]), true).await.unwrap();
    let dir = h.root.join(PATH);
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    *crate::mirror::lock(&h.mirror.inner.sweep_gate) = Some((entered.clone(), release.clone()));
    let before_keep = Arc::new(tokio::sync::Notify::new());
    *crate::mirror::lock(&h.mirror.inner.fetch_before_keep) = Some(before_keep.clone());
    let mirror = h.mirror.clone();
    let sync = tokio::spawn(async move { mirror.sync(plan(&["a"]), false).await.unwrap() });
    tokio::time::timeout(Duration::from_secs(5), entered.notified())
        .await
        .expect("the sync reached its sweep");
    assert!(
        h.mirror.inner.keep_lock.try_lock().is_err(),
        "the sweep holds the keep lock until its snapshot is accounted"
    );
    let mirror = h.mirror.clone();
    let fetch = tokio::spawn(async move { body(&mirror, "c_1_x86_64.ipk").await });
    tokio::time::timeout(Duration::from_secs(5), before_keep.notified())
        .await
        .expect("the pull-through download reached the keep lock");
    *crate::mirror::lock(&h.mirror.inner.sweep_gate) = None;
    *crate::mirror::lock(&h.mirror.inner.fetch_before_keep) = None;
    release.notify_one();
    sync.await.unwrap();
    assert_eq!(fetch.await.unwrap().unwrap(), b"package c");
    let packages: Vec<String> = kept(&h.root)
        .into_iter()
        .filter(|name| {
            std::path::Path::new(name)
                .extension()
                .is_some_and(|ext| ext == "ipk")
        })
        .collect();
    let bytes: u64 = packages
        .iter()
        .map(|name| std::fs::metadata(dir.join(name)).unwrap().len())
        .sum();
    assert_eq!(packages.len(), 3, "{packages:?}");
    let status = h.mirror.status();
    assert_eq!(status.sets[0].kept as usize, packages.len());
    assert_eq!(status.sets[0].bytes, bytes);
    assert_eq!(h.mirror.inner.kept_bytes(), bytes);
}

#[tokio::test]
async fn state_saves_are_coalesced_and_served_names_are_persisted() {
    let h = harness().await;
    h.upstream.publish(FEED, None);
    h.mirror.sync(plan(&["a"]), true).await.unwrap();
    let before = h.mirror.inner.state_saves.load(Ordering::Relaxed);
    let key = crate::state::set_key(&set());
    for i in 0..8 {
        h.mirror.inner.with_state(|state| {
            crate::state::remember_requested(state, key.clone(), &format!("q{i}"));
        });
        h.mirror.inner.schedule_state_save();
    }
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let saved = crate::state::load(&h.root);
            let names = saved.requested.get(&key).cloned().unwrap_or_default();
            if (0..8).all(|i| names.contains(&format!("q{i}"))) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the coalesced state save persisted");
    assert_eq!(
        h.mirror.inner.state_saves.load(Ordering::Relaxed) - before,
        1,
        "a burst of changes writes the state once"
    );

    // Serving a package not kept yet schedules a background save too.
    let before = h.mirror.inner.state_saves.load(Ordering::Relaxed);
    assert_eq!(
        body(&h.mirror, "c_1_x86_64.ipk").await.unwrap(),
        b"package c"
    );
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let saved = crate::state::load(&h.root);
            if saved
                .requested
                .get(&key)
                .is_some_and(|names| names.contains("c"))
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the requested name is persisted in the background");
    assert!(h.mirror.inner.state_saves.load(Ordering::Relaxed) > before);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_background_save_cannot_overwrite_a_newer_state() {
    let h = harness().await;
    let key = crate::state::set_key(&set());
    h.mirror.inner.with_state(|state| {
        crate::state::remember_requested(state, key.clone(), "old");
    });
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    *crate::mirror::lock(&h.mirror.inner.state_save_gate) =
        Some((Arc::clone(&entered), Arc::clone(&release)));
    h.mirror.inner.schedule_state_save();
    tokio::time::timeout(Duration::from_secs(5), entered.notified())
        .await
        .expect("the background save took its snapshot");
    *crate::mirror::lock(&h.mirror.inner.state_save_gate) = None;

    // Change the state while the background save is paused before writing, and save it.
    h.mirror.inner.with_state(|state| {
        crate::state::remember_requested(state, key.clone(), "new");
    });
    let mirror = h.mirror.clone();
    let newer = tokio::spawn(async move { mirror.inner.save_state().await.unwrap() });
    tokio::time::sleep(Duration::from_millis(50)).await;
    release.notify_one();
    newer.await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while h.mirror.inner.state_saving.load(Ordering::Acquire) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the background saver stopped");

    let saved = crate::state::load(&h.root);
    let names = saved.requested.get(&key).unwrap();
    assert!(names.contains("old") && names.contains("new"), "{names:?}");
    assert!(!h.mirror.inner.state_dirty.load(Ordering::Acquire));
}

#[tokio::test]
async fn a_failed_background_state_save_stays_dirty_and_retries() {
    let h = harness().await;
    let key = crate::state::set_key(&set());
    h.mirror.inner.with_state(|state| {
        crate::state::remember_requested(state, key.clone(), "kept");
    });
    // Replace the partial directory with a file so the state write fails after the debounce.
    let partial = h.root.join(crate::state::PARTIAL);
    std::fs::remove_dir_all(&partial).unwrap();
    std::fs::write(&partial, b"blocked").unwrap();
    let failures = h.mirror.inner.state_failures.load(Ordering::Relaxed);
    h.mirror.inner.schedule_state_save();
    tokio::time::timeout(Duration::from_secs(5), async {
        while h.mirror.inner.state_failures.load(Ordering::Relaxed) == failures {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the background save failed once");
    assert!(
        h.mirror.inner.state_dirty.load(Ordering::Acquire),
        "a failed save keeps the state dirty"
    );
    assert!(!h.root.join(crate::state::STATE).exists());

    // Once the directory is writable again, the retry persists the same unsaved change on its
    // own, without another request scheduling a save.
    std::fs::remove_file(&partial).unwrap();
    std::fs::create_dir_all(&partial).unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let saved = crate::state::load(&h.root);
            if saved
                .requested
                .get(&key)
                .is_some_and(|names| names.contains("kept"))
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the retry persisted the state");
    assert!(
        h.mirror.inner.state_failures.load(Ordering::Relaxed) > failures,
        "the failure was observed"
    );
    assert!(!h.mirror.inner.state_dirty.load(Ordering::Acquire));
}

#[tokio::test]
async fn a_graceful_flush_persists_state_before_the_debounce() {
    let h = harness().await;
    let key = crate::state::set_key(&set());
    h.mirror
        .inner
        .with_state(|state| crate::state::remember_requested(state, key.clone(), "flushed"));
    h.mirror.inner.schedule_state_save();
    h.mirror.flush_state().await.unwrap();
    let saved = crate::state::load(&h.root);
    assert!(
        saved
            .requested
            .get(&key)
            .is_some_and(|names| names.contains("flushed"))
    );
    assert!(!h.mirror.inner.state_dirty.load(Ordering::Acquire));
}

#[tokio::test]
async fn dropping_a_dirty_mirror_flushes_its_state() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("feeds");
    let mirror = Mirror::open(
        root.clone(),
        Arc::new(Upstream::default()),
        Arc::new(ManualClock::new(Timestamp::from_unix_secs(1_800_000_000))),
    )
    .await
    .unwrap();
    let key = crate::state::set_key(&set());
    mirror
        .inner
        .with_state(|state| crate::state::remember_requested(state, key.clone(), "dropped"));
    mirror.inner.schedule_state_save();
    drop(mirror);
    let saved = crate::state::load(&root);
    assert!(
        saved
            .requested
            .get(&key)
            .is_some_and(|names| names.contains("dropped"))
    );
}
