use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use uniwrt_core::Timestamp;

use super::*;
use crate::testing::sysupgrade_image;

async fn upload(
    uploads: &Uploads,
    name: &str,
    image: &[u8],
    at: i64,
) -> Result<FirmwareUpload, Error> {
    let mut receiving = uploads.receive(name).await?;
    // In parts smaller than the tail, as a request body comes.
    for part in image.chunks(1000) {
        receiving.write(part).await?;
    }
    receiving.finish(Timestamp::from_unix_ms(at)).await
}

#[tokio::test]
async fn an_image_is_kept_under_its_hash_with_its_metadata() {
    let dir = tempfile::tempdir().unwrap();
    let uploads = Uploads::open(dir.path().join("firmware")).await.unwrap();
    let image = sysupgrade_image("glinet,gl-mt6000", "24.10.9", 200_000);
    let kept = upload(&uploads, "C:\\dl\\custom.bin", &image, 1000)
        .await
        .unwrap();
    assert_eq!(kept.name, "custom.bin");
    assert_eq!(kept.size_bytes, image.len() as u64);
    assert_eq!(kept.target, "mediatek/filogic");
    assert_eq!(kept.boards, ["glinet,gl-mt6000"]);
    assert_eq!(kept.version.as_deref(), Some("24.10.9"));
    assert_eq!(
        kept.sha256,
        hex(ring::digest::digest(&ring::digest::SHA256, &image).as_ref())
    );
    let path = uploads.path(&kept.sha256).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), image);

    // The same image again is the one kept; another is listed first.
    let again = upload(&uploads, "other-name.bin", &image, 2000)
        .await
        .unwrap();
    assert_eq!(again, kept);
    let newer = sysupgrade_image("glinet,gl-mt6000", "25.12.6", 1000);
    let newer = upload(&uploads, "newer.bin", &newer, 3000).await.unwrap();
    let listed = uploads.list().await.unwrap();
    assert_eq!(listed, [newer.clone(), kept.clone()]);

    // Reopened, the images are there; deleted, they are gone.
    let reopened = Uploads::open(dir.path().join("firmware")).await.unwrap();
    assert_eq!(reopened.list().await.unwrap().len(), 2);
    assert!(reopened.remove(&kept.sha256).await.unwrap());
    assert!(!reopened.remove(&kept.sha256).await.unwrap());
    assert!(!path.exists());
    assert_eq!(reopened.list().await.unwrap(), [newer]);
}

#[tokio::test]
async fn what_isnt_an_image_leaves_nothing_behind() {
    let dir = tempfile::tempdir().unwrap();
    let uploads = Uploads::open(dir.path().to_owned()).await.unwrap();
    let refused = upload(&uploads, "notes.txt", b"hello", 0).await;
    assert!(matches!(refused, Err(Error::Invalid(_))), "{refused:?}");
    assert!(matches!(
        upload(&uploads, "empty.bin", b"", 0).await,
        Err(Error::Invalid(_))
    ));
    // Dropped half-way, as when a client goes away.
    let mut receiving = uploads.receive("half.bin").await.unwrap();
    receiving.write(b"abc").await.unwrap();
    drop(receiving);
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    assert_eq!(uploads.list().await.unwrap(), []);
}

#[tokio::test]
async fn declared_sizes_bound_writes_and_must_arrive_whole() {
    let dir = tempfile::tempdir().unwrap();
    let uploads = Uploads::open(dir.path().join("firmware")).await.unwrap();
    let image = sysupgrade_image("glinet,gl-mt6000", "24.10.9", 2_000);

    // More bytes than Content-Length declared is a bad request, not a full disk.
    let mut declared = uploads
        .receive_with_size("short.bin", Some(1))
        .await
        .unwrap();
    let err = declared.write(&image[..8]).await;
    assert!(matches!(err, Err(Error::Invalid(_))), "{err:?}");
    drop(declared);
    assert_eq!(
        std::fs::read_dir(dir.path().join("firmware"))
            .unwrap()
            .count(),
        0
    );

    // Fewer bytes than Content-Length declared are refused before the image is kept.
    let mut short = uploads
        .receive_with_size("truncated.bin", Some(image.len() as u64 + 1))
        .await
        .unwrap();
    short.write(&image).await.unwrap();
    let err = short.finish(Timestamp::from_unix_ms(1000)).await;
    assert!(matches!(err, Err(Error::Invalid(_))), "{err:?}");
    assert_eq!(uploads.list().await.unwrap(), []);

    // The exact declared size is accepted.
    let mut exact = uploads
        .receive_with_size("exact.bin", Some(image.len() as u64))
        .await
        .unwrap();
    exact.write(&image).await.unwrap();
    let kept = exact.finish(Timestamp::from_unix_ms(2000)).await.unwrap();
    assert_eq!(kept.size_bytes, image.len() as u64);
}

#[tokio::test]
async fn full_disks_and_quotas_are_reported_as_no_space() {
    let path = Path::new("/firmware/upload.part");
    for err in [
        std::io::Error::from(std::io::ErrorKind::StorageFull),
        std::io::Error::from(std::io::ErrorKind::QuotaExceeded),
        std::io::Error::from_raw_os_error(28),
        std::io::Error::from_raw_os_error(122),
    ] {
        assert!(matches!(storage(path, &err), Error::NoSpace(_)), "{err:?}");
    }
    for err in [
        std::io::Error::from(std::io::ErrorKind::PermissionDenied),
        std::io::Error::from_raw_os_error(5),
    ] {
        assert!(matches!(storage(path, &err), Error::Storage(_)), "{err:?}");
    }
}

#[tokio::test]
async fn hashes_that_cant_be_a_file_name_find_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let uploads = Uploads::open(dir.path().to_owned()).await.unwrap();
    assert!(uploads.path("../etc/passwd").is_none());
    assert_eq!(uploads.get("ABC").await.unwrap(), None);
    assert!(!uploads.remove(&"0".repeat(64)).await.unwrap());
    assert!(valid_sha256(&"a".repeat(64)));
    assert!(!valid_sha256(&"A".repeat(64)));
}

#[tokio::test]
async fn receives_reserve_slots_and_finish_rechecks_the_limit() {
    let dir = tempfile::tempdir().unwrap();
    let uploads = Uploads::open(dir.path().join("firmware")).await.unwrap();
    let mut receiving = Vec::new();
    for i in 0..MAX_UPLOADS {
        receiving.push(uploads.receive(&format!("image-{i}.bin")).await.unwrap());
    }
    let refused = uploads.receive("one-too-many.bin").await.err();
    assert!(matches!(refused, Some(Error::Invalid(_))), "{refused:?}");
    // A finished or abandoned upload releases its slot.
    receiving.pop();
    let extra = uploads.receive("now-fits.bin").await.unwrap();
    drop(receiving);
    drop(extra);

    // Fill all but one kept slot; a receiver that raced past `receive` cannot keep another
    // image once a file added outside this handle fills the last slot.
    let mut kept = Vec::new();
    for i in 0..(MAX_UPLOADS - 1) {
        let image = sysupgrade_image("glinet,gl-mt6000", &format!("25.12.{i}"), 600);
        kept.push(
            upload(
                &uploads,
                &format!("kept-{i}.bin"),
                &image,
                i64::try_from(i).unwrap(),
            )
            .await
            .unwrap(),
        );
    }
    let mut raced = uploads.receive("raced.bin").await.unwrap();
    let image = sysupgrade_image("glinet,gl-mt6000", "26.06.0", 600);
    raced.write(&image).await.unwrap();
    let mut outside = kept[0].clone();
    outside.sha256 = "f".repeat(64);
    outside.name = "outside.bin".to_owned();
    std::fs::write(
        uploads.inner.dir.join(format!("{}.img", outside.sha256)),
        b"outside",
    )
    .unwrap();
    std::fs::write(
        uploads.inner.dir.join(format!("{}.json", outside.sha256)),
        serde_json::to_vec(&outside).unwrap(),
    )
    .unwrap();
    let refused = raced.finish(Timestamp::from_unix_ms(9_000)).await.err();
    assert!(matches!(refused, Some(Error::Invalid(_))), "{refused:?}");
    assert_eq!(
        std::fs::read_dir(&uploads.inner.dir).unwrap().count(),
        MAX_UPLOADS * 2
    );
}

#[tokio::test]
async fn uploads_reserve_free_space_and_refuse_when_it_runs_out() {
    let dir = tempfile::tempdir().unwrap();
    let free = Arc::new(AtomicU64::new(SPACE_MARGIN - 1));
    let provider = {
        let free = Arc::clone(&free);
        Arc::new(move |_: &Path| Some(free.load(Ordering::Relaxed)))
    };
    let uploads = Uploads::open(dir.path().join("firmware"))
        .await
        .unwrap()
        .with_free_bytes(provider);
    let refused = uploads.receive("small.bin").await.err();
    assert!(matches!(refused, Some(Error::NoSpace(_))), "{refused:?}");

    // Declared uploads reserve their size, so concurrent ones cannot overcommit the disk.
    free.store(100 << 20, Ordering::Relaxed);
    let first = uploads
        .receive_with_size("first.bin", Some(50 << 20))
        .await
        .unwrap();
    let second = uploads
        .receive_with_size("second.bin", Some(50 << 20))
        .await
        .err();
    assert!(matches!(second, Some(Error::NoSpace(_))), "{second:?}");
    drop(first);
    let second = uploads
        .receive_with_size("second.bin", Some(50 << 20))
        .await
        .unwrap();
    drop(second);

    // An undeclared upload is capped by the room that remains and fails when it fills.
    free.store(SPACE_MARGIN + 10, Ordering::Relaxed);
    let mut small = uploads.receive("tiny.bin").await.unwrap();
    let err = small.write(b"12345678901").await;
    assert!(matches!(err, Err(Error::NoSpace(_))), "{err:?}");

    // Over the maximum size is its own error (413 at the API).
    let too_large = uploads
        .receive_with_size("huge.bin", Some(MAX_UPLOAD_BYTES + 1))
        .await
        .err();
    assert!(
        matches!(too_large, Some(Error::TooLarge(_))),
        "{too_large:?}"
    );
    free.store(u64::MAX, Ordering::Relaxed);
    let mut huge = uploads.receive("huge.bin").await.unwrap();
    huge.size = MAX_UPLOAD_BYTES;
    let err = huge.write(b"x").await;
    assert!(matches!(err, Err(Error::TooLarge(_))), "{err:?}");
}
