//! Regression tests for a staged controller restore: an interrupted rekey retries with the
//! host's key, and no plaintext backup key is left beside the staged database.

use std::{fs, sync::Arc};

use uniwrt_core::{MacAddr, SystemClock, Timestamp};
use uniwrt_model::{
    inventory::BackupReason,
    node::{NewNode, NodeRole},
};
use uniwrt_store::{
    BackupRepo as _, MasterKey, NodeRepo as _, Store, Vault, VaultRepo as _,
    controller_backup::{ControllerBackups, HostKeySource, Staging},
};
use zeroize::Zeroizing;

use super::{KeyFile, apply_staged};
use crate::master_key;

const PASS: &[u8] = b"a long passphrase";

/// A backup of a database holding secret `a`, sealed under the key returned.
async fn backup(dir: &std::path::Path) -> (std::path::PathBuf, MasterKey) {
    let store = Store::open(dir.join("old.db"), Arc::new(SystemClock))
        .await
        .unwrap();
    let key = MasterKey::generate().unwrap();
    let vault = Vault::open(&store, &key).await.unwrap();
    vault
        .put_secret("a", Zeroizing::new(b"one".to_vec()))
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
async fn a_rekey_interrupted_before_cleanup_is_retried_with_the_host_key() {
    let src = tempfile::tempdir().unwrap();
    let (file, staged_key) = backup(src.path()).await;
    let data = tempfile::tempdir().unwrap();
    let secrets = tempfile::tempdir().unwrap();
    let key_path = secrets.path().join("master.key");
    let host = MasterKey::generate().unwrap();
    master_key::write(&key_path, &host).unwrap();

    let staging = Staging::new_with_key(data.path(), HostKeySource::new(&key_path, true));
    staging.stage(file, PASS).await.unwrap();
    assert!(!data.path().join("master.key").exists());
    // The staged backup's key is sealed, not left in plaintext beside the staged database.
    let ready = data.path().join("restore/ready");
    assert!(!ready.join("master.key").exists());
    assert!(ready.join("master.key.sealed").is_file());
    for name in ["master.key.sealed", "uniwrt.db"] {
        let bytes = fs::read(ready.join(name)).unwrap();
        assert!(
            !bytes
                .windows(staged_key.to_text().len())
                .any(|window| window == staged_key.to_text().as_bytes()),
            "{name} contains the backup's master key"
        );
    }

    // Simulate a crash after the rekey transaction committed, before the staged restore was
    // cleaned up: the staged database is now sealed under the host key.
    let database = ready.join("uniwrt.db");
    let store = Store::open(&database, Arc::new(SystemClock)).await.unwrap();
    let rekeyed = Vault::open(&store, &staged_key)
        .await
        .unwrap()
        .rekey(&host)
        .await;
    store.close().await;
    rekeyed.unwrap();

    apply_staged(
        data.path(),
        &KeyFile {
            path: &key_path,
            named: true,
        },
    )
    .await
    .unwrap();
    assert_eq!(
        secret(data.path(), &host).await.as_deref(),
        Some(&b"one"[..])
    );
    assert!(!ready.exists());
}

/// A backup whose database holds a sealed node backup but no vault-table secret, sealed under
/// the key returned.
async fn backup_with_empty_vault(dir: &std::path::Path) -> (std::path::PathBuf, MasterKey) {
    let store = Store::open(dir.join("old.db"), Arc::new(SystemClock))
        .await
        .unwrap();
    let key = MasterKey::generate().unwrap();
    let vault = Vault::open(&store, &key).await.unwrap();
    let node = store
        .create_node(NewNode {
            name: "ap".to_owned(),
            mac: MacAddr::new([2, 0, 0, 0, 0, 9]),
            board_name: "x".to_owned(),
            host: "10.0.0.9".to_owned(),
            port: 22,
            role: NodeRole::Ap,
        })
        .await
        .unwrap();
    let backup = vault
        .seal_backup(
            BackupReason::Manual,
            Timestamp::from_unix_secs(1_800_000_000),
            b"config",
            None,
        )
        .unwrap();
    store.keep_backup(node.id, backup).await.unwrap();
    let backups = ControllerBackups::new(dir.join("backups"), None).with_work_factor(4);
    let taken = backups.take(&store, &key, PASS, "1").await.unwrap();
    store.close().await;
    (backups.file(&taken.backup.name).unwrap(), key)
}

#[tokio::test]
async fn a_rekey_interrupted_with_an_empty_vault_table_is_retried_with_the_host_key() {
    let src = tempfile::tempdir().unwrap();
    let (file, staged_key) = backup_with_empty_vault(src.path()).await;
    let data = tempfile::tempdir().unwrap();
    let secrets = tempfile::tempdir().unwrap();
    let key_path = secrets.path().join("master.key");
    let host = MasterKey::generate().unwrap();
    master_key::write(&key_path, &host).unwrap();

    let staging = Staging::new_with_key(data.path(), HostKeySource::new(&key_path, true));
    staging.stage(file, PASS).await.unwrap();
    let ready = data.path().join("restore/ready");
    let database = ready.join("uniwrt.db");
    // Simulate a crash after the rekey transaction committed, before the staged restore was
    // cleaned up: the staged database is now sealed under the host key, while its vault table
    // is empty so opening it lazily would still succeed with the backup's key.
    let store = Store::open(&database, Arc::new(SystemClock)).await.unwrap();
    let vault = Vault::open(&store, &staged_key).await.unwrap();
    vault.rekey(&host).await.unwrap();
    store.close().await;

    apply_staged(
        data.path(),
        &KeyFile {
            path: &key_path,
            named: true,
        },
    )
    .await
    .unwrap();
    assert!(!ready.exists());
    let store = Store::open(data.path().join("uniwrt.db"), Arc::new(SystemClock))
        .await
        .unwrap();
    Vault::open(&store, &host)
        .await
        .unwrap()
        .verify_sealed()
        .await
        .unwrap();
    store.close().await;
}
