//! [`MetricsRepo`] on SQLite: the `metric_series`, `metrics_raw`, `metrics_1m`, `metrics_1h`
//! and `metric_rollups` tables.

use std::collections::{BTreeMap, HashMap};

use rusqlite::{Connection, OptionalExtension, params, params_from_iter};
use uniwrt_core::Timestamp;
use uniwrt_model::metric::{Entity, Metric, Point, Resolution, Sample};

use super::{MetricsPrune, MetricsRepo};
use crate::{Result, Store};

/// The most buckets one call rolls up: an hour of minutes, a day of hours. A long catch-up
/// takes several calls, so the writer is never held for long.
const MINUTES_PER_CALL: i64 = 60;
const HOURS_PER_CALL: i64 = 24;
const MINUTE: i64 = step_ms(Resolution::Minute);
const HOUR: i64 = step_ms(Resolution::Hour);
/// The most old points one prune removes per table and entity class, so the writer is never
/// held for long; the engine repeats while a call deletes anything.
const PRUNE_BATCH: i64 = 10_000;
/// Bind parameters stay below SQLite's 999-variable floor on old builds.
const ENTITY_CHUNK: usize = 400;
const SERIES_CHUNK: usize = 400;
const RAW_CHUNK: usize = 300;

/// What `ts` and the IN list name in each statement: every series, so SQLite walks the
/// primary key one series at a time instead of scanning the table.
const EVERY_SERIES: &str = "series IN (SELECT id FROM metric_series)";
/// Client series are the high-volume class, pruned with their own shorter retention tier.
const CLIENT_SERIES: &str =
    "series IN (SELECT id FROM metric_series WHERE substr(entity, 1, 7) = 'client:')";
const OTHER_SERIES: &str =
    "series IN (SELECT id FROM metric_series WHERE substr(entity, 1, 7) <> 'client:')";

impl Store {
    /// Reads several metrics of one entity in a single store read: the same points as calling
    /// [`MetricsRepo::metric_points`] for each, returned in the order of `metrics`.
    pub async fn metric_points_many(
        &self,
        entity: &Entity,
        metrics: &[Metric],
        resolution: Resolution,
        from: Timestamp,
        to: Timestamp,
    ) -> Result<Vec<(Metric, Vec<Point>)>> {
        let entity = entity.to_string();
        let metrics = metrics.to_vec();
        self.read(move |conn| {
            let mut out = Vec::with_capacity(metrics.len());
            for metric in metrics {
                let series = conn
                    .prepare_cached(
                        "SELECT id FROM metric_series WHERE entity = ?1 AND metric = ?2",
                    )?
                    .query_row(params![entity, metric.name()], |row| row.get::<_, i64>(0))
                    .optional()?;
                let points = match series {
                    Some(series) => series_points(conn, series, resolution, from, to)?,
                    None => Vec::new(),
                };
                out.push((metric, points));
            }
            Ok(out)
        })
        .await
    }
}

impl MetricsRepo for Store {
    async fn record_metrics(&self, samples: Vec<Sample>) -> Result<()> {
        if samples.is_empty() {
            return Ok(());
        }
        self.write(move |conn| record(conn, &samples)).await
    }

    async fn metric_points(
        &self,
        entity: &Entity,
        metric: Metric,
        resolution: Resolution,
        from: Timestamp,
        to: Timestamp,
    ) -> Result<Vec<Point>> {
        let entity = entity.to_string();
        self.read(move |conn| {
            let Some(series) = conn
                .prepare_cached("SELECT id FROM metric_series WHERE entity = ?1 AND metric = ?2")?
                .query_row(params![entity, metric.name()], |row| row.get::<_, i64>(0))
                .optional()?
            else {
                return Ok(Vec::new());
            };
            series_points(conn, series, resolution, from, to)
        })
        .await
    }

    async fn metric_series(&self, under: Option<Entity>) -> Result<Vec<(Entity, Vec<Metric>)>> {
        let under = under.map(|entity| entity.to_string());
        self.read(move |conn| {
            let mut statement = conn.prepare_cached(
                "SELECT entity, metric FROM metric_series
                 WHERE ?1 IS NULL OR entity = ?1 OR substr(entity, 1, length(?1) + 1) = ?1 || '/'
                 ORDER BY entity, metric",
            )?;
            let rows = statement.query_map([under], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            let mut series = BTreeMap::<Entity, Vec<Metric>>::new();
            for row in rows {
                let (entity, metric) = row?;
                // Names a newer uniwrt wrote are skipped.
                if let (Ok(entity), Ok(metric)) = (entity.parse(), metric.parse()) {
                    series.entry(entity).or_default().push(metric);
                }
            }
            Ok(series
                .into_iter()
                .map(|(entity, mut metrics)| {
                    metrics.sort();
                    (entity, metrics)
                })
                .collect())
        })
        .await
    }

    async fn roll_up_metrics(&self, until: Timestamp, earliest: Timestamp) -> Result<bool> {
        self.write(move |conn| {
            let (until, earliest) = (until.as_unix_ms(), earliest.as_unix_ms());
            let minutes_due = floor(until, MINUTE);
            let earliest_minutes = floor(earliest, MINUTE);
            let stored_minutes = done_until(conn, "minute")?;
            // Start where the last call stopped. An old watermark is clamped to `earliest`
            // unless unrolled raw rows (or minutes) older than that still wait, in which case
            // they are rolled up first so retention cannot prune a hole into the coarser
            // series. A clock that stepped back rewinds the watermark to what is now due
            // (rollups are idempotent, so redoing those windows is harmless, whereas keeping a
            // future watermark would skip every window written until the clock catches up).
            let minutes_from = {
                let stored = stored_minutes.unwrap_or(earliest_minutes);
                let old_raw = if stored_minutes.is_some_and(|done| done < earliest_minutes) {
                    conn.query_row(
                        "SELECT MIN(ts) FROM metrics_raw WHERE ts >= ?1 AND ts < ?2",
                        [stored, earliest_minutes],
                        |row| row.get::<_, Option<i64>>(0),
                    )?
                } else {
                    None
                };
                match old_raw {
                    Some(ts) => floor(ts, MINUTE).max(stored),
                    None => stored.max(earliest_minutes),
                }
                .min(minutes_due)
            };
            if stored_minutes.is_some_and(|done| done != minutes_from) {
                set_done_until(conn, "minute", minutes_from)?;
            }
            let minutes_to = minutes_due.min(minutes_from + MINUTES_PER_CALL * MINUTE);
            if minutes_to > minutes_from {
                roll_up(conn, Resolution::Minute, minutes_from, minutes_to)?;
            }
            let minutes_done = minutes_to.max(minutes_from);
            let hours_due = floor(minutes_done, HOUR);
            let earliest_hours = floor(earliest, HOUR);
            let stored_hours = done_until(conn, "hour")?;
            let hours_from = {
                let stored = stored_hours.unwrap_or(earliest_hours);
                let old_minutes = if stored_hours.is_some_and(|done| done < earliest_hours) {
                    conn.query_row(
                        "SELECT MIN(ts) FROM metrics_1m WHERE ts >= ?1 AND ts < ?2",
                        [stored, earliest_hours],
                        |row| row.get::<_, Option<i64>>(0),
                    )?
                } else {
                    None
                };
                match old_minutes {
                    Some(ts) => floor(ts, HOUR).max(stored),
                    None => stored.max(earliest_hours),
                }
                .min(hours_due)
            };
            if stored_hours.is_some_and(|done| done != hours_from) {
                set_done_until(conn, "hour", hours_from)?;
            }
            let hours_to = hours_due.min(hours_from + HOURS_PER_CALL * HOUR);
            if hours_to > hours_from {
                roll_up(conn, Resolution::Hour, hours_from, hours_to)?;
            }
            Ok(minutes_to < minutes_due || hours_to < hours_due)
        })
        .await
    }

    async fn prune_metrics(&self, before: MetricsPrune) -> Result<usize> {
        self.write(move |conn| {
            // Each finer resolution may only be pruned up to where its rollup has read: raw
            // windows wait for the minute watermark, and minutes for the hour watermark (both
            // series classes share the rollup's watermarks). Without a watermark nothing has
            // been rolled up yet, so that level is left untouched.
            let minute_done = done_until(conn, "minute")?;
            let hour_done = done_until(conn, "hour")?;
            let mut deleted = 0;
            for (table, other, client) in [
                (
                    "metrics_raw",
                    gated(before.raw, minute_done),
                    gated(before.client_raw, minute_done),
                ),
                (
                    "metrics_1m",
                    gated(before.minute, hour_done),
                    gated(before.client_minute, hour_done),
                ),
                ("metrics_1h", Some(before.hour), Some(before.client_hour)),
            ] {
                if let Some(other) = other {
                    deleted += prune_table(conn, table, OTHER_SERIES, other)?;
                }
                if let Some(client) = client {
                    deleted += prune_table(conn, table, CLIENT_SERIES, client)?;
                }
            }
            conn.prepare_cached(
                "DELETE FROM metric_series WHERE
                 NOT EXISTS (SELECT 1 FROM metrics_raw WHERE series = id) AND
                 NOT EXISTS (SELECT 1 FROM metrics_1m WHERE series = id) AND
                 NOT EXISTS (SELECT 1 FROM metrics_1h WHERE series = id)",
            )?
            .execute([])?;
            Ok(deleted)
        })
        .await
    }
}

/// A prune cutoff clamped to the rollup watermark that has already read it; `None` while no
/// rollup has run for that resolution.
fn gated(cutoff: Timestamp, watermark: Option<i64>) -> Option<Timestamp> {
    watermark.map(|done| Timestamp::from_unix_ms(cutoff.as_unix_ms().min(done)))
}

/// A series' points over a range: the resolution asked for, then its tail from finer ones,
/// which rollups have not reached yet.
fn series_points(
    conn: &Connection,
    series: i64,
    resolution: Resolution,
    from: Timestamp,
    to: Timestamp,
) -> Result<Vec<Point>> {
    let mut points = Vec::new();
    let mut from = from.as_unix_ms();
    let to = to.as_unix_ms();
    let mut next = Some(resolution);
    while let Some(resolution) = next {
        let found = points_at(conn, series, resolution, from, to)?;
        if let Some(last) = found.last() {
            from = from.max(last.at.as_unix_ms() + step_ms(resolution));
        }
        points.extend(found);
        next = resolution.finer();
    }
    Ok(points)
}

/// Records `samples` with one series lookup per entity and chunked multi-row upserts. Duplicate
/// windows in the batch keep the last value, as separate calls do.
fn record(conn: &Connection, samples: &[Sample]) -> Result<()> {
    let mut grouped = BTreeMap::<String, BTreeMap<Metric, BTreeMap<i64, f64>>>::new();
    for sample in samples {
        grouped
            .entry(sample.entity.to_string())
            .or_default()
            .entry(sample.metric)
            .or_default()
            .insert(sample.at.as_unix_ms(), sample.value);
    }
    let entities: Vec<&str> = grouped.keys().map(String::as_str).collect();
    let mut ids = series_ids(conn, &entities)?;
    let mut missing = Vec::new();
    for (entity, metrics) in &grouped {
        for metric in metrics.keys() {
            let known = ids
                .get(entity)
                .is_some_and(|known| known.contains_key(metric));
            if !known {
                missing.push((entity.as_str(), metric.name()));
            }
        }
    }
    if !missing.is_empty() {
        insert_series(conn, &missing)?;
        ids = series_ids(conn, &entities)?;
    }
    let mut rows = Vec::with_capacity(samples.len());
    for (entity, metrics) in &grouped {
        let known = ids.get(entity);
        for (metric, points) in metrics {
            let Some(&series) = known.and_then(|known| known.get(metric)) else {
                return Err(rusqlite::Error::QueryReturnedNoRows.into());
            };
            for (&at, &value) in points {
                rows.push((series, at, value));
            }
        }
    }
    upsert_raw(conn, &rows)
}

/// The ids of the existing series of `entities`, in chunks of `entity IN (...)`.
fn series_ids(
    conn: &Connection,
    entities: &[&str],
) -> Result<HashMap<String, HashMap<Metric, i64>>> {
    let mut ids = HashMap::new();
    for chunk in entities.chunks(ENTITY_CHUNK) {
        let marks = vec!["?"; chunk.len()].join(", ");
        let sql = format!("SELECT id, entity, metric FROM metric_series WHERE entity IN ({marks})");
        let mut statement = conn.prepare_cached(&sql)?;
        let rows = statement.query_map(params_from_iter(chunk.iter().copied()), |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })?;
        for row in rows {
            let (id, entity, metric) = row?;
            // Names a newer uniwrt wrote are skipped, as in `metric_series`.
            if let Ok(metric) = metric.parse::<Metric>() {
                ids.entry(entity)
                    .or_insert_with(HashMap::new)
                    .insert(metric, id);
            }
        }
    }
    Ok(ids)
}

fn insert_series(conn: &Connection, keys: &[(&str, &str)]) -> Result<()> {
    for chunk in keys.chunks(SERIES_CHUNK) {
        let values = vec!["(?, ?)"; chunk.len()].join(", ");
        let sql = format!(
            "INSERT INTO metric_series (entity, metric) VALUES {values} ON CONFLICT DO NOTHING"
        );
        let params = chunk.iter().flat_map(|&(entity, metric)| [entity, metric]);
        conn.prepare_cached(&sql)?
            .execute(params_from_iter(params))?;
    }
    Ok(())
}

fn upsert_raw(conn: &Connection, rows: &[(i64, i64, f64)]) -> Result<()> {
    for chunk in rows.chunks(RAW_CHUNK) {
        let values = vec!["(?, ?, ?)"; chunk.len()].join(", ");
        let sql = format!(
            "INSERT INTO metrics_raw (series, ts, value) VALUES {values}
             ON CONFLICT (series, ts) DO UPDATE SET value = excluded.value"
        );
        let mut params: Vec<&dyn rusqlite::ToSql> = Vec::with_capacity(chunk.len() * 3);
        for (series, ts, value) in chunk {
            params.push(series);
            params.push(ts);
            params.push(value);
        }
        conn.prepare_cached(&sql)?.execute(params.as_slice())?;
    }
    Ok(())
}

/// Deletes at most [`PRUNE_BATCH`] rows of one table in `class` older than `before`.
fn prune_table(conn: &Connection, table: &str, class: &str, before: Timestamp) -> Result<usize> {
    let sql = format!(
        "DELETE FROM {table} WHERE (series, ts) IN (
             SELECT series, ts FROM {table}
             WHERE {class} AND ts < ?1
             LIMIT ?2
         )"
    );
    Ok(conn
        .prepare_cached(&sql)?
        .execute(params![before.as_unix_ms(), PRUNE_BATCH])?)
}

fn points_at(
    conn: &Connection,
    series: i64,
    resolution: Resolution,
    from: i64,
    to: i64,
) -> Result<Vec<Point>> {
    let sql = match resolution {
        Resolution::Raw => {
            "SELECT ts, value, value, value FROM metrics_raw
             WHERE series = ?1 AND ts >= ?2 AND ts < ?3 ORDER BY ts"
        }
        Resolution::Minute => {
            "SELECT ts, low, mean, high FROM metrics_1m
             WHERE series = ?1 AND ts >= ?2 AND ts < ?3 ORDER BY ts"
        }
        Resolution::Hour => {
            "SELECT ts, low, mean, high FROM metrics_1h
             WHERE series = ?1 AND ts >= ?2 AND ts < ?3 ORDER BY ts"
        }
    };
    Ok(conn
        .prepare_cached(sql)?
        .query_map(params![series, from, to], |row| {
            Ok(Point {
                at: Timestamp::from_unix_ms(row.get(0)?),
                min: row.get(1)?,
                avg: row.get(2)?,
                max: row.get(3)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?)
}

/// Rolls the finer resolution up into `into`'s buckets from `from` to `to`, and records how far
/// it got. Buckets are recomputed whole, so rolling one up again is harmless.
fn roll_up(conn: &Connection, into: Resolution, from: i64, to: i64) -> Result<()> {
    let (table, source, size, name) = match into {
        Resolution::Minute => ("metrics_1m", "metrics_raw", MINUTE, "minute"),
        Resolution::Hour => ("metrics_1h", "metrics_1m", HOUR, "hour"),
        Resolution::Raw => return Ok(()),
    };
    // Raw windows are single values; minutes carry their own envelope and weight. Grouping
    // computes the bucket's aggregates and its newest timestamp; joining back to the source by
    // primary key reads that row's last value without a per-series window sort.
    let (low, mean, high, last, n) = match into {
        Resolution::Minute => ("value", "value", "value", "value", "1"),
        _ => ("low", "mean", "high", "last", "n"),
    };
    conn.prepare_cached(&format!(
        "WITH groups AS (
             SELECT series, ts - ts % {size} AS bucket,
                 min({low}) AS low, sum({mean} * {n}) / sum({n}) AS mean,
                 max({high}) AS high, sum({n}) AS n, max(ts) AS last_ts
             FROM {source} WHERE {EVERY_SERIES} AND ts >= ?1 AND ts < ?2
             GROUP BY series, bucket
         )
         INSERT INTO {table} (series, ts, low, mean, high, last, n)
         SELECT g.series, g.bucket, g.low, g.mean, g.high, s.{last}, g.n
         FROM groups g JOIN {source} s ON s.series = g.series AND s.ts = g.last_ts
         ON CONFLICT (series, ts) DO UPDATE SET low = excluded.low, mean = excluded.mean,
         high = excluded.high, last = excluded.last, n = excluded.n"
    ))?
    .execute([from, to])?;
    conn.prepare_cached(
        "INSERT INTO metric_rollups (resolution, done_until) VALUES (?1, ?2)
         ON CONFLICT (resolution) DO UPDATE SET done_until = excluded.done_until",
    )?
    .execute(params![name, to])?;
    Ok(())
}

fn done_until(conn: &Connection, resolution: &str) -> Result<Option<i64>> {
    Ok(conn
        .prepare_cached("SELECT done_until FROM metric_rollups WHERE resolution = ?1")?
        .query_row([resolution], |row| row.get(0))
        .optional()?)
}

fn set_done_until(conn: &Connection, resolution: &str, done: i64) -> Result<()> {
    conn.prepare_cached(
        "INSERT INTO metric_rollups (resolution, done_until) VALUES (?1, ?2)
         ON CONFLICT (resolution) DO UPDATE SET done_until = excluded.done_until",
    )?
    .execute(params![resolution, done])?;
    Ok(())
}

fn floor(ms: i64, size: i64) -> i64 {
    ms - ms.rem_euclid(size)
}

#[expect(clippy::cast_possible_truncation, reason = "an hour at most")]
const fn step_ms(resolution: Resolution) -> i64 {
    resolution.step().as_millis() as i64
}

#[cfg(test)]
#[path = "metrics_tests.rs"]
mod tests;
