//! The official images kept for upgrades on offer: downloaded once, kept only when they match
//! their release's SHA-256 and size, found by the upgrade, and swept once no plan names them.

use std::{
    sync::{Arc, atomic::Ordering},
    time::Duration,
};

use sha2::{Digest as _, Sha256};
use uniwrt_model::firmware::FirmwareImage;

use super::{FEED, harness, plan};
use crate::index::hex;

const DIR: &str = "https://downloads.openwrt.org/releases/25.12.6/targets/x86/64";

fn image(name: &str, listed: &[u8]) -> FirmwareImage {
    FirmwareImage {
        name: name.to_owned(),
        kind: "combined-efi".to_owned(),
        filesystem: Some("squashfs".to_owned()),
        size_bytes: Some(listed.len() as u64),
        sha256: hex(&Sha256::digest(listed)),
        url: format!("{DIR}/{name}"),
    }
}

#[tokio::test]
async fn an_image_is_kept_once_it_matches_found_by_the_upgrade_and_swept_when_unplanned() {
    let h = harness().await;
    h.upstream.publish(FEED, None);
    let body = b"an x86 image".as_slice();
    let good = image(
        "openwrt-25.12.6-x86-64-generic-squashfs-combined-efi.img.gz",
        body,
    );
    let liar = image(
        "openwrt-25.12.6-x86-64-generic-ext4-combined-efi.img.gz",
        b"other bytes!",
    );
    h.upstream.put(&good.url, body);
    h.upstream.put(&liar.url, body);
    let mut with = plan(&[]);
    with.images = vec![good.clone(), liar.clone()];
    h.mirror.sync(with.clone(), true).await.unwrap();

    let path = h.mirror.image(&good).expect("kept");
    assert_eq!(std::fs::read(&path).unwrap(), body);
    assert!(
        path.starts_with(
            h.root
                .join("downloads.openwrt.org/releases/25.12.6/targets/x86/64")
        )
    );
    assert_eq!(h.mirror.image(&liar), None);
    let mut other = good.clone();
    other.sha256 = liar.sha256.clone();
    assert_eq!(h.mirror.image(&other), None, "only the planned SHA-256");
    let status = h.mirror.status();
    let seen: Vec<(bool, bool)> = status
        .images
        .iter()
        .map(|image| (image.kept, image.error.is_some()))
        .collect();
    assert_eq!(seen, [(true, false), (false, true)]);
    assert!(status.sync_error.unwrap().contains("ext4"));

    // Kept: offline, it isn't asked for again.
    h.upstream
        .down
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let asked = |url: &str| {
        h.upstream
            .asked
            .lock()
            .unwrap()
            .iter()
            .filter(|u| *u == url)
            .count()
    };
    let before = asked(&good.url);
    h.mirror.sync(with, false).await.unwrap();
    assert_eq!(asked(&good.url), before);
    assert!(h.mirror.image(&good).is_some());

    h.mirror.sync(plan(&[]), false).await.unwrap();
    assert_eq!(h.mirror.image(&good), None);
    assert!(!path.exists(), "swept once no plan names it");
}

#[tokio::test]
async fn an_unknown_size_image_reserves_its_bounded_maximum_before_downloading() {
    let h = harness().await;
    let body = b"an image without a listed size".as_slice();
    let mut img = image(
        "openwrt-25.12.6-x86-64-generic-squashfs-combined-efi.img.gz",
        body,
    );
    img.size_bytes = None;
    h.upstream.put(&img.url, body);
    let free = Arc::new(std::sync::atomic::AtomicU64::new(
        crate::RESERVE_BYTES + 1024,
    ));
    let probe = Arc::clone(&free);
    h.mirror
        .set_free_space(move |_| Some(probe.load(Ordering::Relaxed)));
    let mut with = plan(&[]);
    with.sets.clear();
    with.images = vec![img.clone()];
    h.mirror.sync(with, false).await.unwrap();
    let status = h.mirror.status();
    assert!(!status.images[0].kept);
    assert!(
        status.images[0]
            .error
            .as_deref()
            .is_some_and(|why| why.contains("no room")),
        "{status:?}"
    );
    assert_eq!(
        h.upstream
            .asked
            .lock()
            .unwrap()
            .iter()
            .filter(|url| **url == img.url)
            .count(),
        0,
        "the reservation is taken before the download starts"
    );
    assert_eq!(h.mirror.inner.inflight.load(Ordering::Relaxed), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn image_and_index_downloads_obey_the_global_fetch_limit() {
    let h = harness().await;
    h.upstream.publish(FEED, None);
    let body = b"a limited image".as_slice();
    let img = image(
        "openwrt-25.12.6-x86-64-generic-squashfs-combined-efi.img.gz",
        body,
    );
    h.upstream.put(&img.url, body);
    let mut with = plan(&["a"]);
    with.images = vec![img.clone()];
    h.mirror.set_fetch_limit(1);
    h.upstream.delay.store(50, Ordering::Relaxed);
    h.mirror.sync(with, true).await.unwrap();
    assert!(h.mirror.image(&img).is_some());
    assert_eq!(
        h.upstream.max_active.load(Ordering::Acquire),
        1,
        "indexes, packages and images share the fetch limit"
    );
    assert_eq!(h.mirror.inner.inflight.load(Ordering::Relaxed), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancelling_an_image_download_releases_its_reservation_and_permit() {
    let h = harness().await;
    let body = b"a slow image".as_slice();
    let img = image(
        "openwrt-25.12.6-x86-64-generic-squashfs-combined-efi.img.gz",
        body,
    );
    h.upstream.put(&img.url, body);
    h.upstream.delay.store(5_000, Ordering::Relaxed);
    h.upstream.partial_first.store(true, Ordering::Relaxed);
    h.mirror.set_fetch_limit(1);
    let dest = h.root.join("slow-image");
    let inner = Arc::clone(&h.mirror.inner);
    let task = tokio::spawn(async move { crate::images::fetch(&inner, &img, &dest).await });
    tokio::time::timeout(Duration::from_secs(5), async {
        while h.mirror.inner.inflight.load(Ordering::Relaxed) == 0
            || std::fs::read_dir(h.root.join(".partial")).map_or(true, |read| read.count() == 0)
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the image download wrote a partial file");
    task.abort();
    let _ = task.await;
    assert_eq!(h.mirror.inner.inflight.load(Ordering::Relaxed), 0);
    let leftovers: usize = std::fs::read_dir(h.root.join(".partial")).unwrap().count();
    assert_eq!(
        leftovers, 0,
        "cancelling the image download left no partial"
    );
    let semaphore = crate::mirror::lock(&h.mirror.inner.fetches).clone();
    assert_eq!(semaphore.available_permits(), 1);
}
