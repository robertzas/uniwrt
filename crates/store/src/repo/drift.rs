//! [`DriftRepo`] on SQLite: the `node_config` table (what the controller confirmed, written by
//! [`ApplyRepo::record_applied`](super::ApplyRepo::record_applied)), `config_drift` and
//! `drift_mutes`.

use std::fmt::Write as _;

use rusqlite::{OptionalExtension as _, Row, params};
use uniwrt_core::{NodeId, RevisionId, Timestamp};
use uniwrt_model::drift::{Acknowledged, Confirmed, DriftMute, DriftRecord};

use super::DriftRepo;
use crate::{
    Error, Result, Store,
    codec::timestamp_column,
    vault::{ALG, PLAIN, Sealer, config_aad},
};

/// SHA-256 of `text`, lowercase hex, as `sha256sum` prints it.
pub(crate) fn sha256(text: &str) -> String {
    let digest = ring::digest::digest(&ring::digest::SHA256, text.as_bytes());
    let mut hex = String::with_capacity(64);
    for byte in digest.as_ref() {
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

/// Seals one configuration file's text for `table` (`node_config` or `config_drift`), binding
/// its node and package as associated data.
pub(crate) fn seal_config(
    sealer: &Sealer,
    table: &str,
    node: NodeId,
    package: &str,
    text: &str,
) -> Result<Vec<u8>> {
    let name = config_aad(table, node.get(), package);
    sealer.seal(&name, text.as_bytes())
}

/// Opens a stored configuration file, transparently reading a sealed row (and a legacy plaintext
/// row if the vault has not resealed it yet). A sealed row without an open vault is refused.
fn open_config(
    sealer: Option<&Sealer>,
    table: &str,
    node: i64,
    package: &str,
    alg: Option<&str>,
    value: Option<Vec<u8>>,
) -> Result<Option<String>> {
    let Some(value) = value else { return Ok(None) };
    let name = config_aad(table, node, package);
    let bytes = match alg.unwrap_or(PLAIN) {
        PLAIN => value,
        ALG => {
            let sealer = sealer.ok_or(Error::VaultLocked)?;
            sealer
                .open(&name, &value)
                .ok_or_else(|| Error::Unseal { name: name.clone() })?
                .to_vec()
        }
        alg => {
            return Err(Error::UnknownSeal {
                name,
                alg: alg.to_owned(),
            });
        }
    };
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|_| Error::Unseal { name })
}

type ConfirmedRow = (i64, String, String, String, Vec<u8>, i64, i64);

type DriftRow = (
    i64,
    String,
    Option<String>,
    Option<String>,
    Option<Vec<u8>>,
    i64,
    i64,
    Option<i64>,
    Option<String>,
);

fn confirmed_row(row: &Row<'_>) -> rusqlite::Result<ConfirmedRow> {
    Ok((
        row.get(0)?,
        row.get(1)?,
        row.get(2)?,
        row.get(3)?,
        row.get(4)?,
        row.get(5)?,
        row.get(6)?,
    ))
}

fn drift_row(row: &Row<'_>) -> rusqlite::Result<DriftRow> {
    Ok((
        row.get(0)?,
        row.get(1)?,
        row.get(2)?,
        row.get(3)?,
        row.get(4)?,
        row.get(5)?,
        row.get(6)?,
        row.get(7)?,
        row.get(8)?,
    ))
}

fn confirmed_from(sealer: Option<&Sealer>, row: ConfirmedRow) -> Result<Confirmed> {
    let (node, package, sha256, alg, value, revision, at) = row;
    let text = open_config(
        sealer,
        "node_config",
        node,
        &package,
        Some(&alg),
        Some(value),
    )?
    .unwrap_or_default();
    Ok(Confirmed {
        node: NodeId::new(node),
        package,
        sha256,
        text,
        revision: RevisionId::new(revision),
        at: Timestamp::from_unix_ms(at),
    })
}

fn drift_from(sealer: Option<&Sealer>, row: DriftRow) -> Result<DriftRecord> {
    let (node, package, sha256, alg, value, detected_at, changed_at, acknowledged_at, by) = row;
    let text = open_config(
        sealer,
        "config_drift",
        node,
        &package,
        alg.as_deref(),
        value,
    )?;
    Ok(DriftRecord {
        node: NodeId::new(node),
        package,
        sha256,
        text,
        detected_at: Timestamp::from_unix_ms(detected_at),
        changed_at: Timestamp::from_unix_ms(changed_at),
        acknowledged: acknowledged_at.map(|at| Acknowledged {
            at: Timestamp::from_unix_ms(at),
            by,
        }),
    })
}

impl DriftRepo for Store {
    async fn confirmed(&self, node: Option<NodeId>) -> Result<Vec<Confirmed>> {
        let sealer = self.sealer().ok();
        self.read(move |conn| {
            let rows = conn
                .prepare_cached(
                    "SELECT node_id, package, sha256, alg, value, revision_id, confirmed_at
                     FROM node_config WHERE ?1 IS NULL OR node_id = ?1
                     ORDER BY node_id, package",
                )?
                .query_map(params![node.map(NodeId::get)], confirmed_row)?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows.into_iter()
                .map(|row| confirmed_from(sealer.as_deref(), row))
                .collect()
        })
        .await
    }

    async fn reconfirm(
        &self,
        node: NodeId,
        package: String,
        sha256: String,
        text: String,
    ) -> Result<()> {
        let sealer = self.sealer()?;
        let value = seal_config(&sealer, "node_config", node, &package, &text)?;
        self.write(move |conn| {
            conn.prepare_cached(
                "UPDATE node_config SET sha256 = ?3, alg = ?4, value = ?5
                 WHERE node_id = ?1 AND package = ?2",
            )?
            .execute(params![node.get(), package, sha256, ALG, value])?;
            Ok(())
        })
        .await
    }

    async fn drifts(&self) -> Result<Vec<DriftRecord>> {
        let sealer = self.sealer().ok();
        self.read(move |conn| {
            let rows = conn
                .prepare_cached(
                    "SELECT node_id, package, sha256, alg, value, detected_at, changed_at,
                     acknowledged_at, acknowledged_by FROM config_drift ORDER BY node_id, package",
                )?
                .query_map([], drift_row)?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows.into_iter()
                .map(|row| drift_from(sealer.as_deref(), row))
                .collect()
        })
        .await
    }

    async fn put_drift(&self, record: DriftRecord) -> Result<()> {
        let sealed = match &record.text {
            Some(text) => {
                let sealer = self.sealer()?;
                Some(seal_config(
                    &sealer,
                    "config_drift",
                    record.node,
                    &record.package,
                    text,
                )?)
            }
            None => None,
        };
        self.write(move |conn| {
            let (at, by) = record
                .acknowledged
                .map_or((None, None), |ack| (Some(ack.at.as_unix_ms()), ack.by));
            let alg = sealed.as_ref().map(|_| ALG);
            conn.prepare_cached(
                "INSERT INTO config_drift (node_id, package, sha256, alg, value, detected_at,
                 changed_at, acknowledged_at, acknowledged_by)
                 SELECT id, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9 FROM nodes WHERE id = ?1
                 ON CONFLICT (node_id, package) DO UPDATE SET sha256 = excluded.sha256,
                 alg = excluded.alg, value = excluded.value,
                 detected_at = excluded.detected_at, changed_at = excluded.changed_at,
                 acknowledged_at = excluded.acknowledged_at,
                 acknowledged_by = excluded.acknowledged_by",
            )?
            .execute(params![
                record.node.get(),
                record.package,
                record.sha256,
                alg,
                sealed,
                record.detected_at.as_unix_ms(),
                record.changed_at.as_unix_ms(),
                at,
                by
            ])?;
            Ok(())
        })
        .await
    }

    async fn delete_drift(&self, node: NodeId, package: String) -> Result<bool> {
        self.write(move |conn| {
            Ok(conn
                .prepare_cached("DELETE FROM config_drift WHERE node_id = ?1 AND package = ?2")?
                .execute(params![node.get(), package])?
                > 0)
        })
        .await
    }

    async fn drift_mutes(&self) -> Result<Vec<DriftMute>> {
        self.read(|conn| {
            Ok(conn
                .prepare_cached(
                    "SELECT node_id, package, muted_at, muted_by FROM drift_mutes
                     ORDER BY node_id, package",
                )?
                .query_map([], |row| {
                    Ok(DriftMute {
                        node: NodeId::new(row.get(0)?),
                        package: row.get(1)?,
                        at: timestamp_column(row, 2)?,
                        by: row.get(3)?,
                    })
                })?
                .collect::<rusqlite::Result<_>>()?)
        })
        .await
    }

    async fn set_drift_mute(
        &self,
        node: NodeId,
        package: String,
        muted: bool,
        by: Option<String>,
    ) -> Result<bool> {
        let now = self.now().as_unix_ms();
        self.write(move |conn| {
            let changed = if muted {
                let known: Option<i64> = conn
                    .prepare_cached(
                        "SELECT 1 FROM drift_mutes WHERE node_id = ?1 AND package = ?2",
                    )?
                    .query_row(params![node.get(), package], |row| row.get(0))
                    .optional()?;
                known.is_none()
                    && conn
                        .prepare_cached(
                            "INSERT INTO drift_mutes (node_id, package, muted_at, muted_by)
                                 SELECT id, ?2, ?3, ?4 FROM nodes WHERE id = ?1",
                        )?
                        .execute(params![node.get(), package, now, by])?
                        > 0
            } else {
                conn.prepare_cached("DELETE FROM drift_mutes WHERE node_id = ?1 AND package = ?2")?
                    .execute(params![node.get(), package])?
                    > 0
            };
            Ok(changed)
        })
        .await
    }
}

#[cfg(test)]
#[path = "drift_tests.rs"]
mod tests;
