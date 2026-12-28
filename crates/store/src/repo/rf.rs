//! [`RfRepo`] on SQLite: the `rf_scans` table, what each scan heard as JSON.

use rusqlite::{Connection, OptionalExtension as _, Row, params};
use serde::{Deserialize, Serialize};
use uniwrt_core::{NodeId, ScanId, Timestamp};
use uniwrt_model::rf::{Bss, ChannelSurvey, Heard, NewScan, Scan, ScanSummary};

use super::{RfPrune, RfRepo};
use crate::{
    Error, Result, Store,
    codec::{enum_column, enum_text, timestamp_column},
};

const SUMMARY: &str = "id, node_id, radio, band, at, trigger, duration_ms, networks";
/// The most scans one prune deletes, so a large backlog does not hold the writer.
const PRUNE_BATCH: i64 = 500;
/// The settings key holding the estimated number of scans.
const SCANS_ROWS_KEY: &str = "rf/scans_rows";
/// The settings key holding the estimated bytes of the scans' `heard` JSON.
const SCANS_BYTES_KEY: &str = "rf/scans_bytes";

/// The `heard` column.
#[derive(Serialize, Deserialize)]
struct Stored {
    bsss: Vec<Bss>,
    channels: Vec<ChannelSurvey>,
}

fn setting(conn: &Connection, key: &str) -> Result<Option<String>> {
    Ok(conn
        .prepare_cached("SELECT value FROM settings WHERE key = ?1")?
        .query_row([key], |row| row.get(0))
        .optional()?)
}

fn store_totals(conn: &Connection, rows: u64, bytes: u64, now: i64) -> Result<()> {
    let mut save = conn.prepare_cached(
        "INSERT INTO settings (key, value, updated_at) VALUES (?1, ?2, ?3)
         ON CONFLICT (key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
    )?;
    for (key, value) in [
        (SCANS_ROWS_KEY, rows.to_string()),
        (SCANS_BYTES_KEY, bytes.to_string()),
    ] {
        save.execute(params![key, value, now])?;
    }
    Ok(())
}

/// The maintained scan totals, initialized once from the table for a database written before
/// the counters existed.
fn load_totals(conn: &Connection, now: i64) -> Result<(u64, u64)> {
    let rows = setting(conn, SCANS_ROWS_KEY)?.and_then(|text| text.parse::<u64>().ok());
    let bytes = setting(conn, SCANS_BYTES_KEY)?.and_then(|text| text.parse::<u64>().ok());
    if let (Some(rows), Some(bytes)) = (rows, bytes) {
        return Ok((rows, bytes));
    }
    let (rows, bytes): (i64, i64) = conn.query_row(
        "SELECT count(*), COALESCE(SUM(length(CAST(heard AS BLOB))), 0) FROM rf_scans",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let totals = (
        u64::try_from(rows).unwrap_or(0),
        u64::try_from(bytes).unwrap_or(0),
    );
    store_totals(conn, totals.0, totals.1, now)?;
    Ok(totals)
}

/// Removes a deleted node's scans from the maintained totals before the foreign-key cascade
/// deletes its rows.
pub(super) fn remove_node_scans(conn: &Connection, node: i64, now: i64) -> Result<()> {
    let (rows, bytes): (i64, i64) = conn.query_row(
        "SELECT count(*), COALESCE(SUM(length(CAST(heard AS BLOB))), 0)
         FROM rf_scans WHERE node_id = ?1",
        [node],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    if rows == 0 {
        return Ok(());
    }
    let (total_rows, total_bytes) = load_totals(conn, now)?;
    let rows = u64::try_from(rows).unwrap_or(0);
    let bytes = u64::try_from(bytes).unwrap_or(0);
    store_totals(
        conn,
        total_rows.saturating_sub(rows),
        total_bytes.saturating_sub(bytes),
        now,
    )
}

impl RfRepo for Store {
    async fn add_scan(&self, scan: NewScan) -> Result<Scan> {
        let Heard {
            duration_ms,
            bsss,
            channels,
        } = scan.heard;
        let stored = Stored { bsss, channels };
        let heard = serde_json::to_string(&stored).map_err(|source| Error::Encode {
            what: "scan",
            source,
        })?;
        let heard_bytes = u64::try_from(heard.len()).unwrap_or(u64::MAX);
        let networks = i64::try_from(stored.bsss.len()).unwrap_or(i64::MAX);
        let now = self.now().as_unix_ms();
        let row = (
            scan.node.get(),
            scan.radio.clone(),
            enum_text(scan.band),
            scan.at.as_unix_ms(),
            enum_text(scan.trigger),
            duration_ms,
        );
        let id = self
            .write(move |conn| {
                let (rows, bytes) = load_totals(conn, now)?;
                let id = conn
                    .prepare_cached(
                        "INSERT INTO rf_scans
                             (node_id, radio, band, at, trigger, duration_ms, networks, heard)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8) RETURNING id",
                    )?
                    .query_row(
                        params![row.0, row.1, row.2, row.3, row.4, row.5, networks, heard],
                        |r| r.get(0),
                    )?;
                store_totals(
                    conn,
                    rows.saturating_add(1),
                    bytes.saturating_add(heard_bytes),
                    now,
                )?;
                Ok(id)
            })
            .await?;
        let scan = NewScan {
            heard: Heard {
                duration_ms,
                bsss: stored.bsss,
                channels: stored.channels,
            },
            ..scan
        };
        Ok(Scan::new(ScanId::new(id), scan))
    }

    async fn latest_scans(&self, since: Timestamp) -> Result<Vec<Scan>> {
        let since = since.as_unix_ms();
        self.read(move |conn| {
            let query = format!(
                "SELECT {SUMMARY}, heard FROM rf_scans AS s
                 WHERE at >= ?1 AND id = (
                     SELECT id FROM rf_scans
                     WHERE node_id = s.node_id AND radio = s.radio
                     ORDER BY at DESC, id DESC LIMIT 1)
                 ORDER BY node_id, radio"
            );
            let mut statement = conn.prepare_cached(&query)?;
            let rows = statement.query_map([since], full)?;
            rows.map(|row| decode(row?)).collect()
        })
        .await
    }

    async fn scans(
        &self,
        node: Option<NodeId>,
        radio: Option<String>,
        before: Option<ScanId>,
        limit: usize,
    ) -> Result<Vec<ScanSummary>> {
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        self.read(move |conn| {
            let query = format!(
                "SELECT {SUMMARY} FROM rf_scans
                 WHERE (?1 IS NULL OR node_id = ?1) AND (?2 IS NULL OR radio = ?2)
                     AND (?3 IS NULL OR id < ?3)
                 ORDER BY id DESC LIMIT ?4"
            );
            let mut statement = conn.prepare_cached(&query)?;
            let rows = statement.query_map(
                params![node.map(NodeId::get), radio, before.map(ScanId::get), limit],
                summary,
            )?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
        .await
    }

    async fn scan(&self, id: ScanId) -> Result<Option<Scan>> {
        self.read(move |conn| {
            let query = format!("SELECT {SUMMARY}, heard FROM rf_scans WHERE id = ?1");
            conn.prepare_cached(&query)?
                .query_row([id.get()], full)
                .optional()?
                .map(decode)
                .transpose()
        })
        .await
    }

    async fn prune_scans(&self, prune: RfPrune) -> Result<usize> {
        let now = self.now().as_unix_ms();
        self.write(move |conn| {
            let (total_rows, total_bytes) = load_totals(conn, now)?;
            let excess_rows = if prune.max_rows > 0 {
                total_rows.saturating_sub(prune.max_rows)
            } else {
                0
            };
            let excess_bytes = if prune.max_bytes > 0 {
                total_bytes.saturating_sub(prune.max_bytes)
            } else {
                0
            };
            let rows: Vec<(i64, i64, i64)> = conn
                .prepare_cached(
                    "SELECT id, at, length(CAST(heard AS BLOB)) FROM rf_scans
                     ORDER BY at, id LIMIT ?1",
                )?
                .query_map([PRUNE_BATCH], |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?))
                })?
                .collect::<rusqlite::Result<_>>()?;
            let before = prune.before.as_unix_ms();
            let mut delete = Vec::new();
            let mut deleted_bytes = 0u64;
            for (index, (id, at, size)) in rows.iter().enumerate() {
                let old = *at < before;
                let over_rows = u64::try_from(index).unwrap_or(u64::MAX) < excess_rows;
                let over_bytes = deleted_bytes < excess_bytes;
                if old || over_rows || over_bytes {
                    delete.push(*id);
                    deleted_bytes = deleted_bytes.saturating_add(u64::try_from(*size).unwrap_or(0));
                } else {
                    break;
                }
            }
            let mut deleted = 0usize;
            for chunk in delete.chunks(400) {
                let marks = vec!["?"; chunk.len()].join(", ");
                deleted += conn
                    .prepare_cached(&format!("DELETE FROM rf_scans WHERE id IN ({marks})"))?
                    .execute(rusqlite::params_from_iter(chunk.iter()))?;
            }
            if deleted > 0 {
                store_totals(
                    conn,
                    total_rows.saturating_sub(u64::try_from(deleted).unwrap_or(u64::MAX)),
                    total_bytes.saturating_sub(deleted_bytes),
                    now,
                )?;
            }
            Ok(deleted)
        })
        .await
    }
}

fn summary(row: &Row<'_>) -> rusqlite::Result<ScanSummary> {
    Ok(ScanSummary {
        id: ScanId::new(row.get(0)?),
        node: NodeId::new(row.get(1)?),
        radio: row.get(2)?,
        band: enum_column(row, 3)?,
        at: timestamp_column(row, 4)?,
        trigger: enum_column(row, 5)?,
        duration_ms: row.get(6)?,
        networks: row.get(7)?,
    })
}

fn full(row: &Row<'_>) -> rusqlite::Result<(ScanSummary, String)> {
    Ok((summary(row)?, row.get(8)?))
}

fn decode((summary, heard): (ScanSummary, String)) -> Result<Scan> {
    let stored: Stored = serde_json::from_str(&heard).map_err(|source| Error::Decode {
        what: "scan",
        key: summary.id.to_string(),
        source,
    })?;
    Ok(Scan {
        id: summary.id,
        node: summary.node,
        radio: summary.radio,
        band: summary.band,
        at: summary.at,
        trigger: summary.trigger,
        duration_ms: summary.duration_ms,
        bsss: stored.bsss,
        channels: stored.channels,
    })
}

#[cfg(test)]
#[path = "rf_tests.rs"]
mod tests;
