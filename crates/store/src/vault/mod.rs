//! The secrets vault ([`Vault`]): [`VaultRepo`] over the `vault` table, every value sealed with
//! XChaCha20-Poly1305 under the [`MasterKey`] (features/security.md, Secrets vault).
//!
//! Opening the vault checks the key against every sealed row, so a wrong key fails at startup
//! rather than at the first secret read, and reseals the rows that the M1.2 stub stored
//! unencrypted (`alg = 'plain'`, D-032). It also seals raw options in stored site revisions
//! whose names became secrets, updating the revision documents and diffs in the same
//! transaction.

mod backup;
mod config;
mod key;
mod raw_secrets;
mod rekey;
mod roaming;
mod seal;

use std::{fmt, sync::Arc};

use rusqlite::{OptionalExtension as _, params};
use tracing::info;

pub use backup::SealedBackup;
pub(crate) use backup::{BACKUP_COLUMNS, backup_from_row};
pub use config::SealedSecret;
pub use key::MasterKey;
pub use roaming::RoamingKey;
pub(crate) use seal::{ALG, Sealer, config_aad};

use crate::{Error, Result, Secret, Store, VaultRepo};

/// How the M1.2 stub stored a value: unencrypted.
pub(crate) const PLAIN: &str = "plain";
/// Marks a database whose legacy rows are resealed but whose file, WAL and snapshots may still
/// hold plaintext until the cleanup finishes; its value is the schema at which the reseal ran.
/// Cleared only after the vacuum and truncation.
const PLAINTEXT_CLEANUP: &str = "store/plaintext_cleanup";
/// The schema for which the plaintext cleanup (checkpoint, vacuum, snapshots) completed.
const PLAINTEXT_CLEANUP_DONE: &str = "store/plaintext_cleanup_done";

/// The vault: secrets sealed under the master key. Clones share it.
#[derive(Clone)]
pub struct Vault {
    store: Store,
    sealer: Arc<Sealer>,
    key: Arc<MasterKey>,
}

impl Vault {
    /// Opens the vault with `key`: fails with [`Error::WrongMasterKey`] when any sealed secret
    /// does not open with it, and seals the rows stored unencrypted before M1.6.
    pub async fn open(store: &Store, key: &MasterKey) -> Result<Self> {
        let sealer = Arc::new(Sealer::new(key));
        let now = store.now().as_unix_ms();
        let (resealed, config_resealed, raw_resealed) = store
            .write({
                let sealer = Arc::clone(&sealer);
                move |conn| {
                    let previous: bool =
                        conn.pragma_query_value(None, "secure_delete", |row| row.get(0))?;
                    conn.pragma_update(None, "secure_delete", true)?;
                    let result = open_and_reseal(conn, &sealer, now);
                    let _ = conn.pragma_update(None, "secure_delete", previous);
                    result
                }
            })
            .await?;
        if resealed > 0 {
            info!(resealed, "sealed the secrets stored unencrypted before");
        }
        if config_resealed > 0 {
            info!(
                config_resealed,
                "sealed the configuration snapshots stored unencrypted before"
            );
        }
        if raw_resealed > 0 {
            info!(
                raw_resealed,
                "sealed raw options whose names became secrets"
            );
        }
        // Rebuilds the file and truncates the WAL so legacy plaintext no longer lingers in free
        // pages, WAL frames or pre-migration snapshots; retried on the next start after a crash.
        finish_plaintext_cleanup(store).await?;
        store.attach_sealer(Arc::clone(&sealer));
        Ok(Self {
            store: store.clone(),
            sealer,
            key: Arc::new(key.duplicate()),
        })
    }

    /// The master key it was opened with, for a controller backup (D-129).
    pub fn master_key(&self) -> &MasterKey {
        &self.key
    }
}

/// Verifies every sealed row under `sealer` and seals legacy plaintext rows, returning how many
/// legacy rows were resealed and whether every sealed row opened.
fn open_and_reseal(
    conn: &rusqlite::Connection,
    sealer: &Sealer,
    now: i64,
) -> Result<(usize, usize, usize)> {
    let (resealed, unreadable, total) = reseal_vault(conn, sealer)?;
    let (config_resealed, unreadable_config, total_config) = reseal_config(conn, sealer)?;
    let (unreadable_backups, total_backups) = verify_backups(conn, sealer)?;
    let unreadable = unreadable + unreadable_config + unreadable_backups;
    if unreadable > 0 {
        // Leaves the plain rows alone: the batch's savepoint rolls back.
        return Err(Error::WrongMasterKey {
            unreadable,
            total: total + total_config + total_backups,
        });
    }
    let raw_resealed = raw_secrets::reseal_revision_raw_secrets(conn, sealer, now)?;
    if resealed > 0 || config_resealed > 0 || raw_resealed > 0 {
        let schema: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        conn.prepare_cached(
            "INSERT INTO settings (key, value, updated_at) VALUES (?1, ?2, 0)
             ON CONFLICT (key) DO UPDATE SET value = excluded.value",
        )?
        .execute(params![PLAINTEXT_CLEANUP, schema.to_string()])?;
    }
    Ok((resealed, config_resealed, raw_resealed))
}

/// Finishes the cleanup a reseal may have left pending (or that an older uniwrt skipped):
/// truncates the WAL and vacuums the file so no plaintext sits in free pages or WAL frames,
/// removes snapshots that may hold legacy plaintext, and only then records that cleanup completed
/// for this schema and clears the pending flag. Runs on every open when the rows are already
/// sealed, so `reset-admin` and other store-only opens clean up too.
pub(crate) async fn finish_plaintext_cleanup(store: &Store) -> Result<()> {
    let (pending, done, schema, rows_safe) = store
        .read(|conn| {
            let setting = |key: &str| -> rusqlite::Result<Option<String>> {
                conn.prepare_cached("SELECT value FROM settings WHERE key = ?1")?
                    .query_row([key], |row| row.get(0))
                    .optional()
            };
            let pending = setting(PLAINTEXT_CLEANUP)?;
            let done = setting(PLAINTEXT_CLEANUP_DONE)?;
            let schema: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
            let rows_safe: bool = conn
                .prepare_cached(
                    "SELECT NOT (
                        EXISTS (SELECT 1 FROM vault WHERE alg = ?1)
                        OR EXISTS (SELECT 1 FROM node_config WHERE alg = ?1)
                        OR EXISTS (SELECT 1 FROM config_drift
                                   WHERE value IS NOT NULL AND (alg IS NULL OR alg = ?1)))",
                )?
                .query_row([PLAIN], |row| row.get(0))?;
            Ok((pending, done, schema, rows_safe))
        })
        .await?;
    let schema = u64::try_from(schema).unwrap_or(0);
    let done_schema = done.as_deref().and_then(|value| value.parse::<u64>().ok());
    let legacy = crate::migrate::has_plaintext_snapshots(store.path());
    let needs = pending.is_some() || legacy || (done.is_some() && done_schema != Some(schema));
    if !needs {
        return Ok(());
    }
    if !rows_safe {
        // Plain rows remain: the vault open reseals them and sets the pending flag, then retries.
        return Ok(());
    }
    let pending_schema = pending
        .as_deref()
        .and_then(|value| value.parse::<u64>().ok());
    store.vacuum().await?;
    // Newer snapshots (at the resealing schema or later) stay: a marker without a parsed schema
    // (the legacy boolean `true`) removes only the schema-31-and-earlier snapshots that may hold
    // legacy plaintext.
    let before = pending_schema.unwrap_or(crate::migrate::PLAINTEXT_SNAPSHOT_SCHEMA + 1);
    crate::migrate::remove_snapshots_before(store.path(), before).map_err(|source| Error::Io {
        what: "the migration snapshots".to_owned(),
        source,
    })?;
    let done_value = schema.to_string();
    store
        .write(move |conn| {
            conn.prepare_cached(
                "INSERT INTO settings (key, value, updated_at) VALUES (?1, ?2, 0)
                 ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            )?
            .execute(params![PLAINTEXT_CLEANUP_DONE, done_value])?;
            if pending.is_some() {
                conn.prepare_cached("DELETE FROM settings WHERE key = ?1")?
                    .execute([PLAINTEXT_CLEANUP])?;
            }
            Ok(())
        })
        .await?;
    Ok(())
}

/// Seals the vault's legacy plain rows; returns (resealed, unreadable, total).
fn reseal_vault(conn: &rusqlite::Connection, sealer: &Sealer) -> Result<(usize, usize, usize)> {
    let rows = conn
        .prepare("SELECT name, alg, value FROM vault")?
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<(String, String, Vec<u8>)>>>()?;
    let total = rows.len();
    let (mut unreadable, mut resealed) = (0, 0);
    for (name, alg, value) in rows {
        match alg.as_str() {
            ALG if sealer.open(&name, &value).is_none() => unreadable += 1,
            ALG => {}
            PLAIN => {
                let plain = zeroize::Zeroizing::new(value);
                conn.prepare_cached("UPDATE vault SET alg = ?2, value = ?3 WHERE name = ?1")?
                    .execute(params![name, ALG, sealer.seal(&name, &plain)?])?;
                resealed += 1;
            }
            _ => return Err(Error::UnknownSeal { name, alg }),
        }
    }
    Ok((resealed, unreadable, total))
}

/// Verifies configuration snapshots (A6) and seals the ones stored plaintext before schema 0031.
fn reseal_config(conn: &rusqlite::Connection, sealer: &Sealer) -> Result<(usize, usize, usize)> {
    let (mut unreadable, mut resealed, mut total) = (0, 0, 0);
    let configs = conn
        .prepare("SELECT node_id, package, alg, value FROM node_config")?
        .query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, Vec<u8>>(3)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    total += configs.len();
    for (node, package, alg, value) in configs {
        let name = config_aad("node_config", node, &package);
        match alg.as_str() {
            ALG if sealer.open(&name, &value).is_none() => unreadable += 1,
            ALG => {}
            PLAIN => {
                let plain = zeroize::Zeroizing::new(value);
                conn.prepare_cached(
                    "UPDATE node_config SET alg = ?3, value = ?4
                     WHERE node_id = ?1 AND package = ?2",
                )?
                .execute(params![
                    node,
                    package,
                    ALG,
                    sealer.seal(&name, &plain)?
                ])?;
                resealed += 1;
            }
            _ => return Err(Error::UnknownSeal { name, alg }),
        }
    }
    let drifts = conn
        .prepare(
            "SELECT node_id, package, alg, value FROM config_drift
             WHERE value IS NOT NULL",
        )?
        .query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<String>>(2)?,
                row.get::<_, Option<Vec<u8>>>(3)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    total += drifts.len();
    for (node, package, alg, value) in drifts {
        let Some(value) = value else { continue };
        let alg = alg.unwrap_or_else(|| PLAIN.to_owned());
        let name = config_aad("config_drift", node, &package);
        match alg.as_str() {
            ALG if sealer.open(&name, &value).is_none() => unreadable += 1,
            ALG => {}
            PLAIN => {
                let plain = zeroize::Zeroizing::new(value);
                conn.prepare_cached(
                    "UPDATE config_drift SET alg = ?3, value = ?4
                     WHERE node_id = ?1 AND package = ?2",
                )?
                .execute(params![
                    node,
                    package,
                    ALG,
                    sealer.seal(&name, &plain)?
                ])?;
                resealed += 1;
            }
            _ => return Err(Error::UnknownSeal { name, alg }),
        }
    }
    Ok((resealed, unreadable, total))
}

/// Verifies the sealed node backups against their `backup/<sha256>` associated data; returns how
/// many did not open under `sealer` and the total. Rows are streamed one at a time: node backups
/// are the large blobs in the database (up to tens of MiB each), so collecting them first would
/// make opening the vault hold every backup in memory at once.
fn verify_backups(conn: &rusqlite::Connection, sealer: &Sealer) -> Result<(usize, usize)> {
    let mut statement = conn.prepare("SELECT sha256, alg, value FROM node_backups")?;
    let mut rows = statement.query([])?;
    let (mut unreadable, mut total) = (0, 0);
    while let Some(row) = rows.next()? {
        let sha256: String = row.get(0)?;
        let alg: String = row.get(1)?;
        total += 1;
        let name = backup::seal_name(&sha256);
        match alg.as_str() {
            ALG => {
                let value = row.get_ref(2)?.as_blob().map_err(rusqlite::Error::from)?;
                if sealer.open(&name, value).is_none() {
                    unreadable += 1;
                }
            }
            _ => return Err(Error::UnknownSeal { name, alg }),
        }
    }
    Ok((unreadable, total))
}

impl Store {
    /// Whether the vault or a configuration snapshot holds sealed values, which only their
    /// master key opens: a missing key must then not be replaced by a new one.
    pub async fn has_sealed_secrets(&self) -> Result<bool> {
        self.read(|conn| {
            Ok(conn
                .prepare_cached(
                    "SELECT EXISTS (SELECT 1 FROM vault WHERE alg <> ?1)
                     OR EXISTS (SELECT 1 FROM node_config WHERE alg <> ?1)
                     OR EXISTS (SELECT 1 FROM config_drift WHERE alg IS NOT NULL AND alg <> ?1)
                     OR EXISTS (SELECT 1 FROM node_backups WHERE alg <> ?1)",
                )?
                .query_row([PLAIN], |row| row.get(0))?)
        })
        .await
    }
}

impl VaultRepo for Vault {
    async fn put_secret(&self, name: &str, value: Secret) -> Result<()> {
        let sealed = self.sealer.seal(name, &value)?;
        let name = name.to_owned();
        let now = self.store.now().as_unix_ms();
        self.store
            .write(move |conn| {
                conn.prepare_cached(
                    "INSERT INTO vault (name, alg, value, created_at, updated_at)
                     VALUES (?1, ?2, ?3, ?4, ?4)
                     ON CONFLICT (name) DO UPDATE
                     SET alg = excluded.alg, value = excluded.value,
                         updated_at = excluded.updated_at",
                )?
                .execute(params![name, ALG, sealed, now])?;
                Ok(())
            })
            .await
    }

    async fn secret(&self, name: &str) -> Result<Option<Secret>> {
        let name = name.to_owned();
        let sealer = Arc::clone(&self.sealer);
        self.store
            .read(move |conn| {
                let Some((alg, value)) = conn
                    .prepare_cached("SELECT alg, value FROM vault WHERE name = ?1")?
                    .query_row([&name], |row| {
                        Ok((row.get::<_, String>(0)?, row.get::<_, Vec<u8>>(1)?))
                    })
                    .optional()?
                else {
                    return Ok(None);
                };
                if alg != ALG {
                    return Err(Error::UnknownSeal { name, alg });
                }
                sealer
                    .open(&name, &value)
                    .map(Some)
                    .ok_or(Error::Unseal { name })
            })
            .await
    }

    async fn delete_secret(&self, name: &str) -> Result<bool> {
        let name = name.to_owned();
        self.store
            .write(move |conn| {
                Ok(conn
                    .prepare_cached("DELETE FROM vault WHERE name = ?1")?
                    .execute([name])?
                    > 0)
            })
            .await
    }
}

impl fmt::Debug for Vault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Vault")
            .field("store", &self.store)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests;
