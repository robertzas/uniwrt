//! Opening connections: the private database file, the writer's pragmas and migrations, readers.

use std::{
    fs::{self, OpenOptions},
    io,
    os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _, PermissionsExt as _},
    path::{Path, PathBuf},
    time::Duration,
};

use rusqlite::{Connection, OpenFlags, config::DbConfig};

use crate::{Error, Result, migrate};

/// How long a connection waits for a lock: only checkpoints and external tools ever hold one.
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);
/// Prepared statements cached per connection (rusqlite's default is 16): the repositories use
/// many distinct SQL shapes, and re-preparing them on every operation costs more than the
/// small memory.
const STATEMENT_CACHE: usize = 256;
/// SQLite's private temporary directory beside the database, used for sorts, indexes and
/// `VACUUM`; the scratch image has no writable `/tmp`.
const TEMP_DIR: &str = "sqlite-tmp";

/// Opens the one write connection: creates the file if needed, checks it, enables WAL and
/// migrates (snapshotting before pending migrations).
pub(crate) fn open_writer(path: &Path) -> Result<Connection> {
    create_private(path).map_err(|source| Error::Create {
        path: path.to_owned(),
        source,
    })?;
    let open_error = |source| Error::Open {
        path: path.to_owned(),
        source,
    };
    let temp_dir = prepare_temp_dir(path)?;
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let mut conn = Connection::open_with_flags(path, flags).map_err(open_error)?;
    harden(&conn, path)?;
    conn.set_prepared_statement_cache_capacity(STATEMENT_CACHE);
    conn.busy_timeout(BUSY_TIMEOUT).map_err(open_error)?;
    set_temp_dir(&conn, path, &temp_dir)?;
    integrity_check(&conn, path)?;
    let mode: String = conn
        .pragma_update_and_check(None, "journal_mode", "wal", |row| row.get(0))
        .map_err(open_error)?;
    if !mode.eq_ignore_ascii_case("wal") {
        return Err(Error::NoWal {
            path: path.to_owned(),
            mode,
        });
    }
    conn.pragma_update(None, "synchronous", "NORMAL")
        .and_then(|()| conn.pragma_update(None, "foreign_keys", true))
        .map_err(open_error)?;
    migrate::run_on_open(&mut conn, path)?;
    // Recommended for long-lived connections; cheap when there is nothing to analyze.
    conn.execute_batch("PRAGMA optimize = 0x10002")
        .map_err(open_error)?;
    Ok(conn)
}

/// Enables SQLite's defensive mode and disables trusted schema support on a connection, so an
/// untrusted database (such as an uploaded restore) cannot use schema objects to invoke SQL
/// functions or rewrite its schema; extension loading is not compiled in. Set before the schema
/// is read.
fn harden(conn: &Connection, path: &Path) -> Result<()> {
    let open_error = |source| Error::Open {
        path: path.to_owned(),
        source,
    };
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_DEFENSIVE, true)
        .map_err(open_error)?;
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_TRUSTED_SCHEMA, false)
        .map_err(open_error)?;
    conn.pragma_update(None, "trusted_schema", false)
        .map_err(open_error)?;
    Ok(())
}

/// Checks a staged restore's database before opening it through the store: its schema version
/// must match its manifest, and its schema objects must match a fresh database migrated from the
/// embedded migrations, so attacker-added triggers, views, virtual tables or altered objects are
/// refused cleanly.
pub(crate) fn validate_restore_database(path: &Path, schema: i64) -> Result<()> {
    let schema = usize::try_from(schema)
        .ok()
        .filter(|&schema| schema <= migrate::latest())
        .ok_or_else(|| {
            Error::NotBackup("its database schema is not one this uniwrt knows".to_owned())
        })?;
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let open_error = |source| Error::Open {
        path: path.to_owned(),
        source,
    };
    let conn = Connection::open_with_flags(path, flags).map_err(open_error)?;
    harden(&conn, path)?;
    let found: i64 = conn
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .map_err(open_error)?;
    if found != i64::try_from(schema).unwrap_or(-1) {
        return Err(Error::NotBackup(format!(
            "its database schema is version {found}, but its manifest says {schema}"
        )));
    }
    let actual = schema_objects(&conn, path)?;
    let mut reference = Connection::open_in_memory().map_err(open_error)?;
    migrate::run_to(&mut reference, schema)?;
    let expected = schema_objects(&reference, path)?;
    if actual != expected {
        return Err(Error::NotBackup(
            "its database schema has objects or definitions this uniwrt did not create".to_owned(),
        ));
    }
    Ok(())
}

/// The database's schema objects, as `(type, name, table, sql)`; SQLite's own FTS shadow tables
/// keep only their identity since their generated SQL can differ between SQLite versions.
fn schema_objects(conn: &Connection, path: &Path) -> Result<Vec<(String, String, String, String)>> {
    let sql_error = |source| Error::Open {
        path: path.to_owned(),
        source,
    };
    let mut statement = conn
        .prepare(
            "SELECT type, name, tbl_name, COALESCE(sql, '') FROM sqlite_master ORDER BY type, name",
        )
        .map_err(sql_error)?;
    let rows = statement
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
            ))
        })
        .map_err(sql_error)?;
    let mut objects = Vec::new();
    for row in rows {
        let row = row.map_err(sql_error)?;
        if !row.1.starts_with("sqlite_stat") {
            objects.push(row);
        }
    }
    let virtual_tables: Vec<String> = objects
        .iter()
        .filter(|(_, _, _, sql)| sql.trim_start().starts_with("CREATE VIRTUAL TABLE"))
        .map(|(_, name, _, _)| format!("{name}_"))
        .collect();
    for (_, name, _, sql) in &mut objects {
        if virtual_tables.iter().any(|prefix| name.starts_with(prefix)) {
            sql.clear();
        }
    }
    Ok(objects)
}

/// `PRAGMA quick_check` (or `integrity_check` when `UNIWRT_DB_CHECK=full`) on startup, so a
/// damaged database fails with restore guidance instead of surfacing later as a puzzling write
/// error. `UNIWRT_DB_CHECK=off` skips it for a large database whose startup check costs too much.
fn integrity_check(conn: &Connection, path: &Path) -> Result<()> {
    let pragma = match std::env::var("UNIWRT_DB_CHECK").as_deref() {
        Ok("off" | "none" | "0") => return Ok(()),
        Ok("full") => "PRAGMA integrity_check",
        Ok("quick" | "") | Err(_) => "PRAGMA quick_check",
        Ok(other) => {
            tracing::warn!(value = other, "unknown UNIWRT_DB_CHECK; using quick_check");
            "PRAGMA quick_check"
        }
    };
    let corrupt = |detail: String| Error::Corrupt {
        path: path.to_owned(),
        detail,
        snapshot: Some(migrate::snapshot_location(path)),
    };
    let failed = |err: rusqlite::Error| check_failure(path, err);
    let mut statement = conn.prepare(pragma).map_err(failed)?;
    let rows = statement
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(failed)?;
    let mut problems = Vec::new();
    for row in rows {
        match row {
            Ok(text) if text == "ok" => {}
            Ok(text) => problems.push(text),
            Err(err) => return Err(failed(err)),
        }
    }
    if problems.is_empty() {
        Ok(())
    } else {
        Err(corrupt(problems.join("; ")))
    }
}

/// Only a genuine corrupt/not-a-database answer is corruption; a busy, permission or other
/// SQLite failure keeps its own error instead of sending the operator to restore a snapshot.
fn check_failure(path: &Path, err: rusqlite::Error) -> Error {
    match &err {
        rusqlite::Error::SqliteFailure(code, _)
            if matches!(
                code.code,
                rusqlite::ErrorCode::DatabaseCorrupt | rusqlite::ErrorCode::NotADatabase
            ) =>
        {
            Error::Corrupt {
                path: path.to_owned(),
                detail: err.to_string(),
                snapshot: Some(migrate::snapshot_location(path)),
            }
        }
        _ => Error::Open {
            path: path.to_owned(),
            source: err,
        },
    }
}

/// Opens a read-only connection to a database that `open_writer` has prepared.
pub(crate) fn open_reader(path: &Path) -> Result<Connection> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let open_error = |source| Error::Open {
        path: path.to_owned(),
        source,
    };
    let temp_dir = prepare_temp_dir(path)?;
    let conn = Connection::open_with_flags(path, flags).map_err(open_error)?;
    harden(&conn, path)?;
    conn.set_prepared_statement_cache_capacity(STATEMENT_CACHE);
    conn.busy_timeout(BUSY_TIMEOUT).map_err(open_error)?;
    set_temp_dir(&conn, path, &temp_dir)?;
    Ok(conn)
}

/// Creates SQLite's private temporary directory beside the database, if needed. Staged restores
/// (under `<data dir>/restore/ready.part`) share the live store's `<data dir>/sqlite-tmp`:
/// `temp_store_directory` is process-global, and a directory under the staging area disappears
/// when the staged restore is renamed or swept.
fn prepare_temp_dir(path: &Path) -> Result<PathBuf> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let base = if matches!(
        parent.file_name().and_then(|name| name.to_str()),
        Some("ready" | "ready.part" | "replaced")
    ) && parent
        .parent()
        .and_then(|restore| restore.file_name().and_then(|name| name.to_str()))
        == Some("restore")
    {
        parent
            .parent()
            .and_then(std::path::Path::parent)
            .unwrap_or(parent)
    } else {
        parent
    };
    let dir = base.join(TEMP_DIR);
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)
        .map_err(|source| Error::Io {
            what: format!("SQLite's temporary directory {}", dir.display()),
            source,
        })?;
    let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
    Ok(dir)
}

/// Points SQLite's temporary files at the database's private directory, never `/tmp` (which
/// the scratch image does not have writable).
fn set_temp_dir(conn: &Connection, path: &Path, dir: &Path) -> Result<()> {
    let open_error = |source| Error::Open {
        path: path.to_owned(),
        source,
    };
    let dir = dir
        .to_str()
        .ok_or_else(|| open_error(rusqlite::Error::InvalidPath(dir.to_path_buf())))?;
    conn.pragma_update(None, "temp_store_directory", dir)
        .map_err(open_error)
}

/// Creates the database file with mode 0600 unless it exists; SQLite creates its WAL and
/// shared-memory files with the same mode.
fn create_private(path: &Path) -> io::Result<()> {
    match OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
    {
        Err(err) if err.kind() != io::ErrorKind::AlreadyExists => Err(err),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use std::{fs, os::unix::fs::PermissionsExt as _};

    use rusqlite::Connection;

    use super::{check_failure, open_reader, open_writer};
    use crate::{Error, migrate};

    #[test]
    fn sqlite_temp_files_stay_in_a_private_directory_beside_the_database() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("uniwrt.db");
        for conn in [open_writer(&path).unwrap(), {
            drop(open_writer(&path).unwrap());
            open_reader(&path).unwrap()
        }] {
            let temp: String = conn
                .query_row("PRAGMA temp_store_directory", [], |row| row.get(0))
                .unwrap();
            assert_eq!(
                fs::canonicalize(&temp).unwrap(),
                fs::canonicalize(dir.path().join("sqlite-tmp")).unwrap()
            );
            let mode = fs::metadata(&temp).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o700);
        }
    }

    #[test]
    fn opening_an_older_database_snapshots_it_before_migrating() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("uniwrt.db");
        let mut conn = Connection::open(&path).unwrap();
        migrate::run_to(&mut conn, 30).unwrap();
        drop(conn);
        let conn = open_writer(&path).unwrap();
        let version: i64 = conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap();
        assert_eq!(usize::try_from(version).unwrap(), migrate::latest());
        drop(conn);

        let dir = dir.path().join("migration-snapshots");
        let files: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        assert_eq!(files.len(), 1, "{files:?}");
        let mode = fs::metadata(&files[0]).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let snapshot = Connection::open(&files[0]).unwrap();
        let version: i64 = snapshot
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap();
        assert_eq!(version, 30);
    }

    #[test]
    fn connections_enable_defensive_sqlite_settings() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("uniwrt.db");
        let writer = open_writer(&path).unwrap();
        let trusted: i64 = writer
            .query_row("PRAGMA trusted_schema", [], |row| row.get(0))
            .unwrap();
        assert_eq!(trusted, 0);
        assert!(
            writer
                .db_config(rusqlite::config::DbConfig::SQLITE_DBCONFIG_DEFENSIVE)
                .unwrap()
        );
        drop(writer);
        let reader = open_reader(&path).unwrap();
        let trusted: i64 = reader
            .query_row("PRAGMA trusted_schema", [], |row| row.get(0))
            .unwrap();
        assert_eq!(trusted, 0);
        assert!(
            reader
                .db_config(rusqlite::config::DbConfig::SQLITE_DBCONFIG_DEFENSIVE)
                .unwrap()
        );
    }

    #[test]
    fn a_corrupt_database_fails_the_startup_check_with_restore_guidance() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("uniwrt.db");
        fs::write(&path, vec![b'x'; 4096]).unwrap();
        let err = open_writer(&path).unwrap_err();
        let message = err.to_string();
        assert!(matches!(err, Error::Corrupt { .. }), "{err:?}");
        assert!(message.contains("integrity check"), "{message}");
        assert!(message.contains("migration-snapshots"), "{message}");
    }

    #[test]
    fn only_corruption_is_classified_as_corrupt() {
        let path = std::path::Path::new("/tmp/x.db");
        let corrupt = rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CORRUPT),
            None,
        );
        let notadb = rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_NOTADB),
            None,
        );
        let busy = rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY),
            None,
        );
        assert!(matches!(
            check_failure(path, corrupt),
            Error::Corrupt { .. }
        ));
        assert!(matches!(check_failure(path, notadb), Error::Corrupt { .. }));
        assert!(matches!(check_failure(path, busy), Error::Open { .. }));
    }

    #[test]
    fn a_newer_schema_names_the_snapshot_location() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("uniwrt.db");
        let mut conn = Connection::open(&path).unwrap();
        migrate::run_to(&mut conn, 30).unwrap();
        conn.pragma_update(None, "user_version", 999).unwrap();
        drop(conn);
        let err = open_writer(&path).unwrap_err();
        let message = err.to_string();
        assert!(
            matches!(
                err,
                Error::TooNew {
                    found: 999,
                    snapshot: Some(_),
                    ..
                }
            ),
            "{err:?}"
        );
        assert!(message.contains("migration-snapshots"), "{message}");
    }
}
