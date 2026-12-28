//! [`EventRepo`] on SQLite: the `events` table.

use rusqlite::{Connection, OptionalExtension, Row, params, params_from_iter, types::Value};
use uniwrt_core::{EventId, NodeId, Timestamp};
use uniwrt_model::events::{
    Condition, EventFilter, EventKind, EventLevel, EventRecord, EventWrite, NewEvent,
};

use super::{EventRepo, EventsPrune};
use crate::{
    Error, Result, Store,
    codec::{enum_column, enum_text, timestamp_column},
};

const COLUMNS: &str =
    "id, at, last_at, count, level, category, node, client, cond_key, cond_raised, what";
/// The most events one prune deletes, so the writer is never held long.
const PRUNE_BATCH: i64 = 10_000;

impl EventRepo for Store {
    async fn record_events(&self, writes: Vec<EventWrite>) -> Result<Vec<Option<EventRecord>>> {
        if writes.is_empty() {
            return Ok(Vec::new());
        }
        let encoded = writes
            .into_iter()
            .map(|write| match write {
                EventWrite::Insert(event) => serde_json::to_string(&event.what)
                    .map(|what| (EventWrite::Insert(event), Some(what)))
                    .map_err(|source| Error::Encode {
                        what: "event",
                        source,
                    }),
                fold @ EventWrite::Fold { .. } => Ok((fold, None)),
            })
            .collect::<Result<Vec<_>>>()?;
        self.write(move |conn| {
            let mut records = Vec::with_capacity(encoded.len());
            for (write, what) in encoded {
                records.push(match write {
                    EventWrite::Insert(event) => {
                        Some(insert(conn, event, &what.unwrap_or_default())?)
                    }
                    EventWrite::Fold { id, last_at, count } => {
                        let query = format!(
                            "UPDATE events SET last_at = max(last_at, ?1), count = count + ?2
                             WHERE id = ?3 RETURNING {COLUMNS}"
                        );
                        conn.prepare_cached(&query)?
                            .query_row(params![last_at.as_unix_ms(), count, id.get()], record)
                            .optional()?
                    }
                });
            }
            Ok(records)
        })
        .await
    }

    async fn events(
        &self,
        filter: EventFilter,
        before: Option<(Timestamp, EventId)>,
        limit: usize,
    ) -> Result<Vec<EventRecord>> {
        self.read(move |conn| {
            let mut sql = Where::from(&filter);
            if let Some((at, id)) = before {
                sql.push("(at, id) < (?, ?)", [at.as_unix_ms(), id.get()]);
            }
            let query = format!(
                "SELECT {COLUMNS} FROM events {} ORDER BY at DESC, id DESC LIMIT {}",
                sql.clause(),
                limit.min(10_000)
            );
            select(conn, &query, sql.values)
        })
        .await
    }

    async fn raised_conditions(&self) -> Result<Vec<(String, Timestamp)>> {
        self.read(|conn| {
            let mut statement = conn.prepare_cached(
                "SELECT cond_key, at FROM events
                 WHERE id IN (SELECT max(id) FROM events WHERE cond_key IS NOT NULL
                              GROUP BY cond_key)
                   AND cond_raised = 1
                 ORDER BY cond_key",
            )?;
            let rows =
                statement.query_map([], |row| Ok((row.get(0)?, timestamp_column(row, 1)?)))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
        .await
    }

    async fn prune_events(&self, prune: EventsPrune) -> Result<usize> {
        self.write(move |conn| {
            // The latest raised event of each condition is kept: after a restart it resumes the
            // alert, and its clear event would otherwise stick forever. Computed from the
            // covering `events_condition` index rather than scanning every event row.
            let protected: std::collections::HashSet<i64> = conn
                .prepare_cached(
                    "SELECT id FROM events
                     WHERE cond_raised = 1
                       AND id IN (SELECT max(id) FROM events
                                  WHERE cond_key IS NOT NULL GROUP BY cond_key)",
                )?
                .query_map([], |row| row.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            let batch = usize::try_from(PRUNE_BATCH).unwrap_or(usize::MAX);
            let fetch =
                PRUNE_BATCH.saturating_add(i64::try_from(protected.len()).unwrap_or(i64::MAX));
            let mut chosen = Vec::with_capacity(batch);
            // Age is by the event's latest repeat (`last_at`, updated by folding), not an id
            // prefix: an old event that keeps folding stays fresh while newer old events go.
            let age_rows = conn
                .prepare_cached(
                    "SELECT id FROM events WHERE last_at < ?1
                     ORDER BY last_at, id LIMIT ?2",
                )?
                .query_map(params![prune.before.as_unix_ms(), fetch], |row| {
                    row.get::<_, i64>(0)
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            for id in age_rows {
                if protected.contains(&id) {
                    continue;
                }
                chosen.push(id);
                if chosen.len() == batch {
                    break;
                }
            }
            let mut deleted = delete_ids(conn, &chosen)?;
            // The count cap applies to what actually remains after the age deletions, not an
            // id prefix derived from max(id) (ids can be sparse, and low ids can stay fresh).
            if chosen.len() < batch {
                let total: i64 =
                    conn.query_row("SELECT count(*) FROM events", [], |row| row.get(0))?;
                let remaining = u64::try_from(total).unwrap_or(0);
                let protected_left = u64::try_from(protected.len())
                    .unwrap_or(u64::MAX)
                    .min(remaining);
                let overage = remaining
                    .saturating_sub(protected_left)
                    .saturating_sub(prune.max_events);
                if overage > 0 {
                    let want = usize::try_from(overage)
                        .unwrap_or(usize::MAX)
                        .min(batch - chosen.len());
                    let fetch = i64::try_from(want)
                        .unwrap_or(i64::MAX)
                        .saturating_add(i64::try_from(protected.len()).unwrap_or(i64::MAX));
                    let count_rows = conn
                        .prepare_cached("SELECT id FROM events ORDER BY id LIMIT ?1")?
                        .query_map([fetch], |row| row.get::<_, i64>(0))?
                        .collect::<rusqlite::Result<Vec<_>>>()?;
                    let mut count_chosen = Vec::with_capacity(want);
                    for id in count_rows {
                        if protected.contains(&id) {
                            continue;
                        }
                        count_chosen.push(id);
                        if count_chosen.len() == want {
                            break;
                        }
                    }
                    deleted += delete_ids(conn, &count_chosen)?;
                }
            }
            Ok(deleted)
        })
        .await
    }
}

fn delete_ids(conn: &Connection, ids: &[i64]) -> Result<usize> {
    let mut deleted = 0;
    for chunk in ids.chunks(500) {
        let marks = vec!["?"; chunk.len()].join(", ");
        deleted += conn
            .prepare_cached(&format!("DELETE FROM events WHERE id IN ({marks})"))?
            .execute(params_from_iter(chunk.iter()))?;
    }
    Ok(deleted)
}

fn insert(conn: &Connection, event: NewEvent, what: &str) -> Result<EventRecord> {
    let (key, raised) = event.condition.as_ref().map_or((None, None), |condition| {
        (Some(condition.key.as_str()), Some(condition.raised))
    });
    conn.prepare_cached(
        "INSERT INTO events (at, last_at, count, level, category, kind, node, client, cond_key,
                             cond_raised, what)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
    )?
    .execute(params![
        event.at.as_unix_ms(),
        event.last_at.as_unix_ms(),
        event.count,
        event.level.code(),
        enum_text(event.category),
        event.what.name(),
        event.node.map(NodeId::get),
        event.client.map(|mac| mac.to_string()),
        key,
        raised,
        what,
    ])?;
    let id = EventId::new(conn.last_insert_rowid());
    Ok(EventRecord::new(id, event))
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

    fn clause(&self) -> String {
        if self.clauses.is_empty() {
            String::new()
        } else {
            format!("WHERE {}", self.clauses.join(" AND "))
        }
    }
}

impl From<&EventFilter> for Where {
    fn from(filter: &EventFilter) -> Self {
        let mut sql = Self::default();
        sql.any("category", filter.categories.iter().map(enum_text));
        sql.any("kind", filter.kinds.iter().cloned());
        if let Some(min) = filter.min {
            sql.push("level <= ?", [i64::from(min.code())]);
        }
        sql.any("node", filter.nodes.iter().map(|node| node.get()));
        sql.any("client", filter.clients.iter().map(ToString::to_string));
        if let Some(from) = filter.from {
            sql.push("at >= ?", [from.as_unix_ms()]);
        }
        if let Some(to) = filter.to {
            sql.push("at < ?", [to.as_unix_ms()]);
        }
        sql
    }
}

fn select(conn: &Connection, query: &str, values: Vec<Value>) -> Result<Vec<EventRecord>> {
    // Filters make many shapes of query: not worth caching.
    let mut statement = conn.prepare(query)?;
    let rows = statement.query_map(params_from_iter(values), record)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn record(row: &Row<'_>) -> rusqlite::Result<EventRecord> {
    let what: String = row.get(10)?;
    let what: EventKind = serde_json::from_str(&what).map_err(|err| {
        rusqlite::Error::FromSqlConversionFailure(10, rusqlite::types::Type::Text, Box::new(err))
    })?;
    let condition = row
        .get::<_, Option<String>>(8)?
        .map(|key| -> rusqlite::Result<Condition> {
            Ok(Condition {
                key,
                raised: row.get::<_, Option<bool>>(9)?.unwrap_or(false),
            })
        })
        .transpose()?;
    Ok(EventRecord {
        id: EventId::new(row.get(0)?),
        at: timestamp_column(row, 1)?,
        last_at: timestamp_column(row, 2)?,
        count: row.get(3)?,
        level: EventLevel::from_code(row.get(4)?),
        category: enum_column(row, 5)?,
        node: row.get::<_, Option<i64>>(6)?.map(NodeId::new),
        client: row
            .get::<_, Option<String>>(7)?
            .map(|mac| {
                mac.parse().map_err(|_| {
                    rusqlite::Error::FromSqlConversionFailure(
                        7,
                        rusqlite::types::Type::Text,
                        format!("{mac:?} is not a MAC address").into(),
                    )
                })
            })
            .transpose()?,
        condition,
        what,
    })
}

#[cfg(test)]
#[path = "events_tests.rs"]
mod tests;
