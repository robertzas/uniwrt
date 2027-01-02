//! The vault over a real database: sealing, resealing the stub's rows and refusing a wrong key.

use std::time::Duration;

use rusqlite::params;
use zeroize::Zeroizing;

use super::{ALG, PLAIN, Vault};
use crate::{
    ApplyRepo as _, BackupRepo as _, DriftRepo as _, Error, MasterKey, NodeRepo as _,
    RevisionRepo as _, Store, VaultRepo as _, testing,
};

/// The rows as stored: name, alg and value.
async fn rows(store: &Store) -> Vec<(String, String, Vec<u8>)> {
    store
        .read(|conn| {
            Ok(conn
                .prepare("SELECT name, alg, value FROM vault ORDER BY name")?
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
                .collect::<rusqlite::Result<_>>()?)
        })
        .await
        .unwrap()
}

/// Stores a row as the M1.2 stub did.
async fn put_plain(store: &Store, name: &'static str, value: &'static [u8]) {
    store
        .write(move |conn| {
            conn.execute(
                "INSERT INTO vault (name, alg, value, created_at, updated_at)
                 VALUES (?1, ?2, ?3, 0, 0)",
                params![name, PLAIN, value],
            )?;
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn secrets_are_sealed_replaced_and_deleted_by_name() {
    let (_dir, store, clock) = testing::open().await;
    let vault = Vault::open(&store, &MasterKey::generate().unwrap())
        .await
        .unwrap();
    assert!(!store.has_sealed_secrets().await.unwrap());
    assert_eq!(vault.secret("controller/ssh_key").await.unwrap(), None);

    vault
        .put_secret("controller/ssh_key", Zeroizing::new(b"one".to_vec()))
        .await
        .unwrap();
    clock.advance(Duration::from_secs(1));
    vault
        .put_secret("controller/ssh_key", Zeroizing::new(b"two".to_vec()))
        .await
        .unwrap();
    vault
        .put_secret("other", Zeroizing::new(vec![0, 255]))
        .await
        .unwrap();
    assert!(store.has_sealed_secrets().await.unwrap());
    assert_eq!(
        vault.secret("controller/ssh_key").await.unwrap().as_deref(),
        Some(&b"two".to_vec())
    );

    for (name, alg, value) in rows(&store).await {
        assert_eq!(alg, ALG, "{name}");
        assert!(
            !value.windows(3).any(|w| w == b"two"),
            "{name} is not sealed"
        );
    }
    let (created, updated): (i64, i64) = store
        .read(|conn| {
            Ok(conn.query_row(
                "SELECT created_at, updated_at FROM vault WHERE name = 'controller/ssh_key'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(updated - created, 1_000);

    assert!(vault.delete_secret("controller/ssh_key").await.unwrap());
    assert!(!vault.delete_secret("controller/ssh_key").await.unwrap());
    assert_eq!(vault.secret("controller/ssh_key").await.unwrap(), None);
    assert_eq!(
        vault.secret("other").await.unwrap().as_deref(),
        Some(&vec![0, 255])
    );
}

#[tokio::test]
async fn opening_reseals_the_stubs_rows() {
    let (_dir, store, _) = testing::open().await;
    put_plain(&store, "controller/ssh_key", b"pem").await;
    put_plain(&store, "empty", b"").await;
    assert!(!store.has_sealed_secrets().await.unwrap());

    let key = MasterKey::generate().unwrap();
    let vault = Vault::open(&store, &key).await.unwrap();
    assert!(rows(&store).await.iter().all(|(_, alg, _)| alg == ALG));
    assert_eq!(
        vault.secret("controller/ssh_key").await.unwrap().as_deref(),
        Some(&b"pem".to_vec())
    );
    assert_eq!(
        vault.secret("empty").await.unwrap().as_deref(),
        Some(&Vec::new())
    );

    // Opening again finds nothing to reseal and leaves the rows as they are.
    let before = rows(&store).await;
    Vault::open(&store, &key).await.unwrap();
    assert_eq!(rows(&store).await, before);
}

#[tokio::test]
async fn opening_reseals_legacy_plaintext_configuration_snapshots_and_removes_them() {
    use uniwrt_core::{MacAddr, NodeId};
    use uniwrt_model::{
        node::{NewNode, NodeRole},
        site::{
            SiteConfig,
            revision::{NewRevision, RevisionKind},
        },
    };

    const SECRET: &str = "legacy-plaintext-wifi-key-4c8a";
    let (dir, store, _clock) = testing::open().await;
    let node = store
        .create_node(NewNode {
            name: "ap".to_owned(),
            mac: MacAddr::new([2, 0, 0, 0, 0, 7]),
            board_name: "x".to_owned(),
            host: "10.0.0.2".to_owned(),
            port: 22,
            role: NodeRole::Ap,
        })
        .await
        .unwrap();
    let revision = store
        .commit_revision(
            NewRevision {
                base: None,
                kind: RevisionKind::Defaults,
                restored_from: None,
                author_id: None,
                author: None,
                message: "defaults".to_owned(),
                config: SiteConfig::defaults(None),
            },
            Vec::new(),
        )
        .await
        .unwrap();
    let text = format!("config wifi-iface 'home'\n\toption key '{SECRET}'\n");
    let inserted = text.clone();
    let node_id = node.id;
    store
        .write(move |conn| {
            conn.execute(
                "INSERT INTO node_config (node_id, package, sha256, alg, value, revision_id,
                 confirmed_at) VALUES (?1, 'wireless', 'sha', ?2, ?3, ?4, 0)",
                params![node_id.get(), PLAIN, inserted.as_bytes(), revision.id.get()],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let _vault = Vault::open(&store, &MasterKey::generate().unwrap())
        .await
        .unwrap();
    let confirmed = store
        .confirmed(Some(NodeId::new(node_id.get())))
        .await
        .unwrap();
    assert_eq!(confirmed[0].text, text);
    store.close().await;
    for name in ["test.db", "test.db-wal"] {
        let path = dir.path().join(name);
        if let Ok(bytes) = std::fs::read(&path) {
            assert!(
                !bytes
                    .windows(SECRET.len())
                    .any(|window| window == SECRET.as_bytes()),
                "{name} still contains the legacy plaintext secret"
            );
        }
    }
}

#[tokio::test]
async fn rekeying_reseals_configuration_snapshots_under_the_new_key() {
    use uniwrt_core::{JobId, MacAddr};
    use uniwrt_model::{
        apply::{Applied, AppliedNode},
        drift::DriftRecord,
        node::{NewNode, NodeRole},
        site::{
            SiteConfig,
            revision::{NewRevision, RevisionKind},
        },
    };

    const SECRET: &str = "rekeyed-configuration-secret-a17f";
    let (_dir, store, _clock) = testing::open().await;
    let node = store
        .create_node(NewNode {
            name: "ap".to_owned(),
            mac: MacAddr::new([2, 0, 0, 0, 0, 8]),
            board_name: "x".to_owned(),
            host: "10.0.0.2".to_owned(),
            port: 22,
            role: NodeRole::Ap,
        })
        .await
        .unwrap();
    let revision = store
        .commit_revision(
            NewRevision {
                base: None,
                kind: RevisionKind::Defaults,
                restored_from: None,
                author_id: None,
                author: None,
                message: "defaults".to_owned(),
                config: SiteConfig::defaults(None),
            },
            Vec::new(),
        )
        .await
        .unwrap();
    let old_key = MasterKey::generate().unwrap();
    let vault = Vault::open(&store, &old_key).await.unwrap();
    let text = format!("config system\n\toption secret '{SECRET}'\n");
    store
        .record_applied(Applied {
            revision: revision.id,
            job: JobId::new(1),
            nodes: vec![AppliedNode {
                node: node.id,
                holds: true,
                host: None,
                packages: [("system".to_owned(), text.clone())].into(),
            }],
        })
        .await
        .unwrap();
    let drift = DriftRecord {
        node: node.id,
        package: "system".to_owned(),
        sha256: Some("sha".to_owned()),
        text: Some(text.clone()),
        detected_at: testing::START,
        changed_at: testing::START,
        acknowledged: None,
    };
    store.put_drift(drift.clone()).await.unwrap();

    let new_key = MasterKey::generate().unwrap();
    let vault = vault.rekey(&new_key).await.unwrap();
    assert_eq!(store.confirmed(Some(node.id)).await.unwrap()[0].text, text);
    assert_eq!(store.drifts().await.unwrap(), [drift]);
    // New writes after the rekey use the new sealer. The old key still opens the small (empty)
    // vault table lazily, but the rekeyed configuration snapshots do not open under it, while
    // the whole vault opens under the new key.
    let _ = vault.secret("absent").await.unwrap();
    let old = Vault::open(&store, &old_key).await.unwrap();
    assert!(matches!(
        old.verify_sealed().await,
        Err(Error::WrongMasterKey { .. })
    ));
    Vault::open(&store, &new_key)
        .await
        .unwrap()
        .verify_sealed()
        .await
        .unwrap();
}

#[tokio::test]
async fn a_wrong_master_key_is_refused_and_changes_nothing() {
    let (_dir, store, _) = testing::open().await;
    let vault = Vault::open(&store, &MasterKey::generate().unwrap())
        .await
        .unwrap();
    vault
        .put_secret("sealed", Zeroizing::new(b"x".to_vec()))
        .await
        .unwrap();
    put_plain(&store, "plain", b"y").await;
    let before = rows(&store).await;

    let err = Vault::open(&store, &MasterKey::generate().unwrap())
        .await
        .unwrap_err();
    assert!(
        matches!(
            err,
            Error::WrongMasterKey {
                unreadable: 1,
                total: 2
            }
        ),
        "{err:?}"
    );
    assert_eq!(rows(&store).await, before);
}

#[tokio::test]
async fn legacy_plaintext_is_removed_from_wal_free_pages_and_snapshots() {
    use std::sync::Arc;

    use uniwrt_core::ManualClock;

    const CONFIG_SECRET: &str = "legacy-configuration-secret-7f3a";
    const VAULT_SECRET: &str = "legacy-vault-secret-91c2";
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("uniwrt.db");
    // A schema-0030 database with plaintext configuration and vault secrets.
    let conn = rusqlite::Connection::open(&path).unwrap();
    let mut conn = conn;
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
        params![CONFIG_SECRET],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO vault (name, alg, value, created_at, updated_at)
         VALUES ('legacy', ?1, ?2, 0, 0)",
        params![PLAIN, VAULT_SECRET.as_bytes()],
    )
    .unwrap();
    drop(conn);

    // Opening migrates and takes the pre-0031 snapshot (still holding the plaintext).
    let clock = Arc::new(ManualClock::new(testing::START));
    let store = Store::open(&path, clock).await.unwrap();
    let snaps = crate::migrate::snapshot_dir(&path);
    let snapshots: Vec<_> = std::fs::read_dir(&snaps)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_ne!(snapshots.len(), 0);
    assert!(snapshots.iter().any(|snapshot| {
        std::fs::read(snapshot)
            .unwrap()
            .windows(CONFIG_SECRET.len())
            .any(|w| w == CONFIG_SECRET.as_bytes())
    }));

    let vault = Vault::open(&store, &MasterKey::generate().unwrap())
        .await
        .unwrap();
    assert_eq!(
        vault.secret("legacy").await.unwrap().as_deref(),
        Some(&VAULT_SECRET.as_bytes().to_vec())
    );
    // While the store is still open (before close checkpoints anything), neither the file, the
    // WAL nor a kept snapshot may hold the legacy plaintext.
    let snapshots_left: Vec<_> = std::fs::read_dir(&snaps).unwrap().collect();
    assert!(snapshots_left.is_empty(), "{snapshots_left:?}");
    for name in ["uniwrt.db", "uniwrt.db-wal", "uniwrt.db-shm"] {
        let file = dir.path().join(name);
        if let Ok(bytes) = std::fs::read(&file) {
            for secret in [CONFIG_SECRET, VAULT_SECRET] {
                assert!(
                    !bytes.windows(secret.len()).any(|w| w == secret.as_bytes()),
                    "{name} still contains a legacy plaintext secret"
                );
            }
        }
    }
    assert!(rows(&store).await.iter().all(|(_, alg, _)| alg == ALG));
    store.close().await;
}

#[tokio::test]
async fn a_pending_plaintext_cleanup_flag_is_finished_on_reopen() {
    use std::sync::Arc;

    use uniwrt_core::ManualClock;

    const SECRET: &str = "legacy-snapshot-secret-5c1e";
    let (dir, store, _) = testing::open().await;
    let path = dir.path().join("test.db");
    let snaps = crate::migrate::snapshot_dir(&path);
    std::fs::create_dir_all(&snaps).unwrap();
    let snapshot = snaps.join("test.db.v30.1.db");
    std::fs::write(&snapshot, SECRET).unwrap();
    // Simulate a crash after the reseal commit, before the vacuum and snapshot cleanup ran.
    store
        .write(|conn| {
            conn.execute(
                "INSERT INTO settings (key, value, updated_at)
                 VALUES ('store/plaintext_cleanup', 'true', 0)",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    store.close().await;

    let reopened = Store::open(&path, Arc::new(ManualClock::new(testing::START)))
        .await
        .unwrap();
    assert!(!snapshot.exists());
    let flag: bool = reopened
        .read(|conn| {
            Ok(conn.query_row(
                "SELECT EXISTS (SELECT 1 FROM settings WHERE key = 'store/plaintext_cleanup')",
                [],
                |row| row.get(0),
            )?)
        })
        .await
        .unwrap();
    assert!(!flag);
    reopened.close().await;
}

#[tokio::test]
async fn a_failed_cleanup_pass_is_left_pending_instead_of_failing_startup() {
    let (_dir, store, _) = testing::open().await;
    store
        .write(|conn| {
            conn.execute(
                "INSERT INTO settings (key, value, updated_at)
                 VALUES ('store/plaintext_cleanup', 'true', 0)",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    // Closing the store makes the pass fail, as a full disk or an I/O error would.
    store.close().await;
    super::finish_plaintext_cleanup(&store).await;
    assert!(store.cleanup_pending());
}

#[tokio::test]
async fn a_node_backup_counts_as_a_sealed_secret() {
    use uniwrt_model::{inventory::BackupReason, node::NewNode, node::NodeRole};

    let (_dir, store, _) = testing::open().await;
    let vault = Vault::open(&store, &MasterKey::generate().unwrap())
        .await
        .unwrap();
    assert!(!store.has_sealed_secrets().await.unwrap());
    let node = store
        .create_node(NewNode {
            name: "ap".to_owned(),
            mac: uniwrt_core::MacAddr::new([2, 0, 0, 0, 0, 0x33]),
            board_name: "x".to_owned(),
            host: "10.0.0.2".to_owned(),
            port: 22,
            role: NodeRole::Ap,
        })
        .await
        .unwrap();
    let backup = vault
        .seal_backup(
            BackupReason::Manual,
            testing::START,
            b"sealed tarball",
            None,
        )
        .unwrap();
    let crate::Kept::New(id) = store.keep_backup(node.id, backup).await.unwrap() else {
        panic!("a new backup");
    };
    assert!(store.has_sealed_secrets().await.unwrap());
    let new_key = MasterKey::generate().unwrap();
    let vault = vault.rekey(&new_key).await.unwrap();
    let (_, tarball) = vault.open_backup(id).await.unwrap().unwrap();
    assert_eq!(tarball.as_slice(), b"sealed tarball");
    Vault::open(&store, &new_key).await.unwrap();
    store.close().await;
}

#[tokio::test]
async fn sealed_configuration_snapshots_are_verified_when_read_not_at_open() {
    use uniwrt_model::{
        node::{NewNode, NodeRole},
        site::{
            SiteConfig,
            revision::{NewRevision, RevisionKind},
        },
    };

    let (_dir, store, _) = testing::open().await;
    let key_a = MasterKey::generate().unwrap();
    let _vault = Vault::open(&store, &key_a).await.unwrap();
    let node = store
        .create_node(NewNode {
            name: "ap4".to_owned(),
            mac: uniwrt_core::MacAddr::new([2, 0, 0, 0, 0, 4]),
            board_name: "x".to_owned(),
            host: "10.0.0.4".to_owned(),
            port: 22,
            role: NodeRole::Ap,
        })
        .await
        .unwrap()
        .id;
    let revision = store
        .commit_revision(
            NewRevision {
                base: None,
                kind: RevisionKind::Defaults,
                restored_from: None,
                author_id: None,
                author: None,
                message: "x".to_owned(),
                config: SiteConfig::defaults(None),
            },
            Vec::new(),
        )
        .await
        .unwrap();
    let key_b = MasterKey::generate().unwrap();
    let name = super::config_aad("node_config", node.get(), "wireless");
    let wrong = super::Sealer::new(&key_b).seal(&name, b"config").unwrap();
    store
        .write(move |conn| {
            conn.execute(
                "INSERT INTO node_config (node_id, package, sha256, alg, value, revision_id,
                 confirmed_at) VALUES (?1, 'wireless', 'sha', ?2, ?3, ?4, 0)",
                params![node.get(), super::ALG, wrong, revision.id.get()],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    // Opening the vault checks only the small vault table; the snapshot is not decrypted.
    let opened = Vault::open(&store, &key_a).await.unwrap();
    assert!(matches!(
        store.confirmed(Some(node)).await,
        Err(Error::Unseal { .. })
    ));
    assert!(matches!(
        opened.verify_sealed().await,
        Err(Error::WrongMasterKey {
            unreadable: 1,
            total: 1
        })
    ));
}

#[tokio::test]
async fn altered_and_unknown_rows_are_errors() {
    let (_dir, store, _) = testing::open().await;
    let vault = Vault::open(&store, &MasterKey::generate().unwrap())
        .await
        .unwrap();
    vault
        .put_secret("a", Zeroizing::new(b"x".to_vec()))
        .await
        .unwrap();
    vault
        .put_secret("b", Zeroizing::new(b"y".to_vec()))
        .await
        .unwrap();
    // A sealed value moved to another name does not open there.
    store
        .write(|conn| {
            conn.execute(
                "UPDATE vault SET value = (SELECT value FROM vault WHERE name = 'a') WHERE name = 'b'",
                [],
            )?;
            conn.execute(
                "INSERT INTO vault (name, alg, value, created_at, updated_at)
                 VALUES ('c', 'rot13', x'00', 0, 0)",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    assert!(matches!(
        vault.secret("b").await,
        Err(Error::Unseal { name }) if name == "b"
    ));
    assert!(matches!(
        vault.secret("c").await,
        Err(Error::UnknownSeal { name, alg }) if name == "c" && alg == "rot13"
    ));
    assert_eq!(
        vault.secret("a").await.unwrap().as_deref(),
        Some(&b"x".to_vec())
    );
}

#[tokio::test]
async fn opening_checks_node_backups_under_the_master_key() {
    use uniwrt_model::{
        inventory::BackupReason,
        node::{NewNode, NodeRole},
    };

    let (_dir, store, _) = testing::open().await;
    let key_a = MasterKey::generate().unwrap();
    let vault = Vault::open(&store, &key_a).await.unwrap();
    vault
        .put_secret("s", Zeroizing::new(b"x".to_vec()))
        .await
        .unwrap();
    let node = store
        .create_node(NewNode {
            name: "ap2".to_owned(),
            mac: uniwrt_core::MacAddr::new([2, 0, 0, 0, 0, 2]),
            board_name: "x".to_owned(),
            host: "10.0.0.2".to_owned(),
            port: 22,
            role: NodeRole::Ap,
        })
        .await
        .unwrap();
    let backup = vault
        .seal_backup(BackupReason::Manual, testing::START, b"tarball", None)
        .unwrap();
    let sha256 = backup.sha256().to_owned();
    let crate::Kept::New(id) = store.keep_backup(node.id, backup).await.unwrap() else {
        panic!("a new backup");
    };
    // Re-seal only the backup under another key: the vault row still opens with key A, but the
    // backup does not, so opening with A must count it as unreadable.
    let key_b = MasterKey::generate().unwrap();
    let name = format!("backup/{sha256}");
    let resealed = super::Sealer::new(&key_b).seal(&name, b"tarball").unwrap();
    store
        .write(move |conn| {
            conn.execute(
                "UPDATE node_backups SET value = ?1 WHERE sha256 = ?2",
                params![resealed, sha256],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    // The mismatch is verified lazily: opening checks the small vault table only, reading the
    // backup reports it unsealed, and an explicit whole-vault check counts both sealed rows.
    let opened = Vault::open(&store, &key_a).await.unwrap();
    assert!(matches!(
        opened.open_backup(id).await,
        Err(Error::Unseal { .. })
    ));
    assert!(matches!(
        vault_verify(&store, &key_a).await,
        Err(Error::WrongMasterKey {
            unreadable: 1,
            total: 2
        })
    ));
    // With key B the vault row is the one that does not open, so opening fails synchronously.
    let err = Vault::open(&store, &key_b).await.unwrap_err();
    assert!(
        matches!(
            err,
            Error::WrongMasterKey {
                unreadable: 1,
                total: 1
            }
        ),
        "{err:?}"
    );
}

/// Opens the vault and verifies every sealed row, as restore staging does.
async fn vault_verify(store: &Store, key: &MasterKey) -> Result<(), Error> {
    let vault = Vault::open(store, key).await?;
    vault.verify_sealed().await
}

#[tokio::test]
async fn opening_verifies_many_large_node_backups_without_collecting_them() {
    use uniwrt_model::{
        inventory::BackupReason,
        node::{NewNode, NodeRole},
    };

    let (_dir, store, _) = testing::open().await;
    let key = MasterKey::generate().unwrap();
    let vault = Vault::open(&store, &key).await.unwrap();
    let node = store
        .create_node(NewNode {
            name: "ap3".to_owned(),
            mac: uniwrt_core::MacAddr::new([2, 0, 0, 0, 0, 3]),
            board_name: "x".to_owned(),
            host: "10.0.0.3".to_owned(),
            port: 22,
            role: NodeRole::Ap,
        })
        .await
        .unwrap();
    let mut last = None;
    for index in 0u8..8 {
        let mut payload = vec![index; 256 << 10];
        *payload.first_mut().unwrap() = index;
        let backup = vault
            .seal_backup(BackupReason::Manual, testing::START, &payload, None)
            .unwrap();
        let sha256 = backup.sha256().to_owned();
        let crate::Kept::New(_) = store.keep_backup(node.id, backup).await.unwrap() else {
            panic!("a new backup");
        };
        last = Some((sha256, payload));
    }
    let (sha256, payload) = last.unwrap();
    // Corrupt only the last row: every earlier large blob must still be streamed and verified,
    // and the counts must include every row.
    let other = MasterKey::generate().unwrap();
    let name = format!("backup/{sha256}");
    let resealed = super::Sealer::new(&other).seal(&name, &payload).unwrap();
    store
        .write(move |conn| {
            conn.execute(
                "UPDATE node_backups SET value = ?1 WHERE sha256 = ?2",
                params![resealed, sha256],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    // Opening checks only the small vault table; the whole-vault check streams every backup and
    // counts the one row resealed under another key.
    assert!(matches!(
        vault_verify(&store, &key).await,
        Err(Error::WrongMasterKey {
            unreadable: 1,
            total: 8
        })
    ));
    // The vault table is empty, so opening with another key succeeds; verifying the large
    // rows reports the seven backups that do not open under it.
    assert!(matches!(
        vault_verify(&store, &other).await,
        Err(Error::WrongMasterKey {
            unreadable: 7,
            total: 8
        })
    ));
}

#[allow(clippy::too_many_lines)]
#[tokio::test]
async fn opening_seals_raw_options_that_became_secrets_in_revisions_and_diffs() {
    use std::collections::BTreeSet;

    use uniwrt_core::MacAddr;
    use uniwrt_model::{
        node::{NewNode, NodeRole},
        site::{
            SiteConfig,
            node::{NodeConfig, RawSection, RawValue},
            revision::{NewRevision, RevisionKind},
            validate::{has_errors, validate},
        },
    };

    let (dir, store, _clock) = testing::open().await;
    let key = MasterKey::generate().unwrap();
    let _vault = Vault::open(&store, &key).await.unwrap();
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
    let mut raw = RawSection::new("snmpd", "snmpd", Some("main".to_owned()));
    raw.options.insert(
        "community".to_owned(),
        RawValue::Option("old-community".to_owned()),
    );
    raw.options.insert(
        "pre_shared_key".to_owned(),
        RawValue::Option("old-shared".to_owned()),
    );
    raw.options
        .insert("ssid".to_owned(), RawValue::Option("home".to_owned()));
    let mut entry = NodeConfig::new(node.id);
    entry.raw.push(raw);
    let mut config = SiteConfig::defaults(None);
    config.nodes.push(entry);
    let first = store
        .commit_revision(
            NewRevision {
                base: None,
                kind: RevisionKind::Defaults,
                restored_from: None,
                author_id: None,
                author: None,
                message: "old".to_owned(),
                config: config.clone(),
            },
            Vec::new(),
        )
        .await
        .unwrap();
    let mut changed = config.clone();
    changed.nodes[0].raw[0].options.insert(
        "community".to_owned(),
        RawValue::Option("new-community".to_owned()),
    );
    changed.nodes[0].raw[0].options.remove("pre_shared_key");
    let second = store
        .commit_revision(
            NewRevision {
                base: Some(first.id),
                kind: RevisionKind::Edit,
                restored_from: None,
                author_id: None,
                author: None,
                message: "edit".to_owned(),
                config: changed,
            },
            Vec::new(),
        )
        .await
        .unwrap();
    store.close().await;

    // Opening the vault migrates the existing plaintext raw secrets atomically.
    let reopened = Store::open(
        dir.path().join("test.db"),
        std::sync::Arc::new(uniwrt_core::SystemClock),
    )
    .await
    .unwrap();
    let vault = Vault::open(&reopened, &key).await.unwrap();
    let first_after = reopened.revision(first.id).await.unwrap().unwrap();
    let second_after = reopened.revision(second.id).await.unwrap().unwrap();
    let RawValue::Secret {
        secret: old_community,
    } = &first_after.config.nodes[0].raw[0].options["community"]
    else {
        panic!("community was not migrated");
    };
    assert_eq!(
        vault.secret(old_community.name()).await.unwrap().as_deref(),
        Some(&b"old-community".to_vec())
    );
    let RawValue::Secret { secret: old_shared } =
        &first_after.config.nodes[0].raw[0].options["pre_shared_key"]
    else {
        panic!("pre_shared_key was not migrated");
    };
    assert_eq!(
        vault.secret(old_shared.name()).await.unwrap().as_deref(),
        Some(&b"old-shared".to_vec())
    );
    let RawValue::Secret {
        secret: new_community,
    } = &second_after.config.nodes[0].raw[0].options["community"]
    else {
        panic!("the second revision's community was not migrated");
    };
    assert_eq!(
        vault.secret(new_community.name()).await.unwrap().as_deref(),
        Some(&b"new-community".to_vec())
    );
    assert_ne!(old_community, new_community);
    assert!(matches!(
        second_after.config.nodes[0].raw[0].options["ssid"],
        RawValue::Option(_)
    ));
    // The migrated documents validate, so saves and restores no longer fail with 422.
    let adopted = BTreeSet::from([node.id]);
    assert!(!has_errors(&validate(&second_after.config, &adopted)));
    let head = reopened.head_revision().await.unwrap().unwrap();
    assert_eq!(head.meta.id, second.id);
    reopened
        .commit_revision(
            NewRevision {
                base: Some(second.id),
                kind: RevisionKind::Edit,
                restored_from: None,
                author_id: None,
                author: None,
                message: "after migration".to_owned(),
                config: second_after.config.clone(),
            },
            Vec::new(),
        )
        .await
        .unwrap();
    let latest = reopened.head_revision().await.unwrap().unwrap();
    reopened
        .commit_revision(
            NewRevision {
                base: Some(latest.meta.id),
                kind: RevisionKind::Restore,
                restored_from: Some(first.id),
                author_id: None,
                author: None,
                message: "restore old".to_owned(),
                config: first_after.config.clone(),
            },
            Vec::new(),
        )
        .await
        .unwrap();
    // No plaintext remains in any revision document or stored diff.
    reopened
        .read(|conn| {
            let mut statement = conn.prepare("SELECT config, diff FROM revisions")?;
            let rows = statement.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            for row in rows {
                let (config, diff) = row?;
                for secret in ["old-community", "new-community", "old-shared"] {
                    assert!(!config.contains(secret), "config kept {secret}");
                    assert!(!diff.contains(secret), "diff kept {secret}");
                }
            }
            Ok(())
        })
        .await
        .unwrap();
    // Reopening again is a no-op: existing secret references stay as they are.
    reopened.close().await;
    let reopened = Store::open(
        dir.path().join("test.db"),
        std::sync::Arc::new(uniwrt_core::SystemClock),
    )
    .await
    .unwrap();
    let _vault = Vault::open(&reopened, &key).await.unwrap();
    assert_eq!(
        reopened.revision(first.id).await.unwrap().unwrap().config,
        first_after.config
    );
    reopened.close().await;
    // The database and WAL no longer hold the old plaintext.
    for name in ["test.db", "test.db-wal"] {
        let path = dir.path().join(name);
        if let Ok(bytes) = std::fs::read(&path) {
            for secret in ["old-community", "new-community", "old-shared"] {
                assert!(
                    !bytes
                        .windows(secret.len())
                        .any(|window| window == secret.as_bytes()),
                    "{name} still contains {secret}"
                );
            }
        }
    }
}

#[tokio::test]
async fn diff_scrubbing_only_rewrites_migrated_raw_options() {
    use serde_json::Value as Json;

    use uniwrt_core::MacAddr;
    use uniwrt_model::{
        node::{NewNode, NodeRole},
        site::{
            SiteConfig,
            node::{NodeConfig, RawSection, RawValue},
            revision::{NewRevision, RevisionKind},
        },
    };

    let (dir, store, _clock) = testing::open().await;
    let key = MasterKey::generate().unwrap();
    let _vault = Vault::open(&store, &key).await.unwrap();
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
    let mut config = SiteConfig::defaults(None);
    config.networks[0].id = "public".to_owned();
    config.networks[0].vlan = Some(10);
    let mut raw = RawSection::new("snmpd", "snmpd", Some("main".to_owned()));
    raw.options.insert(
        "community".to_owned(),
        RawValue::Option("public".to_owned()),
    );
    let mut entry = NodeConfig::new(node.id);
    entry.raw.push(raw);
    config.nodes.push(entry);
    let first = store
        .commit_revision(
            NewRevision {
                base: None,
                kind: RevisionKind::Defaults,
                restored_from: None,
                author_id: None,
                author: None,
                message: "old".to_owned(),
                config: config.clone(),
            },
            Vec::new(),
        )
        .await
        .unwrap();
    let mut changed = config;
    changed.networks[0].vlan = Some(20);
    changed.site.name = "public".to_owned();
    let second = store
        .commit_revision(
            NewRevision {
                base: Some(first.id),
                kind: RevisionKind::Edit,
                restored_from: None,
                author_id: None,
                author: None,
                message: "edit".to_owned(),
                config: changed,
            },
            Vec::new(),
        )
        .await
        .unwrap();
    store.close().await;

    let reopened = Store::open(
        dir.path().join("test.db"),
        std::sync::Arc::new(uniwrt_core::SystemClock),
    )
    .await
    .unwrap();
    let vault = Vault::open(&reopened, &key).await.unwrap();
    let first_after = reopened.revision(first.id).await.unwrap().unwrap();
    let RawValue::Secret { secret } = &first_after.config.nodes[0].raw[0].options["community"]
    else {
        panic!("community was not migrated");
    };
    assert_eq!(
        vault.secret(secret.name()).await.unwrap().as_deref(),
        Some(&b"public".to_vec())
    );
    // The migrated value equals a network id and another change's value; the diff still
    // deserializes and neither the path nor the unrelated value was rewritten.
    let head = reopened.head_revision().await.unwrap().unwrap();
    assert_eq!(head.meta.id, second.id);
    let diff = &head.diff;
    let network = diff
        .iter()
        .find(|change| change.path == ["networks", "public", "vlan"])
        .expect("network change path was preserved");
    assert_eq!(network.before, Some(Json::from(10)));
    assert_eq!(network.after, Some(Json::from(20)));
    let site = diff
        .iter()
        .find(|change| change.path == ["site", "name"])
        .expect("site change was preserved");
    assert_eq!(site.after, Some(Json::from("public")));
    reopened.close().await;
}

#[allow(clippy::too_many_lines)]
#[tokio::test]
async fn opening_removes_secret_raw_matching_entries_and_their_diffs() {
    use std::collections::BTreeSet;

    use uniwrt_core::MacAddr;
    use uniwrt_model::{
        node::{NewNode, NodeRole},
        site::{
            SiteConfig,
            node::{NodeConfig, RawSection, RawValue},
            revision::{NewRevision, RevisionKind},
            validate::{has_errors, validate},
        },
    };

    let (dir, store, _clock) = testing::open().await;
    let key = MasterKey::generate().unwrap();
    let _vault = Vault::open(&store, &key).await.unwrap();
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
    let mut raw = RawSection::new("network", "interface", None);
    raw.merge = true;
    raw.matching.insert(
        "pre_shared_key".to_owned(),
        RawValue::Option("legacy-psk".to_owned()),
    );
    raw.matching
        .insert("ssid".to_owned(), RawValue::Option("home".to_owned()));
    let mut entry = NodeConfig::new(node.id);
    entry.raw.push(raw);
    let mut config = SiteConfig::defaults(None);
    config.nodes.push(entry);
    let first = store
        .commit_revision(
            NewRevision {
                base: None,
                kind: RevisionKind::Defaults,
                restored_from: None,
                author_id: None,
                author: None,
                message: "old".to_owned(),
                config: config.clone(),
            },
            Vec::new(),
        )
        .await
        .unwrap();
    let mut changed = config;
    changed.nodes[0].raw[0].matching.insert(
        "pre_shared_key".to_owned(),
        RawValue::Option("other-psk".to_owned()),
    );
    let second = store
        .commit_revision(
            NewRevision {
                base: Some(first.id),
                kind: RevisionKind::Edit,
                restored_from: None,
                author_id: None,
                author: None,
                message: "edit".to_owned(),
                config: changed,
            },
            Vec::new(),
        )
        .await
        .unwrap();
    store.close().await;

    let reopened = Store::open(
        dir.path().join("test.db"),
        std::sync::Arc::new(uniwrt_core::SystemClock),
    )
    .await
    .unwrap();
    let _vault = Vault::open(&reopened, &key).await.unwrap();
    for id in [first.id, second.id] {
        let revision = reopened.revision(id).await.unwrap().unwrap();
        let matching = &revision.config.nodes[0].raw[0].matching;
        assert!(!matching.contains_key("pre_shared_key"), "{matching:?}");
        assert_eq!(
            matching["ssid"],
            RawValue::Option("home".to_owned()),
            "non-secret matching stays"
        );
        let adopted = BTreeSet::from([node.id]);
        assert!(
            !has_errors(&validate(&revision.config, &adopted)),
            "{:?}",
            validate(&revision.config, &adopted)
        );
    }
    let head = reopened.head_revision().await.unwrap().unwrap();
    assert_eq!(head.meta.id, second.id);
    assert!(
        head.diff
            .iter()
            .all(|change| !change.path.iter().any(|part| part == "pre_shared_key")),
        "the secret matching diff change was dropped"
    );
    reopened
        .read(|conn| {
            let mut statement = conn.prepare("SELECT config, diff FROM revisions")?;
            let rows = statement.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            for row in rows {
                let (config, diff) = row?;
                for secret in ["legacy-psk", "other-psk"] {
                    assert!(!config.contains(secret), "config kept {secret}");
                    assert!(!diff.contains(secret), "diff kept {secret}");
                }
            }
            Ok(())
        })
        .await
        .unwrap();
    reopened.close().await;
}

async fn setting(store: &Store, key: &'static str) -> Option<String> {
    store
        .read(move |conn| {
            Ok(conn
                .prepare_cached("SELECT value FROM settings WHERE key = ?1")?
                .query_row([key], |row| row.get(0))
                .ok())
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn a_schema_33_store_without_snapshots_cleans_pending_after_reseal() {
    let (_dir, store, _) = testing::open().await;
    put_plain(&store, "legacy", b"secret").await;
    let _vault = Vault::open(&store, &MasterKey::generate().unwrap())
        .await
        .unwrap();
    assert!(rows(&store).await.iter().all(|(_, alg, _)| alg == ALG));
    assert_eq!(setting(&store, "store/plaintext_cleanup").await, None);
    assert_eq!(
        setting(&store, "store/plaintext_cleanup_done").await,
        Some(crate::migrate::latest().to_string())
    );
}

#[tokio::test]
async fn a_schema_31_snapshot_is_cleaned_on_a_store_only_open() {
    use std::sync::Arc;

    use uniwrt_core::ManualClock;

    let (dir, store, clock) = testing::open().await;
    let path = dir.path().join("test.db");
    let snaps = crate::migrate::snapshot_dir(&path);
    std::fs::create_dir_all(&snaps).unwrap();
    let snapshot = snaps.join("test.db.v31.1.db");
    std::fs::write(&snapshot, "plaintext").unwrap();
    store.close().await;

    let reopened = Store::open(&path, Arc::new(ManualClock::new(testing::START)))
        .await
        .unwrap();
    assert!(
        !snapshot.exists(),
        "a schema-31 snapshot may hold plaintext"
    );
    assert_eq!(
        setting(&reopened, "store/plaintext_cleanup_done").await,
        Some(crate::migrate::latest().to_string())
    );
    let _ = clock;
    reopened.close().await;
}

#[tokio::test]
async fn a_pending_cleanup_keeps_a_newer_migration_snapshot() {
    let (dir, store, clock) = testing::open().await;
    let path = dir.path().join("test.db");
    let snaps = crate::migrate::snapshot_dir(&path);
    std::fs::create_dir_all(&snaps).unwrap();
    let current = crate::migrate::latest().to_string();
    let current_schema = u64::try_from(crate::migrate::latest()).unwrap();
    for schema in [30u64, 31, current_schema] {
        std::fs::write(snaps.join(format!("test.db.v{schema}.1.db")), "x").unwrap();
    }
    let pending = current.clone();
    store
        .write(move |conn| {
            conn.execute(
                "INSERT INTO settings (key, value, updated_at)
                 VALUES ('store/plaintext_cleanup', ?1, 0)",
                [pending],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    store.close().await;
    let reopened = Store::open(&path, std::sync::Arc::new(clock))
        .await
        .unwrap();
    assert!(!snaps.join("test.db.v30.1.db").exists());
    assert!(!snaps.join("test.db.v31.1.db").exists());
    assert!(
        snaps
            .join(format!("test.db.v{current_schema}.1.db"))
            .exists(),
        "a snapshot taken at the reseal schema is newer than the legacy plaintext"
    );
    assert_eq!(setting(&reopened, "store/plaintext_cleanup").await, None);
    assert_eq!(
        setting(&reopened, "store/plaintext_cleanup_done").await,
        Some(current)
    );
    reopened.close().await;
}

#[tokio::test]
async fn cleanup_is_deferred_while_plaintext_rows_remain_and_runs_once_the_vault_opens() {
    let (dir, store, clock) = testing::open().await;
    put_plain(&store, "legacy", b"secret").await;
    let path = dir.path().join("test.db");
    let snaps = crate::migrate::snapshot_dir(&path);
    std::fs::create_dir_all(&snaps).unwrap();
    let snapshot = snaps.join("test.db.v30.1.db");
    std::fs::write(&snapshot, "plaintext").unwrap();
    store.close().await;

    let reopened = Store::open(&path, std::sync::Arc::new(clock))
        .await
        .unwrap();
    assert!(
        snapshot.exists(),
        "plaintext rows are not safe to clean yet"
    );
    assert_eq!(
        setting(&reopened, "store/plaintext_cleanup_done").await,
        None
    );
    let _vault = Vault::open(&reopened, &MasterKey::generate().unwrap())
        .await
        .unwrap();
    assert!(!snapshot.exists());
    assert_eq!(
        setting(&reopened, "store/plaintext_cleanup_done").await,
        Some(crate::migrate::latest().to_string())
    );
    reopened.close().await;
}
