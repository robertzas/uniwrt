//! Migrating stored site revisions whose raw options were written while their names were not
//! yet classified as secrets ([`is_secret_option`]): those plaintext values are sealed into the
//! vault as `config/<id>` secrets, the revisions' documents are pointed at the new references,
//! secret-named `matching` identifiers (which may never identify a section) are removed, and
//! plaintext copies in their stored diffs' raw-option values and matching entries are replaced
//! or dropped in the same transaction.

use std::collections::BTreeMap;

use rusqlite::{Connection, OptionalExtension as _, params};
use serde_json::{Value, json};
use tracing::warn;
use uniwrt_model::site::{diff::Change, node::is_secret_option};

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
            exact.entry((option, plain)).or_insert_with(|| name.clone());
        }
    }
    if total > 0 {
        sanitize_diffs(conn, &exact)?;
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
            if let Some(options) = raw.get_mut("options").and_then(Value::as_object_mut) {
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
            // A secret never identifies a section: drop matching entries whose name or value
            // is a secret, so the document validates and no plaintext stays in `matching`.
            if let Some(matching) = raw.get_mut("matching").and_then(Value::as_object_mut) {
                let before = matching.len();
                matching.retain(|option, value| !is_secret_matching_entry(option, value));
                migrated += before - matching.len();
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

fn is_secret_matching_entry(option: &str, value: &Value) -> bool {
    is_secret_option(option) || is_secret_reference(value)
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
/// `after` values: only values at a raw section option's path are replaced with its secret
/// reference, so paths, operations and unrelated values are never touched.
fn sanitize_diffs(conn: &Connection, exact: &BTreeMap<(String, String), String>) -> Result<()> {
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
        let Ok(parsed) = serde_json::from_str::<Vec<Change>>(&text) else {
            continue;
        };
        let mut changed = false;
        let mut kept = Vec::with_capacity(parsed.len());
        for mut change in parsed {
            if sanitize_change(&mut change, exact, &mut changed) {
                kept.push(change);
            }
        }
        if !changed {
            continue;
        }
        let updated = serde_json::to_string(&kept).map_err(|source| Error::Encode {
            what: "revision diff",
            source,
        })?;
        conn.prepare_cached("UPDATE revisions SET diff = ?2 WHERE id = ?1")?
            .execute(params![id, updated])?;
    }
    Ok(())
}

fn sanitize_change(
    change: &mut Change,
    exact: &BTreeMap<(String, String), String>,
    changed: &mut bool,
) -> bool {
    let path = &change.path;
    if path.first().map(String::as_str) != Some("nodes") {
        return true;
    }
    match path.as_slice() {
        [_] => {
            sanitize_nodes_value(&mut change.before, exact, changed);
            sanitize_nodes_value(&mut change.after, exact, changed);
        }
        [_, _] => {
            sanitize_node_value(&mut change.before, exact, changed);
            sanitize_node_value(&mut change.after, exact, changed);
        }
        [_, _, raw, rest @ ..] if raw == "raw" => {
            if let [_, field, option] = rest
                && field == "matching"
                && (is_secret_option(option)
                    || change.before.as_ref().is_some_and(is_secret_reference)
                    || change.after.as_ref().is_some_and(is_secret_reference))
            {
                *changed = true;
                return false;
            }
            sanitize_raw_path(rest, &mut change.before, exact, changed);
            sanitize_raw_path(rest, &mut change.after, exact, changed);
        }
        _ => {}
    }
    true
}

/// Sanitizes the value at a path below `nodes/<node>/raw`: the whole raw list, one raw section,
/// its options map or one option's value.
fn sanitize_raw_path(
    rest: &[String],
    value: &mut Option<Value>,
    exact: &BTreeMap<(String, String), String>,
    changed: &mut bool,
) {
    let Some(value) = value else {
        return;
    };
    match rest {
        [] => sanitize_raw_array_value(value, exact, changed),
        [_] => sanitize_raw_section_value(value, exact, changed),
        [_, options] if options == "options" => sanitize_options_map(value, exact, changed),
        [_, matching] if matching == "matching" => sanitize_matching_map(value, changed),
        [_, options, option] if options == "options" => {
            if let Some(name) = exact_secret(option, value, exact) {
                *value = json!({ "secret": name });
                *changed = true;
            }
        }
        _ => {}
    }
}

fn sanitize_nodes_value(
    value: &mut Option<Value>,
    exact: &BTreeMap<(String, String), String>,
    changed: &mut bool,
) {
    let Some(Value::Array(nodes)) = value.as_mut() else {
        return;
    };
    for node in nodes {
        sanitize_raw_array_in_node(node, exact, changed);
    }
}

fn sanitize_node_value(
    value: &mut Option<Value>,
    exact: &BTreeMap<(String, String), String>,
    changed: &mut bool,
) {
    if let Some(node) = value.as_mut() {
        sanitize_raw_array_in_node(node, exact, changed);
    }
}

fn sanitize_raw_array_in_node(
    node: &mut Value,
    exact: &BTreeMap<(String, String), String>,
    changed: &mut bool,
) {
    if let Some(raw) = node.get_mut("raw") {
        sanitize_raw_array_value(raw, exact, changed);
    }
}

fn sanitize_raw_array_value(
    value: &mut Value,
    exact: &BTreeMap<(String, String), String>,
    changed: &mut bool,
) {
    let Value::Array(items) = value else {
        return;
    };
    for item in items {
        sanitize_raw_section_value(item, exact, changed);
    }
}

fn sanitize_raw_section_value(
    value: &mut Value,
    exact: &BTreeMap<(String, String), String>,
    changed: &mut bool,
) {
    if let Some(options) = value.get_mut("options") {
        sanitize_options_map(options, exact, changed);
    }
    if let Some(matching) = value.get_mut("matching") {
        sanitize_matching_map(matching, changed);
    }
}

fn sanitize_matching_map(value: &mut Value, changed: &mut bool) {
    let Some(matching) = value.as_object_mut() else {
        return;
    };
    let before = matching.len();
    matching.retain(|option, value| !is_secret_matching_entry(option, value));
    if matching.len() != before {
        *changed = true;
    }
}

fn sanitize_options_map(
    value: &mut Value,
    exact: &BTreeMap<(String, String), String>,
    changed: &mut bool,
) {
    let Some(options) = value.as_object_mut() else {
        return;
    };
    for (option, option_value) in options.iter_mut() {
        if let Some(name) = exact_secret(option, option_value, exact) {
            *option_value = json!({ "secret": name });
            *changed = true;
        }
    }
}

fn exact_secret(
    option: &str,
    value: &Value,
    exact: &BTreeMap<(String, String), String>,
) -> Option<String> {
    if is_secret_reference(value) {
        return None;
    }
    let plain = plain_value(value)?;
    exact.get(&(option.to_owned(), plain)).cloned()
}
