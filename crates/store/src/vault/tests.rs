//! The vault over a real database: sealing, resealing the stub's rows and refusing a wrong key.

use std::time::Duration;

use rusqlite::params;
use zeroize::Zeroizing;

use super::{ALG, PLAIN, Vault};
use crate::{
    ApplyRepo as _, DriftRepo as _, Error, MasterKey, NodeRepo as _, RevisionRepo as _, Store,
    VaultRepo as _, testing,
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
    // New writes after the rekey use the new sealer.
    let _ = vault.secret("absent").await.unwrap();
    assert!(Vault::open(&store, &old_key).await.is_err());
    Vault::open(&store, &new_key).await.unwrap();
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
