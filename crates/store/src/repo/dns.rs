//! [`DnsQueryRepo`] on SQLite: the `dns_queries`, `dns_domains` and `dns_hours` tables, and the
//! statistics' reads over them (pages of queries, totals, top domains).

use std::collections::BTreeMap;

use rusqlite::{Connection, OptionalExtension as _, params, params_from_iter, types::Value};
use uniwrt_core::Timestamp;
use uniwrt_model::dns_queries::{
    DnsClientTotal, DnsHour, DnsHourTotal, DnsQuery, DomainCount, Outcome,
};

use super::{DnsClient, DnsPrune, DnsQueryFilter, DnsQueryRepo, DnsTotals};
use crate::{
    Result, Store,
    codec::{enum_column, enum_text, invalid, timestamp_column},
};

/// The most raw queries one prune deletes, so a long catch-up doesn't hold the writer.
const PRUNE_BATCH: i64 = 20_000;
/// The most old hours one prune removes.
const HOURS_BATCH: i64 = 24;
/// The most old domain-rollup hours one prune removes.
const DOMAINS_BATCH: i64 = 24;
/// The settings key holding the estimated number of raw queries.
const QUERIES_ROWS_KEY: &str = "dns/queries_rows";
/// The settings key holding the estimated bytes of raw queries.
const QUERIES_BYTES_KEY: &str = "dns/queries_bytes";
/// Estimated bytes of one raw query row, matching the SQL expression below.
const ROW_BYTES_SQL: &str = "length(CAST(client AS BLOB)) + COALESCE(length(CAST(mac AS BLOB)), 0)
    + length(CAST(qtype AS BLOB)) + length(CAST(domain AS BLOB))
    + length(CAST(outcome AS BLOB)) + 32";

fn row_bytes(client: &str, mac: Option<&str>, qtype: &str, domain: &str, outcome: &str) -> u64 {
    u64::try_from(
        client.len() + mac.map_or(0, str::len) + qtype.len() + domain.len() + outcome.len() + 32,
    )
    .unwrap_or(u64::MAX)
}

/// The start of the hour holding `at`.
fn hour_of(at: Timestamp) -> i64 {
    at.as_unix_ms().div_euclid(3_600_000) * 3_600_000
}

fn count(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

/// `text` with `LIKE`'s wildcards and its escape character escaped by `\`.
fn like_escaped(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for c in text.chars() {
        if matches!(c, '%' | '_' | '\\') {
            escaped.push('\\');
        }
        escaped.push(c);
    }
    escaped
}

/// An FTS5 trigram phrase matching `text` as a substring, with quotes escaped.
fn fts_phrase(text: &str) -> String {
    let mut phrase = String::with_capacity(text.len() + 2);
    phrase.push('"');
    for c in text.chars() {
        if c == '"' {
            phrase.push('"');
        }
        phrase.push(c);
    }
    phrase.push('"');
    phrase
}

fn count_column(row: &rusqlite::Row<'_>, index: usize) -> rusqlite::Result<u64> {
    u64::try_from(row.get::<_, i64>(index)?).map_err(|err| invalid(index, err))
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
        (QUERIES_ROWS_KEY, rows.to_string()),
        (QUERIES_BYTES_KEY, bytes.to_string()),
    ] {
        save.execute(params![key, value, now])?;
    }
    Ok(())
}

/// The maintained raw-query totals, initialized once from the table for a database written
/// before the counters existed.
fn load_totals(conn: &Connection, now: i64) -> Result<(u64, u64)> {
    let rows = setting(conn, QUERIES_ROWS_KEY)?.and_then(|text| text.parse::<u64>().ok());
    let bytes = setting(conn, QUERIES_BYTES_KEY)?.and_then(|text| text.parse::<u64>().ok());
    if let (Some(rows), Some(bytes)) = (rows, bytes) {
        return Ok((rows, bytes));
    }
    let (rows, bytes): (i64, i64) = conn.query_row(
        &format!("SELECT count(*), COALESCE(SUM({ROW_BYTES_SQL}), 0) FROM dns_queries"),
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

impl DnsQueryRepo for Store {
    async fn record_dns(&self, queries: Vec<DnsQuery>, hours: Vec<DnsHour>) -> Result<()> {
        if queries.is_empty() && hours.is_empty() {
            return Ok(());
        }
        let now = self.now().as_unix_ms();
        self.write(move |conn| {
            let totals = if queries.is_empty() {
                None
            } else {
                Some(load_totals(conn, now)?)
            };
            let mut insert = conn.prepare_cached(
                "INSERT INTO dns_queries (at, client, mac, qtype, domain, outcome)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )?;
            let mut domains: BTreeMap<(i64, String, String), u64> = BTreeMap::new();
            let mut added_bytes = 0u64;
            for query in &queries {
                let client = query.client.to_string();
                let mac = query.mac.map(|mac| mac.to_string());
                let outcome = enum_text(query.outcome);
                insert.execute(params![
                    query.at.as_unix_ms(),
                    client,
                    mac.as_deref(),
                    query.qtype,
                    query.domain,
                    &outcome,
                ])?;
                added_bytes = added_bytes.saturating_add(row_bytes(
                    &client,
                    mac.as_deref(),
                    &query.qtype,
                    &query.domain,
                    &outcome,
                ));
                let hour = hour_of(query.at);
                *domains
                    .entry((hour, outcome, query.domain.clone()))
                    .or_default() += 1;
            }
            if !queries.is_empty() {
                let mut add_domain = conn.prepare_cached(
                    "INSERT INTO dns_domains (hour, outcome, domain, queries) VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT (hour, outcome, domain) DO UPDATE SET
                         queries = queries + excluded.queries",
                )?;
                for ((hour, outcome, domain), queries) in domains {
                    add_domain.execute(params![hour, outcome, domain, count(queries)])?;
                }
                let (rows, bytes) = totals.unwrap_or((0, 0));
                store_totals(
                    conn,
                    rows.saturating_add(u64::try_from(queries.len()).unwrap_or(u64::MAX)),
                    bytes.saturating_add(added_bytes),
                    now,
                )?;
            }
            let mut add = conn.prepare_cached(
                "INSERT INTO dns_hours (hour, client, queries, blocked) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT (hour, client) DO UPDATE SET
                     queries = queries + excluded.queries, blocked = blocked + excluded.blocked",
            )?;
            for hour in &hours {
                add.execute(params![
                    hour_of(hour.hour),
                    hour.client,
                    count(hour.queries),
                    count(hour.blocked),
                ])?;
            }
            Ok(())
        })
        .await
    }

    async fn dns_queries(
        &self,
        filter: DnsQueryFilter,
        before: Option<(Timestamp, i64)>,
        limit: usize,
    ) -> Result<Vec<(i64, DnsQuery)>> {
        self.read(move |conn| {
            let (mut clauses, mut values) = (Vec::new(), Vec::<Value>::new());
            if let Some(since) = filter.since {
                clauses.push("at >= ?");
                values.push(since.as_unix_ms().into());
            }
            match filter.client {
                Some(DnsClient::Mac(mac)) => {
                    clauses.push("mac = ?");
                    values.push(mac.to_string().into());
                }
                Some(DnsClient::Address(address)) => {
                    clauses.push("client = ? AND mac IS NULL");
                    values.push(address.to_string().into());
                }
                None => {}
            }
            if let Some(outcome) = filter.outcome {
                clauses.push("outcome = ?");
                values.push(enum_text(outcome).into());
            }
            if let Some(text) = filter.domain.filter(|text| !text.is_empty()) {
                // Trigram MATCH handles substrings of at least three characters; shorter
                // filters keep the LIKE scan so one- and two-character searches still work.
                if text.chars().count() >= 3 {
                    clauses.push(
                        "id IN (SELECT rowid FROM dns_queries_fts \
                         WHERE dns_queries_fts MATCH ?)",
                    );
                    values.push(fts_phrase(&text).into());
                } else {
                    clauses.push(r"domain LIKE ? ESCAPE '\'");
                    values.push(format!("%{}%", like_escaped(&text)).into());
                }
            }
            if let Some((at, id)) = before {
                clauses.push("(at, id) < (?, ?)");
                values.extend([at.as_unix_ms().into(), id.into()]);
            }
            let filter = if clauses.is_empty() {
                String::new()
            } else {
                format!("WHERE {}", clauses.join(" AND "))
            };
            let limit = limit.min(10_000);
            let sql = format!(
                "SELECT id, at, client, mac, qtype, domain, outcome FROM dns_queries {filter}
                 ORDER BY at DESC, id DESC LIMIT {limit}"
            );
            Ok(conn
                .prepare_cached(&sql)?
                .query_map(params_from_iter(values), |row| {
                    let client: String = row.get(2)?;
                    let mac: Option<String> = row.get(3)?;
                    let query = DnsQuery {
                        at: timestamp_column(row, 1)?,
                        client: client.parse().map_err(|err| invalid(2, err))?,
                        mac: mac
                            .map(|mac| mac.parse())
                            .transpose()
                            .map_err(|err| invalid(3, err))?,
                        qtype: row.get(4)?,
                        domain: row.get(5)?,
                        outcome: enum_column(row, 6)?,
                    };
                    Ok((row.get(0)?, query))
                })?
                .collect::<rusqlite::Result<_>>()?)
        })
        .await
    }

    async fn dns_totals(&self, since: Timestamp) -> Result<DnsTotals> {
        self.read(move |conn| {
            let hours = conn
                .prepare_cached(
                    "SELECT hour, SUM(queries), SUM(blocked) FROM dns_hours
                     WHERE hour >= ?1 GROUP BY hour ORDER BY hour",
                )?
                .query_map([hour_of(since)], |row| {
                    Ok(DnsHourTotal {
                        hour: timestamp_column(row, 0)?,
                        queries: count_column(row, 1)?,
                        blocked: count_column(row, 2)?,
                    })
                })?
                .collect::<rusqlite::Result<_>>()?;
            let clients = conn
                .prepare_cached(
                    "SELECT client, SUM(queries) AS asked, SUM(blocked) FROM dns_hours
                     WHERE hour >= ?1 GROUP BY client ORDER BY asked DESC, client",
                )?
                .query_map([hour_of(since)], |row| {
                    Ok(DnsClientTotal {
                        client: row.get(0)?,
                        queries: count_column(row, 1)?,
                        blocked: count_column(row, 2)?,
                    })
                })?
                .collect::<rusqlite::Result<_>>()?;
            Ok(DnsTotals { hours, clients })
        })
        .await
    }

    async fn dns_top_domains(
        &self,
        since: Timestamp,
        blocked: bool,
        limit: usize,
    ) -> Result<Vec<DomainCount>> {
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        // `outcome IN (…)` rather than `!=`, so each outcome reads `dns_domains_by_outcome`.
        let outcomes = if blocked {
            vec![Outcome::Blocked]
        } else {
            vec![
                Outcome::Forwarded,
                Outcome::Cached,
                Outcome::Local,
                Outcome::Failed,
            ]
        };
        self.read(move |conn| {
            let marks = vec!["?"; outcomes.len()].join(", ");
            let sql = format!(
                "SELECT domain, SUM(queries) AS asked FROM dns_domains
                 WHERE outcome IN ({marks}) AND hour >= ? GROUP BY domain
                 ORDER BY asked DESC, domain LIMIT ?"
            );
            let mut values: Vec<Value> = outcomes.iter().map(|&o| enum_text(o).into()).collect();
            values.extend([hour_of(since).into(), limit.into()]);
            Ok(conn
                .prepare_cached(&sql)?
                .query_map(params_from_iter(values), |row| {
                    Ok(DomainCount {
                        domain: row.get(0)?,
                        queries: count_column(row, 1)?,
                    })
                })?
                .collect::<rusqlite::Result<_>>()?)
        })
        .await
    }

    async fn dns_hours(&self, since: Timestamp) -> Result<Vec<DnsHour>> {
        self.read(move |conn| {
            Ok(conn
                .prepare_cached(
                    "SELECT hour, client, queries, blocked FROM dns_hours
                     WHERE hour >= ?1 ORDER BY hour, client",
                )?
                .query_map([hour_of(since)], |row| {
                    Ok(DnsHour {
                        hour: timestamp_column(row, 0)?,
                        client: row.get(1)?,
                        queries: count_column(row, 2)?,
                        blocked: count_column(row, 3)?,
                    })
                })?
                .collect::<rusqlite::Result<_>>()?)
        })
        .await
    }

    async fn dns_hours_for(&self, client: &str, since: Timestamp) -> Result<Vec<DnsHour>> {
        let client = client.to_owned();
        self.read(move |conn| {
            Ok(conn
                .prepare_cached(
                    "SELECT hour, client, queries, blocked FROM dns_hours
                     WHERE client = ?1 AND hour >= ?2 ORDER BY hour",
                )?
                .query_map(params![client, hour_of(since)], |row| {
                    Ok(DnsHour {
                        hour: timestamp_column(row, 0)?,
                        client: row.get(1)?,
                        queries: count_column(row, 2)?,
                        blocked: count_column(row, 3)?,
                    })
                })?
                .collect::<rusqlite::Result<_>>()?)
        })
        .await
    }

    async fn prune_dns(&self, prune: DnsPrune) -> Result<usize> {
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
                .prepare_cached(&format!(
                    "SELECT id, at, {ROW_BYTES_SQL} FROM dns_queries ORDER BY at, id LIMIT ?1"
                ))?
                .query_map([PRUNE_BATCH], |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?))
                })?
                .collect::<rusqlite::Result<_>>()?;
            let mut delete = Vec::new();
            let mut deleted_bytes = 0u64;
            for (index, (id, at, size)) in rows.iter().enumerate() {
                let old = Timestamp::from_unix_ms(*at) < prune.queries_before;
                let over_rows = u64::try_from(index).unwrap_or(u64::MAX) < excess_rows;
                let over_bytes = deleted_bytes < excess_bytes;
                if old || over_rows || over_bytes {
                    delete.push(*id);
                    deleted_bytes = deleted_bytes.saturating_add(u64::try_from(*size).unwrap_or(0));
                } else {
                    // Oldest first: no later row is old or beyond the caps once this one fits.
                    break;
                }
            }
            let mut queries_deleted = 0usize;
            for chunk in delete.chunks(500) {
                let marks = vec!["?"; chunk.len()].join(", ");
                queries_deleted += conn
                    .prepare_cached(&format!("DELETE FROM dns_queries WHERE id IN ({marks})"))?
                    .execute(params_from_iter(chunk.iter()))?;
            }
            if queries_deleted > 0 {
                let deleted_rows = u64::try_from(queries_deleted).unwrap_or(0);
                store_totals(
                    conn,
                    total_rows.saturating_sub(deleted_rows),
                    total_bytes.saturating_sub(deleted_bytes),
                    now,
                )?;
            }
            let hours = conn
                .prepare_cached(
                    "DELETE FROM dns_hours WHERE hour IN
                     (SELECT hour FROM dns_hours WHERE hour < ?1 GROUP BY hour
                      ORDER BY hour LIMIT ?2)",
                )?
                .execute(params![hour_of(prune.hours_before), HOURS_BATCH])?;
            let domains = conn
                .prepare_cached(
                    "DELETE FROM dns_domains WHERE hour IN
                     (SELECT hour FROM dns_domains WHERE hour < ?1 GROUP BY hour
                      ORDER BY hour LIMIT ?2)",
                )?
                .execute(params![hour_of(prune.queries_before), DOMAINS_BATCH])?;
            Ok(queries_deleted + hours + domains)
        })
        .await
    }
}
