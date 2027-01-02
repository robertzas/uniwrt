//! Forward-only schema migrations, embedded at build time and tracked in `PRAGMA user_version`.

use std::{
    fs::{self, OpenOptions},
    io::{self, Write as _},
    os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _, PermissionsExt as _},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use rusqlite::Connection;
use tracing::info;

use crate::{Error, Result};

struct Migration {
    name: &'static str,
    sql: &'static str,
}

macro_rules! migrations {
    ($($name:literal),* $(,)?) => {
        &[$(Migration { name: $name, sql: include_str!(concat!("../migrations/", $name, ".sql")) }),*]
    };
}

/// Migration N (1-based) brings the schema from version N-1 to N. Append only.
const MIGRATIONS: &[Migration] = migrations![
    "0001_nodes",
    "0002_vault_host_keys",
    "0003_users_sessions_audit",
    "0004_jobs_inventory_backups",
    "0005_topology",
    "0006_clients",
    "0007_metrics",
    "0008_logs",
    "0009_events",
    "0010_alerts",
    "0011_notifiers",
    "0012_rf",
    "0013_revisions",
    "0014_applies",
    "0015_drift",
    "0016_speed_tests",
    "0017_client_blocks",
    "0018_client_wifi",
    "0019_backhaul_failures",
    "0020_ztp",
    "0021_ztp_port",
    "0022_floors",
    "0023_floor_walls",
    "0024_rollouts",
    "0025_backup_retention",
    "0026_ztp_readoption",
    "0027_dns_queries",
    "0028_dns_domains",
    "0029_inventory_feeds",
    "0030_job_resume",
    "0031_sealed_config",
    "0032_retention_indexes",
    "0033_logs_histogram",
    "0034_dns_scale",
    "0035_alerts_events_indexes",
];

/// The schema version this uniwrt migrates to.
pub(crate) fn latest() -> usize {
    MIGRATIONS.len()
}

/// Each migration's name and SQL, in order: the frozen list's input (`compat`, D-152).
#[cfg(test)]
pub(crate) fn sources() -> impl Iterator<Item = (&'static str, &'static str)> {
    MIGRATIONS
        .iter()
        .map(|migration| (migration.name, migration.sql))
}

/// How many pre-migration snapshots are kept per database. One is enough to recover the schema
/// before an opening migration; keeping one copy is enough to recover the previous schema, and
/// more copies of a full database waste small flash.
const SNAPSHOTS_KEPT: usize = 1;
/// The schema that sealed configuration files: snapshots taken before it (or at it, before
/// the vault opened) may still hold legacy plaintext.
pub(crate) const PLAINTEXT_SNAPSHOT_SCHEMA: u64 = 31;
/// Where pre-migration snapshots live, beside the database.
pub(crate) fn snapshot_dir(db: &Path) -> PathBuf {
    db.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
        .join("migration-snapshots")
}

fn snapshot_prefix(db: &Path) -> String {
    db.file_name().map_or_else(
        || "database".to_owned(),
        |name| name.to_string_lossy().into_owned(),
    )
}

/// A snapshot's place in time: the schema it was taken before, when, and which retry that
/// millisecond.
type Snapshot = (u64, u128, u32);

/// Marks a migration run that is still unfinished, so only its original snapshot is reused on
/// the next start: the schema the database was at when the run began and the schema it meant to
/// reach. Cleared once the run succeeds; a later upgrade always takes a fresh snapshot.
#[derive(serde::Deserialize, serde::Serialize)]
struct PendingMigration {
    from: u64,
    target: u64,
}

fn pending_path(db: &Path) -> PathBuf {
    snapshot_dir(db).join(format!("{}.pending", snapshot_prefix(db)))
}

fn read_pending(db: &Path) -> Option<PendingMigration> {
    let bytes = fs::read(pending_path(db)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn write_pending(db: &Path, pending: &PendingMigration) -> Result<()> {
    let dir = snapshot_dir(db);
    let path = pending_path(db);
    let temp = dir.join(format!("{}.pending.tmp", snapshot_prefix(db)));
    let json = serde_json::to_vec(pending).map_err(|source| Error::Encode {
        what: "the pending migration marker",
        source,
    })?;
    let write = (|| -> io::Result<()> {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&dir)?;
        let _ = fs::remove_file(&temp);
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temp)?;
        file.write_all(&json)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp, &path)?;
        fs::File::open(&dir)?.sync_all()
    })();
    if let Err(source) = write {
        let _ = fs::remove_file(&temp);
        return Err(Error::Io {
            what: format!("the pending migration marker {}", path.display()),
            source,
        });
    }
    Ok(())
}

fn clear_pending(db: &Path) {
    let path = pending_path(db);
    match fs::remove_file(&path) {
        Ok(()) => {
            if let Some(dir) = path.parent()
                && let Err(err) = fs::File::open(dir).and_then(|dir| dir.sync_all())
            {
                tracing::warn!(%err, path = %dir.display(), "cannot sync the migration snapshot directory");
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => {
            tracing::warn!(%err, path = %path.display(), "cannot remove the pending migration marker");
        }
    }
}

fn parse_snapshot(path: &Path, prefix: &str) -> Option<Snapshot> {
    let name = path.file_name()?.to_str()?;
    let rest = name.strip_prefix(prefix)?;
    let rest = rest
        .strip_suffix(".db")
        .or_else(|| rest.strip_suffix(".DB"))?;
    let (from, rest) = rest.split_once('.')?;
    let from: u64 = from.parse().ok()?;
    let (now, attempt) = match rest.split_once('-') {
        Some((now, attempt)) => (now.parse::<u128>().ok()?, attempt.parse::<u32>().ok()?),
        None => (rest.parse::<u128>().ok()?, 0),
    };
    Some((from, now, attempt))
}

/// The newest pre-migration snapshot of `db`, if one was kept.
pub(crate) fn latest_snapshot(db: &Path) -> Option<PathBuf> {
    let prefix = format!("{}.v", snapshot_prefix(db));
    let dir = snapshot_dir(db);
    fs::read_dir(&dir)
        .ok()?
        .filter_map(|entry| {
            let path = entry.ok()?.path();
            let key = parse_snapshot(&path, &prefix)?;
            path.is_file().then_some((key, path))
        })
        .max_by_key(|(key, _)| *key)
        .map(|(_, path)| path)
}

/// Deletes pre-migration snapshots taken from schemas before `before_schema`.
pub(crate) fn remove_snapshots_before(db: &Path, before_schema: u64) -> io::Result<usize> {
    let dir = snapshot_dir(db);
    let prefix = format!("{}.v", snapshot_prefix(db));
    let mut removed = 0;
    for entry in fs::read_dir(&dir).into_iter().flatten().flatten() {
        let path = entry.path();
        let Some((from, _, _)) = parse_snapshot(&path, &prefix) else {
            continue;
        };
        if from < before_schema && path.is_file() {
            match fs::remove_file(&path) {
                Ok(()) => removed += 1,
                Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                Err(err) => return Err(err),
            }
        }
    }
    Ok(removed)
}

/// Deletes pre-migration snapshots that may hold legacy plaintext: those taken from schema 0031
/// or earlier (a schema-0031 snapshot is taken before 0032, and its rows may still be plain
/// until the vault opens).
#[cfg(test)]
pub(crate) fn remove_plaintext_snapshots(db: &Path) -> io::Result<usize> {
    remove_snapshots_before(db, PLAINTEXT_SNAPSHOT_SCHEMA + 1)
}

/// Whether any pre-migration snapshot was taken from schema 0031 or earlier and may therefore
/// hold legacy plaintext.
pub(crate) fn has_plaintext_snapshots(db: &Path) -> bool {
    let dir = snapshot_dir(db);
    let prefix = format!("{}.v", snapshot_prefix(db));
    fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .flatten()
        .any(|entry| {
            let path = entry.path();
            parse_snapshot(&path, &prefix)
                .is_some_and(|(from, _, _)| from <= PLAINTEXT_SNAPSHOT_SCHEMA)
                && path.is_file()
        })
}

/// The snapshot directory to name in errors about a database.
pub(crate) fn snapshot_location(db: &Path) -> PathBuf {
    latest_snapshot(db).unwrap_or_else(|| snapshot_dir(db))
}

/// Takes a private snapshot of the database before migrating it, and keeps the newest
/// [`SNAPSHOTS_KEPT`].
fn snapshot_before_migration(conn: &Connection, db: &Path, from: usize) -> Result<Option<PathBuf>> {
    if from == 0 {
        return Ok(None);
    }
    let dir = snapshot_dir(db);
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)
        .map_err(|source| Error::Io {
            what: format!("the pre-migration snapshot directory {}", dir.display()),
            source,
        })?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis());
    let prefix = snapshot_prefix(db);
    let mut path = dir.join(format!("{prefix}.v{from}.{now}.db"));
    let mut attempt = 0u32;
    while path.exists() {
        attempt += 1;
        path = dir.join(format!("{prefix}.v{from}.{now}-{attempt}.db"));
    }
    let temp = dir.join(format!(".{prefix}.v{from}.{now}-{attempt}.part"));
    let _ = fs::remove_file(&temp);
    let utf8 = temp.to_str().ok_or_else(|| Error::Io {
        what: format!("the pre-migration snapshot {}", temp.display()),
        source: io::Error::new(io::ErrorKind::InvalidInput, "the path is not UTF-8"),
    })?;
    if let Err(source) = conn.execute("VACUUM INTO ?1", [utf8]) {
        let _ = fs::remove_file(&temp);
        return Err(Error::Snapshot { path, source });
    }
    let _ = fs::set_permissions(&temp, fs::Permissions::from_mode(0o600));
    let published = fs::File::open(&temp)
        .and_then(|file| file.sync_all())
        .and_then(|()| fs::rename(&temp, &path));
    if let Err(source) = published {
        let _ = fs::remove_file(&temp);
        return Err(Error::Io {
            what: format!("the pre-migration snapshot {}", path.display()),
            source,
        });
    }
    let _ = fs::File::open(&dir).and_then(|file| file.sync_all());
    prune_snapshots(db);
    info!(path = %path.display(), "saved a pre-migration database snapshot");
    Ok(Some(path))
}

fn prune_snapshots(db: &Path) {
    let prefix = format!("{}.v", snapshot_prefix(db));
    let dir = snapshot_dir(db);
    let mut snapshots: Vec<(Snapshot, PathBuf)> = fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            let key = parse_snapshot(&path, &prefix)?;
            path.is_file().then_some((key, path))
        })
        .collect();
    snapshots.sort_by_key(|(key, _)| *key);
    let remove = snapshots.len().saturating_sub(SNAPSHOTS_KEPT);
    for (_, path) in snapshots.into_iter().take(remove) {
        if let Err(err) = fs::remove_file(&path) {
            tracing::warn!(%err, path = %path.display(), "cannot delete an old pre-migration snapshot");
        }
    }
}

/// Applies the migrations the database lacks, each in its own transaction.
#[cfg(test)]
pub(crate) fn run(conn: &mut Connection) -> Result<()> {
    run_to(conn, MIGRATIONS.len())
}

/// The schema a still-unfinished migration run snapshotted, when the newest snapshot is that
/// run's rollback point and the database has not yet reached the run's target.
fn resumable_snapshot(db: &Path, applied: usize) -> Option<u64> {
    let pending = read_pending(db)?;
    let applied = u64::try_from(applied).ok()?;
    if applied < pending.from || applied >= pending.target {
        return None;
    }
    let prefix = format!("{}.v", snapshot_prefix(db));
    let latest = parse_snapshot(&latest_snapshot(db)?, &prefix)?;
    (latest.0 == pending.from).then_some(pending.from)
}

/// Applies pending migrations when a database is opened: checks the schema version first and
/// snapshots the database before changing it, keeping the newest [`SNAPSHOTS_KEPT`]. A failed
/// run that stopped part-way keeps its original snapshot across restarts; a run that finished
/// takes a fresh snapshot before any later upgrade.
pub(crate) fn run_on_open(conn: &mut Connection, db: &Path) -> Result<()> {
    run_on_open_to(conn, db, MIGRATIONS.len())
}

pub(crate) fn run_on_open_to(conn: &mut Connection, db: &Path, target: usize) -> Result<()> {
    let found: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    let applied = checked_version(found, Some(snapshot_location(db)))?;
    if applied >= target {
        clear_pending(db);
        return Ok(());
    }
    let pending = if let Some(from) = resumable_snapshot(db, applied) {
        let pending = PendingMigration {
            from,
            target: u64::try_from(target).unwrap_or(u64::MAX),
        };
        write_pending(db, &pending)?;
        Some(pending)
    } else if snapshot_before_migration(conn, db, applied)?.is_some() {
        let pending = PendingMigration {
            from: u64::try_from(applied).unwrap_or(u64::MAX),
            target: u64::try_from(target).unwrap_or(u64::MAX),
        };
        write_pending(db, &pending)?;
        Some(pending)
    } else {
        // A fresh database (schema 0) has nothing to roll back to.
        clear_pending(db);
        None
    };
    apply_from(conn, applied, target)?;
    if pending.is_some() {
        clear_pending(db);
        prune_snapshots(db);
    }
    Ok(())
}

fn checked_version(found: i64, snapshot: Option<PathBuf>) -> Result<usize> {
    usize::try_from(found)
        .ok()
        .filter(|&applied| applied <= MIGRATIONS.len())
        .ok_or(Error::TooNew {
            found,
            supported: MIGRATIONS.len(),
            snapshot,
        })
}

/// Applies the migrations up to schema `target` that the database lacks: a fixture of an older
/// schema is loaded at its own (`compat`), and restore validation builds a reference schema.
pub(crate) fn run_to(conn: &mut Connection, target: usize) -> Result<()> {
    let found: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    let applied = checked_version(found, None)?;
    apply_from(conn, applied, target)
}

fn apply_from(conn: &mut Connection, applied: usize, target: usize) -> Result<()> {
    for (version, migration) in (1_i64..).zip(MIGRATIONS).take(target).skip(applied) {
        let failed = |source| Error::Migration {
            name: migration.name,
            source,
        };
        let tx = conn.transaction().map_err(failed)?;
        tx.execute_batch(migration.sql).map_err(failed)?;
        tx.pragma_update(None, "user_version", version)
            .map_err(failed)?;
        tx.commit().map_err(failed)?;
        info!(migration = migration.name, "applied a database migration");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use rusqlite::Connection;

    use super::{MIGRATIONS, run};
    use crate::Error;

    fn version(conn: &Connection) -> i64 {
        conn.query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap()
    }

    #[test]
    fn names_are_numbered_in_order() {
        for (index, migration) in MIGRATIONS.iter().enumerate() {
            let prefix = format!("{:04}_", index + 1);
            assert!(migration.name.starts_with(&prefix), "{}", migration.name);
        }
    }

    #[test]
    fn a_fresh_database_reaches_the_latest_version_and_reruns_are_no_ops() {
        let mut conn = Connection::open_in_memory().unwrap();
        run(&mut conn).unwrap();
        assert_eq!(version(&conn), i64::try_from(MIGRATIONS.len()).unwrap());
        run(&mut conn).unwrap();
        assert_eq!(version(&conn), i64::try_from(MIGRATIONS.len()).unwrap());
    }

    #[test]
    fn a_database_from_a_newer_uniwrt_is_refused() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.pragma_update(None, "user_version", 999).unwrap();
        let err = run(&mut conn).unwrap_err();
        assert!(
            matches!(
                err,
                Error::TooNew { found: 999, supported, snapshot: None }
                    if supported == MIGRATIONS.len()
            ),
            "{err:?}"
        );
    }

    #[test]
    fn a_failed_migration_leaves_the_version_unchanged() {
        let mut conn = Connection::open_in_memory().unwrap();
        // The first migration creates `nodes`; an existing one makes it fail.
        conn.execute_batch("CREATE TABLE nodes (id INTEGER)")
            .unwrap();
        let err = run(&mut conn).unwrap_err();
        assert!(
            matches!(
                err,
                Error::Migration {
                    name: "0001_nodes",
                    ..
                }
            ),
            "{err:?}"
        );
        assert_eq!(version(&conn), 0);
    }

    #[test]
    fn a_failed_migration_run_keeps_its_first_snapshot_across_restarts() {
        use std::fs;

        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("uniwrt.db");
        let mut conn = Connection::open(&db).unwrap();
        super::run_to(&mut conn, 30).unwrap();
        // Make 0032 fail after 0031 committed: the schema is left at 31.
        conn.execute_batch("CREATE INDEX audit_at ON audit (id)")
            .unwrap();
        drop(conn);

        let err = {
            let mut conn = Connection::open(&db).unwrap();
            super::run_on_open(&mut conn, &db).unwrap_err()
        };
        assert!(
            matches!(
                err,
                Error::Migration {
                    name: "0032_retention_indexes",
                    ..
                }
            ),
            "{err:?}"
        );
        let snaps = super::snapshot_dir(&db);
        let names = |dir: &std::path::Path| -> Vec<String> {
            let mut names: Vec<_> = fs::read_dir(dir)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .filter(|name| {
                    std::path::Path::new(name)
                        .extension()
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("db"))
                })
                .collect();
            names.sort();
            names
        };
        let first = names(&snaps);
        assert_eq!(first.len(), 1, "{first:?}");
        assert!(first[0].starts_with("uniwrt.db.v30."), "{first:?}");
        assert!(
            snaps.join("uniwrt.db.pending").is_file(),
            "the unfinished run keeps its pending marker"
        );

        // A second start at schema 31 must not replace the v30 snapshot with a v31 one.
        let err = {
            let mut conn = Connection::open(&db).unwrap();
            super::run_on_open(&mut conn, &db).unwrap_err()
        };
        assert!(
            matches!(
                err,
                Error::Migration {
                    name: "0032_retention_indexes",
                    ..
                }
            ),
            "{err:?}"
        );
        assert_eq!(names(&snaps), first);

        // Once the conflict is gone, the run completes and the original snapshot remains.
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch("DROP INDEX audit_at").unwrap();
        let mut conn = conn;
        super::run_on_open(&mut conn, &db).unwrap();
        assert_eq!(names(&snaps), first);
        assert!(!snaps.join("uniwrt.db.pending").exists());
    }

    #[test]
    fn a_later_upgrade_takes_a_fresh_snapshot_after_a_completed_run() {
        use std::fs;

        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("uniwrt.db");
        let mut conn = Connection::open(&db).unwrap();
        super::run_to(&mut conn, 30).unwrap();
        // The first upgrade completes at schema 34, keeping the schema-30 snapshot.
        super::run_on_open_to(&mut conn, &db, 34).unwrap();
        let snaps = super::snapshot_dir(&db);
        let snapshots = |dir: &std::path::Path| -> Vec<String> {
            let mut names: Vec<_> = fs::read_dir(dir)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .filter(|name| {
                    std::path::Path::new(name)
                        .extension()
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("db"))
                })
                .collect();
            names.sort();
            names
        };
        assert_eq!(snapshots(&snaps).len(), 1);
        assert!(snapshots(&snaps)[0].starts_with("uniwrt.db.v30."));
        assert!(!snaps.join("uniwrt.db.pending").exists());

        // A later release adds migration 35: the completed run's snapshot is stale, so a fresh
        // pre-migration snapshot of the schema-34 database is taken.
        super::run_on_open(&mut conn, &db).unwrap();
        assert_eq!(
            version(&conn),
            i64::try_from(super::MIGRATIONS.len()).unwrap()
        );
        let fresh = snapshots(&snaps);
        assert_eq!(fresh.len(), 1, "{fresh:?}");
        assert!(fresh[0].starts_with("uniwrt.db.v34."), "{fresh:?}");
        assert!(!snaps.join("uniwrt.db.pending").exists());
    }

    #[test]
    fn old_snapshots_are_pruned_to_one() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("uniwrt.db");
        let snaps = super::snapshot_dir(&db);
        std::fs::create_dir_all(&snaps).unwrap();
        for i in 0..5 {
            std::fs::write(snaps.join(format!("uniwrt.db.v30.{i}.db")), "x").unwrap();
        }
        super::prune_snapshots(&db);
        let left: Vec<_> = std::fs::read_dir(&snaps)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(left, ["uniwrt.db.v30.4.db"]);
    }

    #[test]
    fn snapshot_ordering_is_numeric_and_counts_retries() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("uniwrt.db");
        let snaps = super::snapshot_dir(&db);
        std::fs::create_dir_all(&snaps).unwrap();
        for name in [
            "uniwrt.db.v9.999.db",
            "uniwrt.db.v30.99.db",
            "uniwrt.db.v31.50.db",
            "uniwrt.db.v33.100.db",
            "uniwrt.db.v33.100-2.db",
            "uniwrt.db.v33.100-10.db",
        ] {
            std::fs::write(snaps.join(name), "x").unwrap();
        }
        assert_eq!(
            super::latest_snapshot(&db).unwrap().file_name().unwrap(),
            "uniwrt.db.v33.100-10.db"
        );
        // Schema-31 snapshots too may hold legacy plaintext; newer ones survive.
        assert_eq!(super::remove_plaintext_snapshots(&db).unwrap(), 3);
        assert!(!snaps.join("uniwrt.db.v9.999.db").exists());
        assert!(!snaps.join("uniwrt.db.v30.99.db").exists());
        assert!(!snaps.join("uniwrt.db.v31.50.db").exists());
        assert!(snaps.join("uniwrt.db.v33.100.db").exists());
        super::prune_snapshots(&db);
        let left: Vec<_> = std::fs::read_dir(&snaps)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(left, ["uniwrt.db.v33.100-10.db"]);
    }
}
