use std::{fs, os::unix::fs::PermissionsExt as _, sync::Arc, time::Duration};

use uniwrt_core::SystemClock;
use uniwrt_model::controller_backup::{BackupManifest, KEEP, RestoreState};
use zeroize::Zeroizing;

use super::{
    ControllerBackups, DATABASE, HostKeySource, MASTER_KEY, Staging,
    stage::{unpack_within, unpack_within_available},
    unpack, unpacked_bound, unpacked_estimate, write_backup,
};
use crate::{Error, MasterKey, Store, Vault, VaultRepo as _, testing};

const PASS: &[u8] = b"a long passphrase";

async fn vault_with_a_secret(store: &Store) -> (MasterKey, Vault) {
    let key = MasterKey::generate().unwrap();
    let vault = Vault::open(store, &key).await.unwrap();
    vault
        .put_secret("a", Zeroizing::new(b"one".to_vec()))
        .await
        .unwrap();
    (key, vault)
}

#[tokio::test]
async fn a_backup_holds_the_database_and_key_and_unpacks_whole() {
    let (dir, store, _) = testing::open().await;
    let (key, _vault) = vault_with_a_secret(&store).await;
    let backups = ControllerBackups::new(dir.path().join("backups"), Some(dir.path().join("nas")))
        .with_work_factor(4);
    let taken = backups.take(&store, &key, PASS, "1.2.3").await.unwrap();
    assert_eq!(taken.copy_error, None);
    assert!(taken.backup.copied && taken.backup.size_bytes > 0);
    assert_eq!(
        taken.backup.name,
        "uniwrt-backup-2026-10-27T000000Z.tar.gz.age"
    );
    assert_eq!(
        backups.list().await.unwrap(),
        std::slice::from_ref(&taken.backup)
    );
    let file = backups.file(&taken.backup.name).unwrap();
    assert_eq!(
        fs::metadata(&file).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert!(dir.path().join("nas").join(&taken.backup.name).is_file());
    // Nothing else is left behind: no snapshot, no partial file.
    assert_eq!(fs::read_dir(dir.path().join("backups")).unwrap().count(), 1);
    assert_eq!(backups.file("../test.db"), None);
    assert!(!backups.running());

    let out = tempfile::tempdir().unwrap();
    let (manifest, unpacked_key) =
        unpack(fs::File::open(&file).unwrap(), PASS, out.path()).unwrap();
    assert_eq!(
        (manifest.version.as_str(), manifest.taken_at),
        ("1.2.3", testing::START)
    );
    assert_eq!(
        manifest.schema,
        i64::try_from(crate::migrate::latest()).unwrap()
    );
    assert_eq!(
        manifest.unpacked_bytes,
        Some(fs::metadata(out.path().join(DATABASE)).unwrap().len())
    );
    assert!(
        !out.path().join(MASTER_KEY).exists(),
        "no plaintext key file"
    );
    assert_eq!(unpacked_key.to_text().as_str(), key.to_text().as_str());
    let restored = Store::open(out.path().join(DATABASE), Arc::new(SystemClock))
        .await
        .unwrap();
    let vault = Vault::open(&restored, &unpacked_key).await.unwrap();
    assert_eq!(
        vault.secret("a").await.unwrap().as_deref(),
        Some(&b"one".to_vec())
    );

    assert!(matches!(
        unpack(fs::File::open(&file).unwrap(), b"wrong", out.path()),
        Err(Error::Passphrase)
    ));
    let mut cut = fs::read(&file).unwrap();
    cut.truncate(cut.len() - 20);
    assert!(unpack(cut.as_slice(), PASS, out.path()).is_err());
}

#[tokio::test]
async fn unlock_refuses_a_database_larger_than_the_free_space_before_writing_it() {
    let (dir, store, _) = testing::open().await;
    let (key, _vault) = vault_with_a_secret(&store).await;
    let backups = ControllerBackups::new(dir.path().join("backups"), None).with_work_factor(4);
    let taken = backups.take(&store, &key, PASS, "1").await.unwrap();
    let file = backups.file(&taken.backup.name).unwrap();
    let out = tempfile::tempdir().unwrap();
    // Enough for the hard 32× cap but not for the database the archive actually holds.
    let available = |_: &std::path::Path| Some(0);
    let refused = unpack_within_available(
        fs::File::open(&file).unwrap(),
        PASS,
        out.path(),
        unpacked_bound(taken.backup.size_bytes),
        &available,
    );
    assert!(matches!(refused, Err(Error::NoSpace { .. })), "{refused:?}");
    assert!(
        !out.path().join(DATABASE).exists(),
        "nothing was written before the free-space check"
    );
    assert!(unpacked_estimate(taken.backup.size_bytes) < unpacked_bound(taken.backup.size_bytes));
    // With room, the same file unpacks and records its exact unpacked size.
    unpack(fs::File::open(&file).unwrap(), PASS, out.path()).unwrap();
    let len = fs::metadata(out.path().join(DATABASE)).unwrap().len();
    assert!(len > 0);
}

#[test]
fn a_blocking_clone_keeps_the_backup_busy_until_it_finishes() {
    let backups = ControllerBackups::new(std::path::PathBuf::from("/tmp/unused"), None);
    let caller = backups.try_busy().unwrap();
    let blocking = caller.clone();
    assert!(backups.running());
    // The async caller is dropped/cancelled while its blocking task is still running.
    drop(caller);
    assert!(
        backups.running(),
        "busy was released while a blocking clone still ran"
    );
    assert!(backups.try_busy().is_none());
    drop(blocking);
    assert!(!backups.running());
    assert!(backups.try_busy().is_some());
}

#[tokio::test]
async fn leftovers_are_swept_from_both_directories_and_symlinks_are_not_followed() {
    use std::os::unix::fs::symlink;

    let (dir, store, _) = testing::open().await;
    let (key, _vault) = vault_with_a_secret(&store).await;
    let local = dir.path().join("b");
    let extra = dir.path().join("c");
    fs::create_dir_all(&local).unwrap();
    fs::create_dir_all(&extra).unwrap();
    let victim = dir.path().join("victim");
    fs::write(&victim, b"keep").unwrap();
    fs::write(local.join(".snapshot-1.db"), "x").unwrap();
    fs::write(local.join("uniwrt-backup-old.tar.gz.age.part"), "x").unwrap();
    fs::write(extra.join(".snapshot-2.db"), "x").unwrap();
    let symlink_name = "uniwrt-backup-2026-10-27T000000Z.tar.gz.age.part";
    symlink(&victim, local.join(symlink_name)).unwrap();
    symlink(&victim, extra.join(symlink_name)).unwrap();
    let backups = ControllerBackups::new(local.clone(), Some(extra.clone())).with_work_factor(4);
    backups.clean_leftovers();
    assert!(!local.join(".snapshot-1.db").exists());
    assert!(!local.join("uniwrt-backup-old.tar.gz.age.part").exists());
    assert!(!extra.join(".snapshot-2.db").exists());
    assert!(!local.join(symlink_name).exists());
    assert!(!extra.join(symlink_name).exists());
    assert_eq!(fs::read(&victim).unwrap(), b"keep");

    // Even with a symlink left at the expected `.part` path, creating the temporary file picks
    // a fresh name with `create_new` rather than following or truncating the link.
    let target = extra.join("uniwrt-backup-2026-10-27T000000Z.tar.gz.age");
    symlink(&victim, target.with_extension("age.part")).unwrap();
    let (_file, part) = super::create_part(&target).unwrap();
    assert_ne!(part, super::part_path(&target));
    assert_eq!(fs::read(&victim).unwrap(), b"keep");
    fs::remove_file(&part).unwrap();
    fs::remove_file(extra.join(symlink_name)).unwrap();

    // `take` itself sweeps both directories and copies the backup without touching the victim.
    symlink(&victim, extra.join(symlink_name)).unwrap();
    let taken = backups.take(&store, &key, PASS, "1").await.unwrap();
    assert_eq!(taken.copy_error, None);
    assert_eq!(fs::read(&victim).unwrap(), b"keep");
    assert!(extra.join(&taken.backup.name).is_file());
    assert_eq!(fs::read_dir(&local).unwrap().count(), 1);
    assert_eq!(fs::read_dir(&extra).unwrap().count(), 1);
}

#[tokio::test]
async fn backups_taken_in_the_same_second_get_distinct_names() {
    let (dir, store, _clock) = testing::open().await;
    let (key, _vault) = vault_with_a_secret(&store).await;
    let backups = ControllerBackups::new(dir.path().join("b"), None).with_work_factor(4);
    let first = backups.take(&store, &key, PASS, "1").await.unwrap();
    let second = backups.take(&store, &key, PASS, "1").await.unwrap();
    assert_ne!(first.backup.name, second.backup.name);
    assert!(second.backup.name.contains("Z-2"));
    assert_eq!(backups.list().await.unwrap().len(), 2);
    assert!(backups.file(&first.backup.name).unwrap().is_file());
    assert!(backups.file(&second.backup.name).unwrap().is_file());
}

#[tokio::test]
async fn the_newest_seven_are_kept_in_each_directory() {
    let (dir, store, clock) = testing::open().await;
    let (key, _vault) = vault_with_a_secret(&store).await;
    let backups = ControllerBackups::new(dir.path().join("b"), Some(dir.path().join("c")))
        .with_work_factor(4);
    // Something else in the directory is left alone.
    fs::create_dir_all(dir.path().join("b")).unwrap();
    fs::write(dir.path().join("b/notes.txt"), "mine").unwrap();
    for _ in 0..KEEP + 2 {
        backups.take(&store, &key, PASS, "1").await.unwrap();
        clock.advance(Duration::from_hours(24));
    }
    let list = backups.list().await.unwrap();
    assert_eq!(list.len(), KEEP);
    assert!(list.windows(2).all(|w| w[0].taken_at > w[1].taken_at));
    assert_eq!(
        list[0].taken_at,
        testing::START.saturating_add(Duration::from_hours(24 * 8))
    );
    assert_eq!(fs::read_dir(dir.path().join("c")).unwrap().count(), KEEP);
    assert!(dir.path().join("b/notes.txt").is_file());
}

#[tokio::test]
async fn a_restore_is_staged_from_an_upload_once_its_passphrase_opens_it() {
    let (dir, store, _) = testing::open().await;
    let (key, _vault) = vault_with_a_secret(&store).await;
    let backups = ControllerBackups::new(dir.path().join("backups"), None).with_work_factor(4);
    let taken = backups.take(&store, &key, PASS, "1").await.unwrap();
    assert!(!taken.backup.copied);

    let data = tempfile::tempdir().unwrap();
    let staging = Staging::new(data.path());
    assert_eq!(staging.state().await, RestoreState::None);
    assert!(staging.ready().unwrap().is_none());
    let upload = staging.upload_path().unwrap();
    fs::copy(backups.file(&taken.backup.name).unwrap(), &upload).unwrap();
    assert!(
        matches!(staging.state().await, RestoreState::Uploaded { size_bytes } if size_bytes == taken.backup.size_bytes)
    );
    assert!(matches!(
        staging.unlock(b"wrong").await,
        Err(Error::Passphrase)
    ));
    assert!(matches!(
        staging.state().await,
        RestoreState::Uploaded { .. }
    ));

    let manifest = staging.unlock(PASS).await.unwrap();
    assert_eq!(
        staging.state().await,
        RestoreState::Ready {
            manifest: manifest.clone()
        }
    );
    assert!(!upload.exists());
    let staged = staging.ready().unwrap().unwrap();
    assert_eq!(staged.manifest, manifest);
    assert_eq!(staged.key.to_text(), key.to_text());
    assert!(staged.dir.join(DATABASE).is_file());
    // No plaintext backup key beside the staged database; it is sealed under the host key.
    assert!(!staged.dir.join(MASTER_KEY).exists());
    let sealed = staged.dir.join("master.key.sealed");
    assert!(sealed.is_file());
    let sealed_text = fs::read(&sealed).unwrap();
    assert!(
        !sealed_text
            .windows(key.to_text().len())
            .any(|window| window == key.to_text().as_bytes())
    );
    // A restore staged by an older uniwrt (plaintext master.key) is migrated when read.
    fs::remove_file(&sealed).unwrap();
    fs::write(
        staged.dir.join(MASTER_KEY),
        format!("{}\n", key.to_text().as_str()),
    )
    .unwrap();
    let migrated = staging.ready().unwrap().unwrap();
    assert_eq!(migrated.key.to_text(), key.to_text());
    assert!(!staged.dir.join(MASTER_KEY).exists());
    assert!(sealed.is_file());

    staging.discard().await.unwrap();
    assert_eq!(staging.state().await, RestoreState::None);
}

#[tokio::test]
async fn staging_refuses_to_replace_a_partly_applied_restore_until_discarded() {
    let (dir, store, _) = testing::open().await;
    let (key, _vault) = vault_with_a_secret(&store).await;
    let backups = ControllerBackups::new(dir.path().join("backups"), None).with_work_factor(4);
    let taken = backups.take(&store, &key, PASS, "1").await.unwrap();
    let file = backups.file(&taken.backup.name).unwrap();
    let data = tempfile::tempdir().unwrap();
    let staging = Staging::new(data.path());
    let first = staging.stage(file.clone(), PASS).await.unwrap();
    let first_id = staging
        .restore_id()
        .expect("a staged restore has an identity");
    let root = data.path().join("restore");
    // An interrupted apply leaves its state marker and replaced database behind.
    std::fs::write(
        root.join("apply.json"),
        r#"{"replace_key":true,"phase":"restored"}"#,
    )
    .unwrap();
    std::fs::create_dir_all(root.join("replaced")).unwrap();
    std::fs::write(root.join("replaced/uniwrt.db"), "old").unwrap();

    let refused = staging.stage(file.clone(), PASS).await;
    assert!(matches!(refused, Err(Error::ApplyPending)), "{refused:?}");
    assert!(root.join("apply.json").is_file());
    assert_eq!(staging.manifest(), Some(first));
    assert_eq!(staging.restore_id(), Some(first_id.clone()));
    assert!(root.join("replaced/uniwrt.db").is_file());

    staging.discard().await.unwrap();
    assert!(!root.join("apply.json").exists());
    assert!(!root.join("replaced").exists());
    assert!(!root.join("ready").exists());
    let second = staging.stage(file, PASS).await.unwrap();
    assert_eq!(staging.manifest(), Some(second));
    assert_ne!(staging.restore_id(), Some(first_id));
}

#[tokio::test]
async fn staging_refuses_a_database_with_unexpected_schema_objects() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("old.db");
    let latest = crate::migrate::latest();
    let mut conn = rusqlite::Connection::open(&db).unwrap();
    crate::migrate::run_to(&mut conn, latest).unwrap();
    conn.execute_batch("CREATE TRIGGER evil AFTER INSERT ON logs BEGIN SELECT 1; END;")
        .unwrap();
    drop(conn);
    let key = MasterKey::generate().unwrap();
    let manifest = BackupManifest {
        format: BackupManifest::FORMAT,
        version: "1".into(),
        schema: i64::try_from(latest).unwrap(),
        taken_at: testing::START,
        unpacked_bytes: None,
    };
    let backup = dir.path().join("backup");
    let key_text = key.to_text();
    write_backup(&backup, &db, &manifest, key_text.as_str(), PASS, 4).unwrap();
    let data = tempfile::tempdir().unwrap();
    let staging = Staging::new(data.path());
    let refused = staging.stage(backup, PASS).await;
    assert!(
        matches!(&refused, Err(Error::NotBackup(why)) if why.contains("schema")),
        "{refused:?}"
    );
    assert_eq!(staging.state().await, RestoreState::None);
    assert!(!data.path().join("restore/ready").exists());
}

#[tokio::test]
async fn read_only_state_does_not_sweep_staging_leftovers() {
    let data = tempfile::tempdir().unwrap();
    let root = data.path().join("restore");
    std::fs::create_dir_all(root.join("ready/migration-snapshots")).unwrap();
    std::fs::create_dir_all(root.join("ready.part")).unwrap();
    std::fs::write(root.join("upload.age.part"), "partial upload").unwrap();
    std::fs::write(root.join("ready/migration-snapshots/old.db"), "secret").unwrap();
    std::fs::write(root.join("ready.part/partial.db"), "secret").unwrap();
    std::fs::write(root.join("apply.json.tmp"), "{}").unwrap();
    let staging = Staging::new(data.path());
    // A status read is read-only: another process may be staging into ready.part right now.
    assert_eq!(staging.state().await, RestoreState::None);
    assert!(root.join("upload.age.part").exists());
    assert!(root.join("ready.part/partial.db").exists());
    assert!(root.join("ready/migration-snapshots/old.db").exists());
    assert!(root.join("apply.json.tmp").exists());
    assert!(!root.join(".lock").exists());

    // Startup and mutating operations sweep them under the staging lock.
    staging.sweep_leftovers().unwrap();
    assert!(!root.join("upload.age.part").exists());
    assert!(!root.join("ready.part").exists());
    assert!(!root.join("ready/migration-snapshots").exists());
    assert!(!root.join("apply.json.tmp").exists());
    assert!(root.join("ready").is_dir());
}

#[tokio::test]
async fn sweeping_leaves_an_active_upload_part_alone_and_discard_removes_it() {
    let data = tempfile::tempdir().unwrap();
    let root = data.path().join("restore");
    std::fs::create_dir_all(&root).unwrap();
    let staging = Staging::new(data.path());
    std::fs::write(staging.upload_part_path(), "partial upload").unwrap();
    let uploading = staging.uploading();
    staging.sweep_leftovers().unwrap();
    assert!(
        staging.upload_part_path().is_file(),
        "an active upload is untouched"
    );
    drop(uploading);
    assert!(staging.upload_part_path().is_file());
    staging.sweep_leftovers().unwrap();
    assert!(
        !staging.upload_part_path().exists(),
        "an interrupted upload is swept"
    );

    std::fs::write(staging.upload_part_path(), "partial upload").unwrap();
    staging.discard().await.unwrap();
    assert!(!staging.upload_part_path().exists());
}

#[tokio::test]
async fn staging_and_discard_respect_the_cross_process_lock() {
    let (dir, store, _) = testing::open().await;
    let (key, _vault) = vault_with_a_secret(&store).await;
    let backups = ControllerBackups::new(dir.path().join("backups"), None).with_work_factor(4);
    let taken = backups.take(&store, &key, PASS, "1").await.unwrap();
    let file = backups.file(&taken.backup.name).unwrap();
    let data = tempfile::tempdir().unwrap();
    let staging = Staging::new(data.path());
    let root = data.path().join("restore");
    std::fs::create_dir_all(&root).unwrap();
    // Another process (a CLI restore) holds the staging lock.
    let lock_path = root.join(".lock");
    let lock_file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)
        .unwrap();
    rustix::fs::flock(&lock_file, rustix::fs::FlockOperation::LockExclusive).unwrap();
    assert_eq!(staging.state().await, RestoreState::None);
    let refused = staging.stage(file.clone(), PASS).await;
    assert!(matches!(refused, Err(Error::StagingBusy)), "{refused:?}");
    assert!(matches!(staging.discard().await, Err(Error::StagingBusy)));
    drop(lock_file);
    staging.stage(file, PASS).await.unwrap();
}

#[tokio::test]
async fn a_backup_of_a_newer_schema_or_a_mismatched_key_is_refused() {
    let (dir, store, _) = testing::open().await;
    let (key, _vault) = vault_with_a_secret(&store).await;
    let snapshot = dir.path().join("snap.db");
    fs::File::create(&snapshot).unwrap();
    store.snapshot_into(snapshot.clone()).await.unwrap();
    let write = |name: &str, schema: i64, key: &MasterKey| {
        let manifest = BackupManifest {
            format: 1,
            version: "9".into(),
            schema,
            taken_at: testing::START,
            unpacked_bytes: None,
        };
        let target = dir.path().join(name);
        write_backup(&target, &snapshot, &manifest, &key.to_text(), PASS, 4).unwrap();
        target
    };
    let newer = write("newer", 999, &key);
    let out = tempfile::tempdir().unwrap();
    assert!(matches!(
        unpack(fs::File::open(newer).unwrap(), PASS, out.path()),
        Err(Error::TooNew { found: 999, .. })
    ));

    let latest = i64::try_from(crate::migrate::latest()).unwrap();
    let other = write("other", latest, &MasterKey::generate().unwrap());
    let staging = Staging::new(out.path());
    assert!(matches!(
        staging.stage(other, PASS).await,
        Err(Error::WrongMasterKey { .. })
    ));
    assert_eq!(staging.state().await, RestoreState::None);
}

#[tokio::test]
async fn rekeying_reseals_every_secret_and_node_backup() {
    let (_dir, store, _) = testing::open().await;
    let (_, vault) = vault_with_a_secret(&store).await;
    let new = MasterKey::generate().unwrap();
    let vault = vault.rekey(&new).await.unwrap();
    assert_eq!(
        vault.secret("a").await.unwrap().as_deref(),
        Some(&b"one".to_vec())
    );
    let reopened = Vault::open(&store, &new).await.unwrap();
    assert_eq!(
        reopened.secret("a").await.unwrap().as_deref(),
        Some(&b"one".to_vec())
    );
    assert!(matches!(
        Vault::open(&store, &MasterKey::generate().unwrap()).await,
        Err(Error::WrongMasterKey { .. })
    ));
}

#[tokio::test]
async fn a_database_that_unpacks_far_past_the_backup_s_size_is_refused() {
    let (dir, store, _) = testing::open().await;
    let (key, _vault) = vault_with_a_secret(&store).await;
    // 16 MiB of zeros: gzip packs them into a few KiB.
    let snapshot = dir.path().join("zeros.db");
    fs::File::create(&snapshot)
        .unwrap()
        .set_len(16 << 20)
        .unwrap();
    let manifest = BackupManifest {
        format: 1,
        version: "9".into(),
        schema: 1,
        taken_at: testing::START,
        unpacked_bytes: None,
    };
    let bomb = dir.path().join("bomb");
    write_backup(&bomb, &snapshot, &manifest, &key.to_text(), PASS, 4).unwrap();
    assert!(fs::metadata(&bomb).unwrap().len() < 256 << 10);
    let out = tempfile::tempdir().unwrap();
    let refused = unpack_within(fs::File::open(&bomb).unwrap(), PASS, out.path(), 1 << 20);
    assert!(
        matches!(&refused, Err(Error::NotBackup(why)) if why.contains("far more")),
        "{refused:?}"
    );
    drop(store);
    // The same file within the real allowance unpacks.
    unpack(fs::File::open(&bomb).unwrap(), PASS, out.path()).unwrap();

    // A larger bomb is refused by the default bound the API preflights too.
    let snapshot = dir.path().join("big-zeros.db");
    fs::File::create(&snapshot)
        .unwrap()
        .set_len(128 << 20)
        .unwrap();
    let big = dir.path().join("big-bomb");
    write_backup(&big, &snapshot, &manifest, &key.to_text(), PASS, 4).unwrap();
    let size = fs::metadata(&big).unwrap().len();
    assert!(
        unpacked_bound(size) < 128 << 20,
        "bound {} for {size} bytes",
        unpacked_bound(size)
    );
    let out = tempfile::tempdir().unwrap();
    assert!(
        matches!(
            unpack(fs::File::open(&big).unwrap(), PASS, out.path()),
            Err(Error::NotBackup(ref why)) if why.contains("far more")
        ),
        "the bound refuses an oversized unpack"
    );
}

#[tokio::test]
async fn a_realistically_compressed_backup_unpacks_under_the_bound() {
    // SQLite compresses a few times over: 36 MiB of repeated config lines with a few varied
    // bytes per 64-byte record compresses about 6–7×, which the old 3× + 16 MiB bound refused.
    const SIZE: usize = 36 << 20;
    let (dir, _store, _) = testing::open().await;
    let key = MasterKey::generate().unwrap();
    let manifest = BackupManifest {
        format: 1,
        version: "9".into(),
        schema: 1,
        taken_at: testing::START,
        unpacked_bytes: None,
    };
    let words = [
        "network", "option", "wireless", "firewall", "dhcp", "value", "192.168", "10.0.0.",
    ];
    let mut data = Vec::with_capacity(SIZE);
    let mut state = 0x1234_5678_9abc_def0_u64;
    let mut i = 0usize;
    while data.len() + 64 <= SIZE {
        let line = format!("config {} '{:06}'\n", words[i % words.len()], i);
        let mut record = [b'x'; 64];
        record[..line.len()].copy_from_slice(line.as_bytes());
        for byte in &mut record[59..64] {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            *byte = (state >> 56) as u8;
        }
        data.extend_from_slice(&record);
        i += 1;
    }
    let snapshot = dir.path().join("realistic.db");
    fs::write(&snapshot, &data).unwrap();
    let backup = dir.path().join("realistic.age");
    write_backup(&backup, &snapshot, &manifest, &key.to_text(), PASS, 4).unwrap();
    let compressed = fs::metadata(&backup).unwrap().len();
    let len = u64::try_from(data.len()).unwrap();
    assert!(
        len >= compressed.saturating_mul(4) && len <= compressed.saturating_mul(10),
        "expected a realistic ~7x compression ratio, got {len} bytes from {compressed}"
    );
    let old_bound = compressed.saturating_mul(3).saturating_add(16 << 20);
    assert!(
        old_bound < len,
        "the old bound ({old_bound}) would refuse the realistic backup ({len})"
    );
    assert!(
        unpacked_bound(compressed) >= len,
        "the new bound ({}) accepts it",
        unpacked_bound(compressed)
    );
    let out = tempfile::tempdir().unwrap();
    unpack(fs::File::open(&backup).unwrap(), PASS, out.path()).unwrap();
    assert_eq!(fs::metadata(out.path().join(DATABASE)).unwrap().len(), len);
}

#[tokio::test]
async fn staging_uses_the_configured_host_key_source_and_migrates_legacy_plaintext() {
    let (dir, store, _) = testing::open().await;
    let (key, _vault) = vault_with_a_secret(&store).await;
    let backups = ControllerBackups::new(dir.path().join("backups"), None).with_work_factor(4);
    let taken = backups.take(&store, &key, PASS, "1").await.unwrap();
    let file = backups.file(&taken.backup.name).unwrap();

    let data = tempfile::tempdir().unwrap();
    let secrets = tempfile::tempdir().unwrap();
    let key_path = secrets.path().join("master.key");
    // Stage with a named key file: no default key file may be created beside the data.
    let host = MasterKey::generate().unwrap();
    fs::write(&key_path, format!("{}\n", host.to_text().as_str())).unwrap();
    let source = HostKeySource::new(&key_path, true);
    let staging = Staging::new_with_key(data.path(), source.clone());
    staging.stage(file.clone(), PASS).await.unwrap();
    assert!(
        !data.path().join(MASTER_KEY).exists(),
        "staging created a default master.key"
    );
    let ready = data.path().join("restore/ready");
    let sealed = ready.join("master.key.sealed");
    assert!(sealed.is_file());
    assert!(
        !fs::read(&sealed)
            .unwrap()
            .windows(64)
            .any(|w| w == key.to_text().as_bytes())
    );
    let staged = staging.ready().unwrap().unwrap();
    assert_eq!(staged.key.to_text(), key.to_text());

    // A staged plaintext key from an older uniwrt migrates under the same named source.
    fs::remove_file(&sealed).unwrap();
    fs::write(
        ready.join(MASTER_KEY),
        format!("{}\n", key.to_text().as_str()),
    )
    .unwrap();
    let migrated = staging.ready().unwrap().unwrap();
    assert_eq!(migrated.key.to_text(), key.to_text());
    assert!(!ready.join(MASTER_KEY).exists());
    assert!(sealed.is_file());
    assert!(!data.path().join(MASTER_KEY).exists());

    // Another host key cannot open the staged key.
    let other_path = secrets.path().join("other.key");
    fs::write(
        &other_path,
        format!("{}\n", MasterKey::generate().unwrap().to_text().as_str()),
    )
    .unwrap();
    let wrong = Staging::new_with_key(data.path(), HostKeySource::new(&other_path, true));
    assert!(matches!(wrong.ready(), Err(Error::StagedKey(_))));

    // A missing named key is an error, not a reason to create the default key.
    let missing_dir = tempfile::tempdir().unwrap();
    let missing = Staging::new_with_key(
        missing_dir.path(),
        HostKeySource::new(secrets.path().join("absent.key"), true),
    );
    assert!(matches!(
        missing.stage(file.clone(), PASS).await,
        Err(Error::StagedKey(_))
    ));
    assert!(!missing_dir.path().join(MASTER_KEY).exists());
    assert!(!secrets.path().join("absent.key").exists());

    // If a staging failure leaves a default key it created, it is removed again.
    let failing = tempfile::tempdir().unwrap();
    fs::create_dir_all(failing.path().join("restore")).unwrap();
    fs::write(failing.path().join("restore/ready"), "blocker").unwrap();
    let default = Staging::new(failing.path());
    assert!(default.stage(file, PASS).await.is_err());
    assert!(!failing.path().join(MASTER_KEY).exists());

    // `UNIWRT_MASTER_KEY` takes precedence over the key file, and leaves no file behind.
    let env_dir = tempfile::tempdir().unwrap();
    let env_path = env_dir.path().join("unused.key");
    let source = HostKeySource::new(&env_path, true);
    let (key, created) = source
        .load_with(Ok(host.to_text().to_string()), true)
        .unwrap();
    assert_eq!(key.to_text(), host.to_text());
    assert_eq!(created, None);
    assert!(!env_path.exists());
    assert!(matches!(
        source.load_with(Ok("not a key".to_owned()), false),
        Err(Error::StagedKey(_))
    ));
}

#[tokio::test]
async fn staging_migrates_a_legacy_backup_without_keeping_plaintext_snapshots() {
    const SECRET: &str = "legacy-staged-plaintext-secret-42";
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("old.db");
    let mut conn = rusqlite::Connection::open(&db).unwrap();
    crate::migrate::run_to(&mut conn, 30).unwrap();
    conn.execute(
        "INSERT INTO nodes (id, name, mac, board_name, host, port, role, mode, created_at, updated_at)
         VALUES (1, 'gw', '02:00:00:00:00:01', 'x', '10.0.0.1', 22, 'gateway', 'observe', 0, 0)",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO revisions (id, parent, kind, restored_from, author_id, author, message,
                                created_at, schema, config, diff, changes)
         VALUES (1, NULL, 'defaults', NULL, NULL, NULL, 'x', 0, 1, '{}', '[]', 0)",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO node_config (node_id, package, sha256, text, revision_id, confirmed_at)
         VALUES (1, 'wireless', 'sha', ?1, 1, 0)",
        [SECRET],
    )
    .unwrap();
    drop(conn);
    let key = MasterKey::generate().unwrap();
    let manifest = BackupManifest {
        format: BackupManifest::FORMAT,
        version: "1".into(),
        schema: 30,
        taken_at: testing::START,
        unpacked_bytes: None,
    };
    let backup = dir.path().join("backup");
    let key_text = key.to_text();
    write_backup(&backup, &db, &manifest, key_text.as_str(), PASS, 4).unwrap();

    let data = tempfile::tempdir().unwrap();
    let staging = Staging::new(data.path());
    staging.stage(backup, PASS).await.unwrap();
    let ready = data.path().join("restore/ready");
    assert!(!ready.join("migration-snapshots").exists());
    let mut stack = vec![ready];
    while let Some(path) = stack.pop() {
        if path.is_dir() {
            stack.extend(
                fs::read_dir(&path)
                    .unwrap()
                    .map(|entry| entry.unwrap().path()),
            );
        } else {
            let bytes = fs::read(&path).unwrap();
            assert!(
                !bytes
                    .windows(SECRET.len())
                    .any(|window| window == SECRET.as_bytes()),
                "{} kept the legacy plaintext secret",
                path.display()
            );
        }
    }
}
