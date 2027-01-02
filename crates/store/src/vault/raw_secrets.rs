//! Migrating stored site revisions whose raw options were written while their names were not
//! yet classified as secrets ([`is_secret_option`]): those plaintext values are sealed into the
//! vault as `config/<id>` secrets, the revisions' documents are pointed at the new references,
//! and any plaintext copies in their stored diffs are replaced in the same transaction.

use std::collections::BTreeMap;

use rusqlite::{Connection, OptionalExtension as _, params};
use serde_json::{Value, json};
use tracing::warn;
use uniwrt_model::site::node::is_secret_option;

use super::{ALG, Sealer, config::SealedSecret};
use crate::{Error, Result};

/// A secret slot's identity across revisions, and the plaintext it held when first migrated.
type Slot = (String, String, String, String);

/// Replaces any plain secret-named raw options in the stored revisions, sealing each value into
/// the vault and updating the revision documents (and their diffs) atomically. Returns how many
/// options were sealed.
pub(crate) fn reseal_revision_raw_secrets(
    conn: &Connection,
    sealer: &Sealer,
    now: i64,
) -> Result<usize> {
    let mut minted: BTreeMap<Slot, String> = BTreeMap::new();
    let mut exact: BTreeMap<(String, String), String> = BTreeMap::new();
    let mut fallback: BTreeMap<String, String> = BTreeMap::new();
    let mut total = 0;
    let mut last = 0i64;
    loop {
        let row = conn
            .prepare_cached("SELECT id, config FROM revisions WHERE id > ?1 ORDER BY id LIMIT 1")?
            .query_row([last], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
            })
            .optional()?;
        let Some((id, text)) = row else {
            break;
        };
        last = id;
        let Ok(mut value) = serde_json::from_str::<Value>(&text) else {
            warn!(
                revision = id,
                "cannot read a stored revision to migrate its raw secrets"
            );
            continue;
        };
        let mut replacements = Vec::new();
        let migrated = migrate_config(
            &mut value,
            conn,
            sealer,
            now,
            &mut minted,
            &mut replacements,
        )?;
        if migrated == 0 {
            continue;
        }
        let updated = serde_json::to_string(&value).map_err(|source| Error::Encode {
            what: "revision",
            source,
        })?;
        conn.prepare_cached("UPDATE revisions SET config = ?2 WHERE id = ?1")?
            .execute(params![id, updated])?;
        total += migrated;
        for (option, plain, name) in replacements {
            exact
                .entry((option, plain.clone()))
                .or_insert_with(|| name.clone());
            if !plain.is_empty() {
                fallback.entry(plain).or_insert(name);
            }
        }
    }
    if !exact.is_empty() || !fallback.is_empty() {
        sanitize_diffs(conn, &exact, &fallback)?;
    }
    Ok(total)
}

/// Seals the secret-named raw options in one document; returns how many were replaced.
fn migrate_config(
    value: &mut Value,
    conn: &Connection,
    sealer: &Sealer,
    now: i64,
    minted: &mut BTreeMap<Slot, String>,
    replacements: &mut Vec<(String, String, String)>,
) -> Result<usize> {
    let Some(nodes) = value.get_mut("nodes").and_then(Value::as_array_mut) else {
        return Ok(0);
    };
    let mut migrated = 0;
    for node in nodes {
        let node_key = match node.get("node") {
            Some(Value::String(id)) => id.clone(),
            Some(Value::Number(id)) => id.to_string(),
            _ => String::new(),
        };
        let Some(raws) = node.get_mut("raw").and_then(Value::as_array_mut) else {
            continue;
        };
        for (index, raw) in raws.iter_mut().enumerate() {
            let section_key = raw
                .get("name")
                .and_then(Value::as_str)
                .map_or_else(|| format!("#{index}"), str::to_owned);
            let Some(options) = raw.get_mut("options").and_then(Value::as_object_mut) else {
                continue;
            };
            for (option, option_value) in options.iter_mut() {
                if !is_secret_option(option) || is_secret_reference(option_value) {
                    continue;
                }
                let Some(plain) = plain_value(option_value) else {
                    continue;
                };
                let slot = (
                    node_key.clone(),
                    section_key.clone(),
                    option.clone(),
                    plain.clone(),
                );
                let name = if let Some(name) = minted.get(&slot) {
                    name.clone()
                } else {
                    let secret = SealedSecret::seal(sealer, plain.as_bytes())?;
                    let name = secret.reference().name().to_owned();
                    conn.prepare_cached(
                        "INSERT INTO vault (name, alg, value, created_at, updated_at)
                         VALUES (?1, ?2, ?3, ?4, ?4)",
                    )?
                    .execute(params![name, ALG, secret.value, now])?;
                    minted.insert(slot, name.clone());
                    name
                };
                replacements.push((option.clone(), plain, name.clone()));
                *option_value = json!({ "secret": name });
                migrated += 1;
            }
        }
    }
    Ok(migrated)
}

fn is_secret_reference(value: &Value) -> bool {
    value
        .as_object()
        .is_some_and(|object| object.contains_key("secret"))
}

/// The plaintext of a legacy secret-named raw option: a string value, or a string list (which
/// cannot be represented as a secret list, so its entries are joined with spaces).
fn plain_value(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Array(items) => {
            let mut parts = Vec::with_capacity(items.len());
            for item in items {
                parts.push(item.as_str()?.to_owned());
            }
            Some(if parts.len() == 1 {
                parts.remove(0)
            } else {
                parts.join(" ")
            })
        }
        _ => None,
    }
}

/// Rewrites stored revision diffs so no plaintext migrated above remains in their `before` or
/// `after` values: the option's new secret reference replaces it.
fn sanitize_diffs(
    conn: &Connection,
    exact: &BTreeMap<(String, String), String>,
    fallback: &BTreeMap<String, String>,
) -> Result<()> {
    let mut last = 0i64;
    loop {
        let row = conn
            .prepare_cached("SELECT id, diff FROM revisions WHERE id > ?1 ORDER BY id LIMIT 1")?
            .query_row([last], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
            })
            .optional()?;
        let Some((id, text)) = row else {
            break;
        };
        last = id;
        let Ok(mut diff) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
        let mut changed = false;
        sanitize_value(&mut diff, None, exact, fallback, &mut changed);
        if !changed {
            continue;
        }
        let updated = serde_json::to_string(&diff).map_err(|source| Error::Encode {
            what: "revision diff",
            source,
        })?;
        conn.prepare_cached("UPDATE revisions SET diff = ?2 WHERE id = ?1")?
            .execute(params![id, updated])?;
    }
    Ok(())
}

fn sanitize_value(
    value: &mut Value,
    option: Option<&str>,
    exact: &BTreeMap<(String, String), String>,
    fallback: &BTreeMap<String, String>,
    changed: &mut bool,
) {
    match value {
        Value::Object(map) => {
            for (key, child) in map.iter_mut() {
                let plain = child_plain(child);
                if let Some(name) = exact.get(&(key.clone(), plain))
                    && matches!(child, Value::String(_) | Value::Array(_))
                {
                    *child = json!({ "secret": name });
                    *changed = true;
                    continue;
                }
                sanitize_value(child, Some(key), exact, fallback, changed);
            }
        }
        Value::Array(items) => {
            let joined = items
                .iter()
                .map(Value::as_str)
                .collect::<Option<Vec<_>>>()
                .map(|parts| parts.join(" "));
            if let Some(joined) = joined
                && let Some(name) = fallback.get(&joined)
            {
                *value = json!({ "secret": name });
                *changed = true;
                return;
            }
            for item in items {
                sanitize_value(item, option, exact, fallback, changed);
            }
        }
        Value::String(text) => {
            let found = option
                .and_then(|option| exact.get(&(option.to_owned(), text.clone())))
                .or_else(|| fallback.get(text));
            if let Some(name) = found {
                *value = json!({ "secret": name });
                *changed = true;
            }
        }
        _ => {}
    }
}

fn child_plain(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Array(items) => items
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(" "),
        _ => String::new(),
    }
}
