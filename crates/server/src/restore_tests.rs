use std::{fs, sync::Arc};

use uniwrt_core::SystemClock;
use uniwrt_store::{
    MasterKey, Store, Vault, VaultRepo as _,
    controller_backup::{ControllerBackups, HostKeySource, Staging},
};
use zeroize::Zeroizing;

use super::{KeyFile, apply_staged, apply_staged_inner, install_restored_key};
use crate::master_key;

const PASS: &[u8] = b"a long passphrase";

/// A backup of a database holding secret `a`, sealed under the key returned.
async fn backup(dir: &std::path::Path) -> (std::path::PathBuf, MasterKey) {
    backup_with(dir, b"one").await
}

async fn backup_with(dir: &std::path::Path, value: &[u8]) -> (std::path::PathBuf, MasterKey) {
    let store = Store::open(dir.join("old.db"), Arc::new(SystemClock))
        .await
        .unwrap();
    let key = MasterKey::generate().unwrap();
    let vault = Vault::open(&store, &key).await.unwrap();
    vault
        .put_secret("a", Zeroizing::new(value.to_vec()))
        .await
        .unwrap();
    let backups = ControllerBackups::new(dir.join("backups"), None).with_work_factor(4);
    let taken = backups.take(&store, &key, PASS, "1").await.unwrap();
    store.close().await;
    (backups.file(&taken.backup.name).unwrap(), key)
}

async fn secret(data: &std::path::Path, key: &MasterKey) -> Option<Vec<u8>> {
    let store = Store::open(data.join("uniwrt.db"), Arc::new(SystemClock))
        .await
        .unwrap();
    let value = Vault::open(&store, key)
        .await
        .unwrap()
        .secret("a")
        .await
        .unwrap();
    store.close().await;
    value.map(|v| v.to_vec())
}

#[tokio::test]
async fn a_staged_restore_replaces_the_database_and_key_and_keeps_them_aside() {
    let src = tempfile::tempdir().unwrap();
    let (file, key) = backup(src.path()).await;
    let data = tempfile::tempdir().unwrap();
    // The host's own database and key, to be replaced.
    fs::write(data.path().join("uniwrt.db"), "old").unwrap();
    fs::write(data.path().join("uniwrt.db-wal"), "old wal").unwrap();
    let key_path = data.path().join("master.key");
    master_key::write(&key_path, &MasterKey::generate().unwrap()).unwrap();
    let old_key = fs::read_to_string(&key_path).unwrap();
    let key_file = KeyFile {
        path: &key_path,
        named: false,
    };

    // Nothing staged: nothing happens.
    apply_staged(data.path(), &key_file).await.unwrap();
    assert_eq!(
        fs::read_to_string(data.path().join("uniwrt.db")).unwrap(),
        "old"
    );

    Staging::new(data.path()).stage(file, PASS).await.unwrap();
    apply_staged(data.path(), &key_file).await.unwrap();
    assert_eq!(
        fs::read_to_string(&key_path).unwrap().trim(),
        key.to_text().as_str()
    );
    assert_eq!(
        secret(data.path(), &key).await.as_deref(),
        Some(&b"one"[..])
    );
    let previous = data.path().join("restore/previous");
    assert_eq!(
        fs::read_to_string(previous.join("uniwrt.db")).unwrap(),
        "old"
    );
    assert_eq!(
        fs::read_to_string(previous.join("uniwrt.db-wal")).unwrap(),
        "old wal"
    );
    assert_eq!(
        fs::read_to_string(previous.join("master.key")).unwrap(),
        old_key
    );
    assert!(!data.path().join("restore/ready").exists());
    // Applied once only.
    apply_staged(data.path(), &key_file).await.unwrap();
    assert_eq!(
        secret(data.path(), &key).await.as_deref(),
        Some(&b"one"[..])
    );
}

#[tokio::test]
async fn a_host_that_names_its_own_key_keeps_it_and_the_vault_is_resealed() {
    let src = tempfile::tempdir().unwrap();
    let (file, _) = backup(src.path()).await;
    let data = tempfile::tempdir().unwrap();
    let secrets = tempfile::tempdir().unwrap();
    let key_path = secrets.path().join("master.key");
    let host = MasterKey::generate().unwrap();
    master_key::write(&key_path, &host).unwrap();
    let text = fs::read_to_string(&key_path).unwrap();

    let staging = Staging::new_with_key(data.path(), HostKeySource::new(&key_path, true));
    staging.stage(file, PASS).await.unwrap();
    assert!(
        !data.path().join("master.key").exists(),
        "staging with --master-key-file created a stray default key"
    );
    apply_staged(
        data.path(),
        &KeyFile {
            path: &key_path,
            named: true,
        },
    )
    .await
    .unwrap();
    assert_eq!(fs::read_to_string(&key_path).unwrap(), text);
    assert_eq!(
        secret(data.path(), &host).await.as_deref(),
        Some(&b"one"[..])
    );
    assert!(!data.path().join("restore/previous/master.key").exists());
    assert!(!data.path().join("master.key").exists());
}

#[tokio::test]
async fn the_cli_restore_key_source_matches_the_servers() {
    let dir = std::path::Path::new("/srv/uniwrt");
    let default = super::key_source(dir, None);
    assert_eq!(default.path(), dir.join("master.key"));
    assert!(!default.named());
    let named_path = std::path::Path::new("/run/secrets/master.key");
    let named = super::key_source(dir, Some(named_path));
    assert_eq!(named.path(), named_path);
    assert!(named.named());
}

#[tokio::test]
async fn a_crash_at_any_restore_step_resumes_without_losing_the_old_database_or_key() {
    for crash_after in 0..=8 {
        let src = tempfile::tempdir().unwrap();
        let (file, backup_key) = backup(src.path()).await;
        let data = tempfile::tempdir().unwrap();
        fs::write(data.path().join("uniwrt.db"), "old").unwrap();
        fs::write(data.path().join("uniwrt.db-wal"), "old wal").unwrap();
        let key_path = data.path().join("master.key");
        master_key::write(&key_path, &MasterKey::generate().unwrap()).unwrap();
        let old_key_text = fs::read_to_string(&key_path).unwrap();
        // An earlier restore's previous copy: it must survive until the new restore is in place.
        let previous = data.path().join("restore/previous");
        fs::create_dir_all(&previous).unwrap();
        fs::write(previous.join("uniwrt.db"), "older").unwrap();
        fs::write(previous.join("master.key"), "older key").unwrap();

        Staging::new(data.path()).stage(file, PASS).await.unwrap();
        let key_file = KeyFile {
            path: &key_path,
            named: false,
        };
        let err = apply_staged_inner(data.path(), &key_file, Some(crash_after))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("injected"), "{err:#}");
        if crash_after < 6 {
            assert_eq!(
                fs::read_to_string(previous.join("uniwrt.db")).unwrap(),
                "older",
                "previous copy was cleared before the restore was in place (step {crash_after})"
            );
            assert!(
                data.path().join("uniwrt.db").is_file()
                    || data.path().join("restore/replaced/uniwrt.db").is_file(),
                "the old database was lost at step {crash_after}"
            );
        }
        // Resuming finishes the restore idempotently.
        if let Err(err) = apply_staged_inner(data.path(), &key_file, None).await {
            panic!("step {crash_after}: {err:#}");
        }
        assert_eq!(
            secret(data.path(), &backup_key).await.as_deref(),
            Some(&b"one"[..]),
            "step {crash_after}"
        );
        assert_eq!(
            fs::read_to_string(previous.join("uniwrt.db")).unwrap(),
            "old",
            "step {crash_after}"
        );
        assert_eq!(
            fs::read_to_string(previous.join("master.key")).unwrap(),
            old_key_text,
            "the old key was overwritten or lost (step {crash_after})"
        );
        assert!(!data.path().join("restore/ready").exists());
        assert!(!data.path().join("restore/apply.json").exists());
        assert!(!data.path().join("restore/replaced").exists());
        // A second apply after completion is a no-op.
        apply_staged_inner(data.path(), &key_file, None)
            .await
            .unwrap();
        assert_eq!(
            secret(data.path(), &backup_key).await.as_deref(),
            Some(&b"one"[..])
        );
    }
}

#[tokio::test]
async fn a_restore_staged_over_an_interrupted_apply_is_refused_until_discarded() {
    let src_a = tempfile::tempdir().unwrap();
    let (file_a, key_a) = backup_with(src_a.path(), b"one").await;
    let src_b = tempfile::tempdir().unwrap();
    let (file_b, key_b) = backup_with(src_b.path(), b"two").await;
    let data = tempfile::tempdir().unwrap();
    fs::write(data.path().join("uniwrt.db"), "old").unwrap();
    fs::write(data.path().join("uniwrt.db-wal"), "old wal").unwrap();
    let key_path = data.path().join("master.key");
    master_key::write(&key_path, &MasterKey::generate().unwrap()).unwrap();
    let key_file = KeyFile {
        path: &key_path,
        named: false,
    };
    Staging::new(data.path()).stage(file_a, PASS).await.unwrap();
    let err = apply_staged_inner(data.path(), &key_file, Some(5))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("injected"), "{err:#}");
    assert!(data.path().join("restore/apply.json").is_file());

    let staging = Staging::new(data.path());
    let refused = staging.stage(file_b.clone(), PASS).await;
    assert!(
        matches!(refused, Err(uniwrt_store::Error::ApplyPending)),
        "{refused:?}"
    );
    assert!(data.path().join("restore/apply.json").is_file());

    // Discarding the interrupted restore clears its state and replaced files, so the new backup
    // stages and applies cleanly instead of pairing its key with the old database.
    staging.discard().await.unwrap();
    assert!(!data.path().join("restore/apply.json").exists());
    assert!(!data.path().join("restore/replaced").exists());
    staging.stage(file_b, PASS).await.unwrap();
    apply_staged(data.path(), &key_file).await.unwrap();
    assert_eq!(
        secret(data.path(), &key_b).await.as_deref(),
        Some(&b"two"[..])
    );
    assert_eq!(
        fs::read_to_string(data.path().join("restore/previous/master.key"))
            .unwrap()
            .trim(),
        key_a.to_text().as_str(),
        "the previous copy is the restore that B replaced"
    );
    assert!(!data.path().join("restore/apply.json").exists());
    assert!(!data.path().join("restore/ready").exists());
}

#[test]
fn installing_a_restored_key_does_not_preserve_it_as_the_old_key() {
    let dir = tempfile::tempdir().unwrap();
    let key_path = dir.path().join("master.key");
    let key = MasterKey::generate().unwrap();
    master_key::write(&key_path, &key).unwrap();
    let old_key = dir.path().join("replaced/master.key");
    install_restored_key(&key_path, &old_key, Some(&key), None).unwrap();
    assert!(
        !old_key.exists(),
        "the restored key must not be saved as old"
    );
    assert_eq!(
        fs::read_to_string(&key_path).unwrap().trim(),
        key.to_text().as_str()
    );
}

#[tokio::test]
async fn a_crash_after_replacing_a_key_with_no_old_key_leaves_no_previous_key() {
    let src = tempfile::tempdir().unwrap();
    let (file, backup_key) = backup(src.path()).await;
    let data = tempfile::tempdir().unwrap();
    fs::write(data.path().join("uniwrt.db"), "old").unwrap();
    fs::write(data.path().join("uniwrt.db-wal"), "old wal").unwrap();
    let key_path = data.path().join("master.key");
    master_key::write(&key_path, &MasterKey::generate().unwrap()).unwrap();
    let key_file = KeyFile {
        path: &key_path,
        named: false,
    };
    Staging::new(data.path()).stage(file, PASS).await.unwrap();
    let err = apply_staged_inner(data.path(), &key_file, Some(8))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("injected"), "{err:#}");
    // The host had no old key file, so no old key was preserved; the restored key is already in
    // place when the crash hits.
    fs::remove_file(data.path().join("restore/replaced/master.key")).unwrap();
    apply_staged_inner(data.path(), &key_file, None)
        .await
        .unwrap();
    assert_eq!(
        secret(data.path(), &backup_key).await.as_deref(),
        Some(&b"one"[..])
    );
    let previous = data.path().join("restore/previous");
    assert_eq!(
        fs::read_to_string(previous.join("uniwrt.db")).unwrap(),
        "old"
    );
    assert!(
        !previous.join("master.key").exists(),
        "the restored key was preserved as the previous key"
    );
    assert!(!data.path().join("restore/apply.json").exists());
}

#[tokio::test]
async fn a_restore_replaced_after_an_interrupted_apply_is_refused() {
    let src = tempfile::tempdir().unwrap();
    let (file, _) = backup(src.path()).await;
    let data = tempfile::tempdir().unwrap();
    fs::write(data.path().join("uniwrt.db"), "old").unwrap();
    let key_path = data.path().join("master.key");
    master_key::write(&key_path, &MasterKey::generate().unwrap()).unwrap();
    let key_file = KeyFile {
        path: &key_path,
        named: false,
    };
    Staging::new(data.path()).stage(file, PASS).await.unwrap();
    let err = apply_staged_inner(data.path(), &key_file, Some(2))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("injected"), "{err:#}");
    fs::write(data.path().join("restore/ready/restore.id"), "different\n").unwrap();
    let err = apply_staged_inner(data.path(), &key_file, None)
        .await
        .unwrap_err();
    assert!(
        format!("{err:#}").contains("staged restore changed"),
        "{err:#}"
    );
}
