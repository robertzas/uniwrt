//! Room for the self-upgrade on the data directory's file system (M10.3c3, D-166): on a gateway
//! it is the overlay, which may have a few dozen MB free, and filling it would leave the
//! controller unable to write its database. An install needs room for the download and the new
//! binary side by side, then for the binary and the copy of the database its trial starts from,
//! with [`RESERVE`] left over; the launcher checks the copy's room again before the trial.

use std::path::Path;

use super::{package::Package, state::DATABASE_FILES};

/// Left free after an install, for the database and the logs to grow.
pub(crate) const RESERVE: u64 = 16 << 20;

/// A release's binary next to its tarball: gzip shrinks the static binaries 1.9–2.1×, so 2.5×
/// leaves a margin.
fn binary_estimate(tarball: u64) -> u64 {
    tarball.saturating_mul(5) / 2
}

/// What installing a release whose tarball has `tarball` bytes needs, with a database of
/// `database` bytes: the binary, then the tarball or the database's copy beside it, and the
/// reserve.
pub(crate) fn to_install(tarball: u64, database: u64) -> u64 {
    binary_estimate(tarball)
        .saturating_add(tarball.max(database))
        .saturating_add(RESERVE)
}

/// What the trial's copy of a database of `database` bytes needs, with the reserve.
pub(crate) fn to_copy(database: u64) -> u64 {
    database.saturating_add(RESERVE)
}

/// The bytes the database's files take in `data`.
pub(crate) fn database(data: &Path) -> u64 {
    DATABASE_FILES
        .iter()
        .filter_map(|name| std::fs::metadata(data.join(name)).ok())
        .map(|meta| meta.len())
        .sum()
}

/// Bytes free to this process in `dir`'s file system.
fn free(dir: &Path) -> std::io::Result<u64> {
    let stat = rustix::fs::statvfs(dir)?;
    Ok(stat.f_bavail.saturating_mul(stat.f_frsize))
}

/// Whether `need` bytes fit in `data`'s file system for `what`; else why not, with what to do.
pub(crate) fn check(data: &Path, need: u64, what: &str) -> Result<(), String> {
    let free = free(data)
        .map_err(|err| format!("cannot read the free space of {}: {err}", data.display()))?;
    if free >= need {
        return Ok(());
    }
    Err(short(data, free, need, what, Package::installed()))
}

fn short(data: &Path, free: u64, need: u64, what: &str, package: Option<Package>) -> String {
    let setting = if package.is_some() {
        "option data_dir in /etc/config/uniwrt; a USB disk's mount point works"
    } else {
        "--data-dir"
    };
    format!(
        "{} has {} MB free, and {what} needs about {} MB. Free some room there, or move the data \
         directory to a larger disk ({setting})",
        data.display(),
        mb(free),
        mb(need),
    )
}

fn mb(bytes: u64) -> u64 {
    bytes.div_ceil(1 << 20)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_install_needs_the_binary_the_larger_of_tarball_and_database_and_the_reserve() {
        let mib = 1 << 20;
        // A release's tarball of 18 MiB with a 5 MiB database: 45 + 18 + 16.
        assert_eq!(to_install(18 * mib, 5 * mib), 79 * mib);
        // A database larger than the tarball: its copy is the larger one.
        assert_eq!(to_install(18 * mib, 30 * mib), (45 + 30 + 16) * mib);
        assert_eq!(to_copy(5 * mib), 21 * mib);
        assert_eq!(to_install(u64::MAX, 0), u64::MAX);
    }

    #[test]
    fn the_database_is_its_files_and_free_space_is_read() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(database(dir.path()), 0);
        std::fs::write(dir.path().join("uniwrt.db"), [0; 100]).unwrap();
        std::fs::write(dir.path().join("uniwrt.db-wal"), [0; 20]).unwrap();
        std::fs::write(dir.path().join("other"), [0; 1000]).unwrap();
        assert_eq!(database(dir.path()), 120);
        assert!(check(dir.path(), 1, "this").is_ok());
        let refused = check(dir.path(), u64::MAX, "installing 1.2.3").unwrap_err();
        assert!(
            refused.contains("installing 1.2.3 needs about"),
            "{refused}"
        );
        assert!(check(&dir.path().join("missing"), 1, "this").is_err());
    }

    #[test]
    fn a_refusal_says_where_the_data_directory_is_set() {
        let data = Path::new("/opt/uniwrt");
        let packaged = short(
            data,
            40 << 20,
            79 << 20,
            "installing 1.2.3",
            Some(Package::Apk),
        );
        assert_eq!(
            packaged,
            "/opt/uniwrt has 40 MB free, and installing 1.2.3 needs about 79 MB. Free some room \
             there, or move the data directory to a larger disk (option data_dir in \
             /etc/config/uniwrt; a USB disk's mount point works)"
        );
        assert!(short(data, 1, 2, "x", None).ends_with("(--data-dir)"));
    }
}
