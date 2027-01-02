//! Resealing the whole vault under another master key: a restored database on a host that keeps
//! its own key (`UNIWRT_MASTER_KEY`, a Docker secret; D-129).

use std::sync::Arc;

use rusqlite::{Connection, OptionalExtension as _, params};

use super::{ALG, MasterKey, Sealer, Vault, backup::seal_name, config_aad};
use crate::{Error, Result};

impl Vault {
    /// Reseals every secret and node backup under `key` in one transaction, and returns the vault
    /// that uses it. Fails, changing nothing, if a value does not open under the current key.
    /// Rows are read and rewritten one at a time, so large backups and configs are not all held
    /// in memory at once.
    pub async fn rekey(self, key: &MasterKey) -> Result<Self> {
        let new = Arc::new(Sealer::new(key));
        let old = Arc::clone(&self.sealer);
        self.store
            .write({
                let new = Arc::clone(&new);
                move |conn| {
                    reseal_vault_rows(conn, &old, &new)?;
                    reseal_backups(conn, &old, &new)?;
                    reseal_configs(conn, &old, &new)?;
                    reseal_drifts(conn, &old, &new)?;
                    Ok(())
                }
            })
            .await?;
        self.store.attach_sealer(Arc::clone(&new));
        Ok(Self {
            store: self.store,
            sealer: new,
            key: Arc::new(key.duplicate()),
        })
    }
}

fn reseal_vault_rows(conn: &Connection, old: &Sealer, new: &Sealer) -> Result<()> {
    let mut last = 0i64;
    loop {
        let row = conn
            .prepare_cached(
                "SELECT rowid, name, alg, value FROM vault
                 WHERE rowid > ?1 ORDER BY rowid LIMIT 1",
            )?
            .query_row([last], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Vec<u8>>(3)?,
                ))
            })
            .optional()?;
        let Some((rowid, name, alg, value)) = row else {
            break;
        };
        let value = reseal(old, new, &name, &alg, &value)?;
        conn.prepare_cached("UPDATE vault SET value = ?2 WHERE rowid = ?1")?
            .execute(params![rowid, value])?;
        last = rowid;
    }
    Ok(())
}

fn reseal_backups(conn: &Connection, old: &Sealer, new: &Sealer) -> Result<()> {
    let mut last = 0i64;
    loop {
        let row = conn
            .prepare_cached(
                "SELECT id, sha256, alg, value FROM node_backups
                 WHERE id > ?1 ORDER BY id LIMIT 1",
            )?
            .query_row([last], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Vec<u8>>(3)?,
                ))
            })
            .optional()?;
        let Some((id, sha256, alg, value)) = row else {
            break;
        };
        let value = reseal(old, new, &seal_name(&sha256), &alg, &value)?;
        conn.prepare_cached("UPDATE node_backups SET value = ?2 WHERE id = ?1")?
            .execute(params![id, value])?;
        last = id;
    }
    Ok(())
}

fn reseal_configs(conn: &Connection, old: &Sealer, new: &Sealer) -> Result<()> {
    let mut last = 0i64;
    loop {
        let row = conn
            .prepare_cached(
                "SELECT rowid, node_id, package, alg, value FROM node_config
                 WHERE rowid > ?1 ORDER BY rowid LIMIT 1",
            )?
            .query_row([last], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, Vec<u8>>(4)?,
                ))
            })
            .optional()?;
        let Some((rowid, node, package, alg, value)) = row else {
            break;
        };
        let name = config_aad("node_config", node, &package);
        let value = reseal(old, new, &name, &alg, &value)?;
        conn.prepare_cached("UPDATE node_config SET value = ?2 WHERE rowid = ?1")?
            .execute(params![rowid, value])?;
        last = rowid;
    }
    Ok(())
}

fn reseal_drifts(conn: &Connection, old: &Sealer, new: &Sealer) -> Result<()> {
    let mut last = 0i64;
    loop {
        let row = conn
            .prepare_cached(
                "SELECT rowid, node_id, package, alg, value FROM config_drift
                 WHERE value IS NOT NULL AND rowid > ?1 ORDER BY rowid LIMIT 1",
            )?
            .query_row([last], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, Vec<u8>>(4)?,
                ))
            })
            .optional()?;
        let Some((rowid, node, package, alg, value)) = row else {
            break;
        };
        let name = config_aad("config_drift", node, &package);
        let alg = alg.unwrap_or_else(|| super::PLAIN.to_owned());
        let value = reseal(old, new, &name, &alg, &value)?;
        conn.prepare_cached("UPDATE config_drift SET value = ?2 WHERE rowid = ?1")?
            .execute(params![rowid, value])?;
        last = rowid;
    }
    Ok(())
}

fn reseal(old: &Sealer, new: &Sealer, name: &str, alg: &str, value: &[u8]) -> Result<Vec<u8>> {
    if alg != ALG {
        return Err(Error::UnknownSeal {
            name: name.to_owned(),
            alg: alg.to_owned(),
        });
    }
    let plain = old.open(name, value).ok_or_else(|| Error::Unseal {
        name: name.to_owned(),
    })?;
    new.seal(name, &plain)
}
