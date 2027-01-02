//! [`LogRepo`] on SQLite: the `logs`, `logs_fts`, `log_sources` and `log_searches` tables.

use std::{collections::BTreeMap, time::Duration};

use rusqlite::{Connection, OptionalExtension, Row, params, params_from_iter, types::Value};
use uniwrt_core::{LogId, NodeId, SearchId, Timestamp, UserId};
use uniwrt_model::log::{
    LogBucket, LogEntry, LogFilter, LogRecord, LogSources, LogVia, NewLog, SavedSearch, Severity,
};

use super::{LogRepo, LogsPrune};
use crate::{
    Error, Result, Store,
    codec::{constraint, timestamp_column},
};

const COLUMNS: &str =
    "id, time, received, node, host, via, seq, facility, severity, program, pid, message, pattern";
/// The most entries one prune deletes, so the writer is never held long.
const PRUNE_BATCH: i64 = 10_000;
/// Bytes an entry takes besides its text, which is stored twice (the row and the full-text
/// index): the row's numbers and header, and its two index entries.
const ROW_OVERHEAD: u64 = 96;
/// The settings key holding the estimated total bytes of retained logs.
const LOG_BYTES_KEY: &str = "logs/bytes";
/// The estimated size of one log row, matching [`entry_bytes`].
const ROW_BYTES_SQL: &str = "2 * (length(message) + COALESCE(length(program), 0) \
     + COALESCE(length(host), 0) + COALESCE(length(pattern), 0)) + 96";
/// The most words of a text filter that are searched for.
const MAX_TERMS: usize = 16;
/// The most histogram buckets one call may allocate (the API asks for at most 500).
const MAX_HISTOGRAM_BUCKETS: usize = 100_000;

/// One bounded prune pass: delete what arrived before `before` when given, then more while the
/// retained logs exceed `max_bytes`.
fn prune_logs_tx(
    conn: &Connection,
    before: Option<Timestamp>,
    max_bytes: u64,
    now: i64,
) -> Result<usize> {
    let (first, last): (Option<i64>, Option<i64>) = conn.query_row(
        "SELECT (SELECT min(id) FROM logs), (SELECT max(id) FROM logs)",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    if let Some(before) = before {
        conn.execute(
            "DELETE FROM log_sources WHERE last_seen < ?1",
            [before.as_unix_ms()],
        )?;
    }
    let (Some(first), Some(_last)) = (first, last) else {
        return Ok(0);
    };
    // Ids grow in arrival order: the first that arrived in time, found by walking up from the
    // oldest, but only within this batch so a backlog is not rescanned.
    let window_end = first.saturating_add(PRUNE_BATCH);
    let in_time = match before {
        Some(before) => conn
            .query_row(
                "SELECT id FROM logs WHERE id < ?1 AND received >= ?2 ORDER BY id LIMIT 1",
                [window_end, before.as_unix_ms()],
                |row| row.get::<_, i64>(0),
            )
            .optional()?
            .unwrap_or(window_end),
        None => first,
    };
    // Actual byte sizes of the oldest rows in this batch, against the maintained total.
    let rows: Vec<(i64, u64)> = conn
        .prepare_cached(&format!(
            "SELECT id, {ROW_BYTES_SQL} FROM logs WHERE id >= ?1 AND id < ?2 ORDER BY id"
        ))?
        .query_map(params![first, window_end], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                u64::try_from(row.get::<_, i64>(1)?).unwrap_or(0),
            ))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let total = load_log_bytes(conn, now)?;
    let target = total.saturating_sub(max_bytes);
    let size_cut = if target == 0 {
        first
    } else {
        let mut bytes = 0u64;
        let mut cut = window_end;
        for &(id, size) in &rows {
            bytes = bytes.saturating_add(size);
            if bytes >= target {
                cut = id.saturating_add(1);
                break;
            }
        }
        cut
    };
    let keep_from = in_time.max(size_cut).min(window_end);
    let deleted_bytes = rows
        .iter()
        .filter(|(id, _)| *id < keep_from)
        .fold(0u64, |sum, (_, size)| sum.saturating_add(*size));
    let deleted = if keep_from > first {
        conn.execute("DELETE FROM logs WHERE id < ?1", [keep_from])?
    } else {
        0
    };
    if deleted_bytes > 0 {
        store_log_bytes(conn, total.saturating_sub(deleted_bytes), now)?;
    }
    Ok(deleted)
}

fn entry_bytes(
    message: &str,
    program: Option<&str>,
    host: Option<&str>,
    pattern: Option<&str>,
) -> u64 {
    let chars = |text: &str| u64::try_from(text.chars().count()).unwrap_or(u64::MAX);
    let text = chars(message)
        .saturating_add(program.map_or(0, chars))
        .saturating_add(host.map_or(0, chars))
        .saturating_add(pattern.map_or(0, chars));
    text.saturating_mul(2).saturating_add(ROW_OVERHEAD)
}

/// The retained logs' estimated bytes as last maintained, when the setting is valid.
fn stored_log_bytes(conn: &Connection) -> Result<Option<u64>> {
    let stored: Option<String> = conn
        .prepare_cached("SELECT value FROM settings WHERE key = ?1")?
        .query_row([LOG_BYTES_KEY], |row| row.get(0))
        .optional()?;
    Ok(stored.and_then(|text| text.parse::<u64>().ok()))
}

/// The exact estimated bytes of all retained log rows (one scan, for a database predating the
/// maintained setting).
fn sum_log_bytes(conn: &Connection) -> Result<u64> {
    let bytes: i64 = conn.query_row(
        &format!("SELECT COALESCE(SUM({ROW_BYTES_SQL}), 0) FROM logs"),
        [],
        |row| row.get(0),
    )?;
    Ok(u64::try_from(bytes).unwrap_or(0))
}

/// The retained logs' estimated bytes: the maintained setting, or one exact summation when an
/// older database has never recorded it (then stored for later calls).
fn load_log_bytes(conn: &Connection, now: i64) -> Result<u64> {
    if let Some(bytes) = stored_log_bytes(conn)? {
        return Ok(bytes);
    }
    let bytes = sum_log_bytes(conn)?;
    store_log_bytes(conn, bytes, now)?;
    Ok(bytes)
}

fn store_log_bytes(conn: &Connection, bytes: u64, now: i64) -> Result<()> {
    conn.prepare_cached(
        "INSERT INTO settings (key, value, updated_at) VALUES (?1, ?2, ?3)
         ON CONFLICT (key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
    )?
    .execute(params![LOG_BYTES_KEY, bytes.to_string(), now])?;
    Ok(())
}

impl LogRepo for Store {
    async fn record_logs(&self, logs: Vec<NewLog>) -> Result<Vec<LogRecord>> {
        if logs.is_empty() {
            return Ok(Vec::new());
        }
        let now = self.now().as_unix_ms();
        self.write(move |conn| {
            let mut insert = conn.prepare_cached(
                "INSERT INTO logs (time, received, node, host, via, seq, facility, severity,
                                   program, pid, message, pattern)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            )?;
            let mut index = conn.prepare_cached(
                "INSERT INTO logs_fts (rowid, program, message) VALUES (?1, ?2, ?3)",
            )?;
            let mut sources = BTreeMap::<(&str, String), i64>::new();
            let mut records = Vec::with_capacity(logs.len());
            let total = match stored_log_bytes(conn)? {
                Some(bytes) => bytes,
                None => sum_log_bytes(conn)?,
            };
            let mut added_bytes = 0u64;
            for log in logs {
                let entry = &log.entry;
                added_bytes = added_bytes.saturating_add(entry_bytes(
                    &entry.message,
                    entry.program.as_deref(),
                    log.host.as_deref(),
                    log.pattern.as_deref(),
                ));
                insert.execute(params![
                    entry.time.as_unix_ms(),
                    log.received.as_unix_ms(),
                    log.node.map(NodeId::get),
                    log.host,
                    i64::from(log.via == LogVia::Syslog),
                    entry.seq.and_then(|seq| i64::try_from(seq).ok()),
                    entry.facility,
                    entry.severity.code(),
                    entry.program,
                    entry.pid,
                    entry.message,
                    log.pattern,
                ])?;
                let id = conn.last_insert_rowid();
                index.execute(params![id, entry.program, entry.message])?;
                let received = log.received.as_unix_ms();
                for (kind, name) in [("host", &log.host), ("program", &entry.program)] {
                    if let Some(name) = name {
                        let last = sources.entry((kind, name.clone())).or_default();
                        *last = (*last).max(received);
                    }
                }
                records.push(LogRecord::new(LogId::new(id), log));
            }
            let mut source = conn.prepare_cached(
                "INSERT INTO log_sources (kind, name, last_seen) VALUES (?1, ?2, ?3)
                 ON CONFLICT DO UPDATE SET last_seen = max(last_seen, excluded.last_seen)",
            )?;
            for ((kind, name), last_seen) in sources {
                source.execute(params![kind, name, last_seen])?;
            }
            store_log_bytes(conn, total.saturating_add(added_bytes), now)?;
            Ok(records)
        })
        .await
    }

    async fn logs(
        &self,
        filter: LogFilter,
        before: Option<(Timestamp, LogId)>,
        limit: usize,
    ) -> Result<Vec<LogRecord>> {
        self.read(move |conn| {
            let mut sql = Where::from(&filter);
            if let Some((time, id)) = before {
                sql.push("(time, id) < (?, ?)", [time.as_unix_ms(), id.get()]);
            }
            let query = format!(
                "SELECT {COLUMNS} FROM logs {} ORDER BY time DESC, id DESC LIMIT {}",
                sql.clause(),
                limit.min(10_000)
            );
            select(conn, &query, sql.values)
        })
        .await
    }

    async fn log_context(&self, id: LogId, around: usize) -> Result<Vec<LogRecord>> {
        self.read(move |conn| {
            let query = format!("SELECT {COLUMNS} FROM logs WHERE id = ?");
            let Some(pivot) = select(conn, &query, vec![Value::Integer(id.get())])?.pop() else {
                return Ok(Vec::new());
            };
            let at = vec![
                Value::Integer(pivot.entry.time.as_unix_ms()),
                Value::Integer(id.get()),
            ];
            let around = around.min(1_000);
            let before = format!(
                "SELECT {COLUMNS} FROM logs WHERE (time, id) < (?, ?)
                 ORDER BY time DESC, id DESC LIMIT {around}"
            );
            let after = format!(
                "SELECT {COLUMNS} FROM logs WHERE (time, id) > (?, ?)
                 ORDER BY time, id LIMIT {around}"
            );
            let mut records = select(conn, &before, at.clone())?;
            records.reverse();
            records.push(pivot);
            records.extend(select(conn, &after, at)?);
            Ok(records)
        })
        .await
    }

    async fn log_histogram(
        &self,
        filter: LogFilter,
        from: Timestamp,
        to: Timestamp,
        step: Duration,
    ) -> Result<Vec<LogBucket>> {
        let step = i128::try_from(step.as_millis()).unwrap_or(i128::MAX).max(1);
        let (from_ms, to_ms) = (from.as_unix_ms(), to.as_unix_ms());
        if to_ms <= from_ms {
            return Ok(Vec::new());
        }
        let from_i = i128::from(from_ms);
        let span = i128::from(to_ms) - from_i;
        let count = span / step + i128::from(span % step != 0);
        if count > i128::try_from(MAX_HISTOGRAM_BUCKETS).unwrap_or(i128::MAX) {
            return Err(Error::TooManyBuckets {
                buckets: u128::try_from(count).unwrap_or(u128::MAX),
                max: MAX_HISTOGRAM_BUCKETS,
            });
        }
        let buckets = usize::try_from(count).unwrap_or(0);
        let mut histogram: Vec<_> = (0..buckets)
            .map(|index| {
                let start = from_i + step * i128::try_from(index).unwrap_or(0);
                let start =
                    i64::try_from(start).unwrap_or(if start < 0 { i64::MIN } else { i64::MAX });
                LogBucket {
                    start: Timestamp::from_unix_ms(start),
                    counts: [0; 8],
                }
            })
            .collect();
        let step_ms = i64::try_from(step).unwrap_or(i64::MAX);
        self.read(move |conn| {
            let mut sql = Where::from(&filter);
            sql.push("time >= ? AND time < ?", [from_ms, to_ms]);
            // The covering `logs_time_severity` index answers an unfiltered range without
            // touching the log rows themselves (migration 0033). When the range or step does
            // not fit signed 64-bit arithmetic, bucket the returned timestamps here in i128.
            if span <= i128::from(i64::MAX) && step <= i128::from(i64::MAX) {
                let query = format!(
                    "SELECT (time - ?) / ?, severity, count(*) FROM logs {}
                     GROUP BY 1, 2",
                    sql.clause()
                );
                let mut values = vec![Value::Integer(from_ms), Value::Integer(step_ms)];
                values.extend(sql.values);
                let mut statement = conn.prepare(&query)?;
                let rows = statement.query_map(params_from_iter(values), |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, i64>(2)?,
                    ))
                })?;
                for row in rows {
                    let (bucket, severity, count) = row?;
                    if let Some(bucket) = usize::try_from(bucket)
                        .ok()
                        .and_then(|b| histogram.get_mut(b))
                    {
                        let counts = usize::try_from(severity.clamp(0, 7)).unwrap_or(7);
                        bucket.counts[counts] = bucket.counts[counts]
                            .saturating_add(u32::try_from(count).unwrap_or(u32::MAX));
                    }
                }
            } else {
                let query = format!(
                    "SELECT time, severity, count(*) FROM logs {} GROUP BY 1, 2",
                    sql.clause()
                );
                let mut statement = conn.prepare(&query)?;
                let rows = statement.query_map(params_from_iter(sql.values), |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, i64>(2)?,
                    ))
                })?;
                for row in rows {
                    let (time, severity, count) = row?;
                    let bucket = (i128::from(time) - from_i) / step;
                    if let Some(bucket) = usize::try_from(bucket)
                        .ok()
                        .and_then(|b| histogram.get_mut(b))
                    {
                        let counts = usize::try_from(severity.clamp(0, 7)).unwrap_or(7);
                        bucket.counts[counts] = bucket.counts[counts]
                            .saturating_add(u32::try_from(count).unwrap_or(u32::MAX));
                    }
                }
            }
            Ok(histogram)
        })
        .await
    }

    async fn last_log(&self, node: NodeId) -> Result<Option<LogRecord>> {
        self.read(move |conn| {
            let query =
                format!("SELECT {COLUMNS} FROM logs WHERE node = ? ORDER BY id DESC LIMIT 1");
            Ok(select(conn, &query, vec![Value::Integer(node.get())])?.pop())
        })
        .await
    }

    async fn log_sources(&self, since: Timestamp) -> Result<LogSources> {
        self.read(move |conn| {
            let mut statement = conn.prepare_cached(
                "SELECT kind, name FROM log_sources WHERE last_seen >= ?1 ORDER BY name",
            )?;
            let rows = statement.query_map([since.as_unix_ms()], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            let mut sources = LogSources::default();
            for row in rows {
                let (kind, name) = row?;
                match kind.as_str() {
                    "host" => sources.hosts.push(name),
                    _ => sources.programs.push(name),
                }
            }
            Ok(sources)
        })
        .await
    }

    async fn log_bytes(&self) -> Result<u64> {
        self.read(|conn| Ok(stored_log_bytes(conn)?.unwrap_or(sum_log_bytes(conn)?)))
            .await
    }

    async fn prune_logs(&self, prune: LogsPrune) -> Result<usize> {
        let now = self.now().as_unix_ms();
        self.write(move |conn| prune_logs_tx(conn, Some(prune.before), prune.max_bytes, now))
            .await
    }

    async fn prune_logs_by_size(&self, max_bytes: u64) -> Result<usize> {
        let now = self.now().as_unix_ms();
        self.write(move |conn| prune_logs_tx(conn, None, max_bytes, now))
            .await
    }

    async fn saved_searches(&self) -> Result<Vec<SavedSearch>> {
        self.read(|conn| {
            let mut statement = conn.prepare_cached(
                "SELECT id, name, filter, created_by, created_at FROM log_searches ORDER BY name",
            )?;
            let rows = statement.query_map([], |row| {
                Ok((
                    SearchId::new(row.get(0)?),
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<i64>>(3)?.map(UserId::new),
                    timestamp_column(row, 4)?,
                ))
            })?;
            let mut searches = Vec::new();
            for row in rows {
                let (id, name, filter, created_by, created_at) = row?;
                let filter = serde_json::from_str(&filter).map_err(|source| Error::Decode {
                    what: "saved search",
                    key: id.to_string(),
                    source,
                })?;
                searches.push(SavedSearch {
                    id,
                    name,
                    filter,
                    created_by,
                    created_at,
                });
            }
            Ok(searches)
        })
        .await
    }

    async fn save_search(
        &self,
        name: String,
        filter: LogFilter,
        by: Option<UserId>,
    ) -> Result<SavedSearch> {
        let json = serde_json::to_string(&filter).map_err(|source| Error::Encode {
            what: "saved search",
            source,
        })?;
        let created_at = self.now();
        self.write(move |conn| {
            conn.execute(
                "INSERT INTO log_searches (name, filter, created_by, created_at)
                 VALUES (?1, ?2, ?3, ?4)",
                params![name, json, by.map(UserId::get), created_at.as_unix_ms()],
            )
            .map_err(|err| constraint(err, "saved search", &name))?;
            Ok(SavedSearch {
                id: SearchId::new(conn.last_insert_rowid()),
                name,
                filter,
                created_by: by,
                created_at,
            })
        })
        .await
    }

    async fn delete_search(&self, id: SearchId) -> Result<bool> {
        self.write(move |conn| {
            Ok(conn.execute("DELETE FROM log_searches WHERE id = ?1", [id.get()])? > 0)
        })
        .await
    }
}

/// A WHERE clause and its values, in order.
#[derive(Default)]
struct Where {
    clauses: Vec<String>,
    values: Vec<Value>,
}

impl Where {
    fn push<V: Into<Value>>(
        &mut self,
        clause: impl Into<String>,
        values: impl IntoIterator<Item = V>,
    ) {
        self.clauses.push(clause.into());
        self.values.extend(values.into_iter().map(Into::into));
    }

    /// `column IN (?, …)` over the values, when there are any.
    fn any<V: Into<Value>>(&mut self, column: &str, values: impl ExactSizeIterator<Item = V>) {
        if values.len() > 0 {
            let marks = vec!["?"; values.len()].join(", ");
            self.push(format!("{column} IN ({marks})"), values);
        }
    }

    /// `node IN (…) OR host IN (…)`: the nodes and hosts a filter names are one set of sources.
    fn sources(&mut self, filter: &LogFilter) {
        let marks = |n: usize| vec!["?"; n].join(", ");
        let nodes = filter.nodes.iter().map(|node| Value::from(node.get()));
        let hosts = filter.hosts.iter().map(|host| Value::from(host.clone()));
        let clause = match (filter.nodes.len(), filter.hosts.len()) {
            (0, 0) => return,
            (n, 0) => format!("node IN ({})", marks(n)),
            (0, h) => format!("host IN ({})", marks(h)),
            (n, h) => format!("(node IN ({}) OR host IN ({}))", marks(n), marks(h)),
        };
        self.push(clause, nodes.chain(hosts).collect::<Vec<_>>());
    }

    fn clause(&self) -> String {
        if self.clauses.is_empty() {
            String::new()
        } else {
            format!("WHERE {}", self.clauses.join(" AND "))
        }
    }
}

impl From<&LogFilter> for Where {
    fn from(filter: &LogFilter) -> Self {
        let mut sql = Self::default();
        sql.sources(filter);
        sql.any("program", filter.programs.iter().cloned());
        if let Some(min) = filter.min {
            sql.push("severity <= ?", [i64::from(min.code())]);
        }
        if filter.annotated {
            sql.clauses.push("pattern IS NOT NULL".to_owned());
        }
        if let Some(from) = filter.from {
            sql.push("time >= ?", [from.as_unix_ms()]);
        }
        if let Some(to) = filter.to {
            sql.push("time < ?", [to.as_unix_ms()]);
        }
        if let Some(text) = &filter.text {
            let (wanted, unwanted) = fts_terms(text);
            if !wanted.is_empty() {
                sql.push(
                    "id IN (SELECT rowid FROM logs_fts WHERE logs_fts MATCH ?)",
                    [wanted.join(" ")],
                );
            }
            if !unwanted.is_empty() {
                sql.push(
                    "id NOT IN (SELECT rowid FROM logs_fts WHERE logs_fts MATCH ?)",
                    [unwanted.join(" OR ")],
                );
            }
        }
        sql
    }
}

/// A text filter as FTS5 phrases: the words and `"phrases"` that must appear, and those
/// (`-word`) that must not. A word ending in `*` is a prefix. Words without a letter or digit
/// are skipped, as the index has no tokens for them.
pub(super) fn fts_terms(text: &str) -> (Vec<String>, Vec<String>) {
    let (mut wanted, mut unwanted) = (Vec::new(), Vec::new());
    let mut rest = text.trim_start();
    while !rest.is_empty() && wanted.len() + unwanted.len() < MAX_TERMS {
        let negated = rest.starts_with('-');
        if negated {
            rest = &rest[1..];
        }
        let (word, prefix, after) = if let Some(quoted) = rest.strip_prefix('"') {
            let end = quoted.find('"').unwrap_or(quoted.len());
            (&quoted[..end], false, quoted.get(end + 1..).unwrap_or(""))
        } else {
            let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
            let word = &rest[..end];
            let stem = word.trim_end_matches('*');
            (stem, stem.len() < word.len(), &rest[end..])
        };
        rest = after.trim_start();
        if !word.chars().any(char::is_alphanumeric) {
            continue;
        }
        let phrase = format!(
            "\"{}\"{}",
            word.replace('"', "\"\""),
            if prefix { " *" } else { "" }
        );
        if negated { &mut unwanted } else { &mut wanted }.push(phrase);
    }
    (wanted, unwanted)
}

fn select(conn: &Connection, query: &str, values: Vec<Value>) -> Result<Vec<LogRecord>> {
    // Filters make many shapes of query: not worth caching.
    let mut statement = conn.prepare(query)?;
    let rows = statement.query_map(params_from_iter(values), record)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn record(row: &Row<'_>) -> rusqlite::Result<LogRecord> {
    Ok(LogRecord {
        id: LogId::new(row.get(0)?),
        received: timestamp_column(row, 2)?,
        node: row.get::<_, Option<i64>>(3)?.map(NodeId::new),
        host: row.get(4)?,
        via: if row.get::<_, i64>(5)? == 1 {
            LogVia::Syslog
        } else {
            LogVia::Agent
        },
        entry: LogEntry {
            seq: row
                .get::<_, Option<i64>>(6)?
                .and_then(|seq| u64::try_from(seq).ok()),
            time: timestamp_column(row, 1)?,
            facility: row.get(7)?,
            severity: Severity::from_code(row.get(8)?),
            program: row.get(9)?,
            pid: row.get(10)?,
            message: row.get(11)?,
        },
        pattern: row.get(12)?,
    })
}

#[cfg(test)]
#[path = "logs_tests.rs"]
mod tests;
