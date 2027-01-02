//! Controller backups (features/lifecycle.md, Backups; D-126, D-129): [`ControllerBackups`]
//! takes one as an age-encrypted gzip tarball of [`BackupManifest::NAME`], `master.key` and
//! `uniwrt.db` (an online `VACUUM INTO` snapshot, read on the read pool so writes go on), named
//! `uniwrt-backup-<UTC time>.tar.gz.age`, into the backup directory and then the extra one,
//! keeping the newest [`KEEP`] in each. The entries' names are a data directory's, so
//! `age -d FILE | tar xz` in one restores it by hand. [`Staging`] unpacks one for a restore.
//!
//! Files appear whole: each is written as `.part` and renamed. The plaintext snapshot lives only
//! in the (local) backup directory, mode 0600, until it is encrypted.

mod stage;
mod tar;
#[cfg(test)]
mod tests;

use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write as _},
    os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use flate2::{Compression, write::GzEncoder};
use tokio::task;
use tracing::warn;
use uniwrt_core::Timestamp;
use uniwrt_model::controller_backup::{
    BackupManifest, BackupOutcome, ControllerBackup, KEEP, PASSPHRASE_SECRET,
};
use zeroize::Zeroizing;

pub use stage::{
    ESTIMATE_ALLOWANCE, ESTIMATE_RATIO, HostKeySource, Staged, Staging, UNPACK_ALLOWANCE,
    UNPACK_RATIO, Uploading, unpack, unpacked_bound, unpacked_estimate,
};

use crate::{
    Error, MasterKey, Result, SettingsRepo as _, Store, Vault, VaultRepo as _,
    age::{Encryptor, LOG_N},
};

const PREFIX: &str = "uniwrt-backup-";
const SUFFIX: &str = ".tar.gz.age";
/// Left free on a filesystem after a controller backup or a restore preflight.
pub const RESERVE_BYTES: u64 = 16 << 20;
/// The tarball's entries besides the manifest.
pub const DATABASE: &str = "uniwrt.db";
pub const MASTER_KEY: &str = "master.key";

/// The backup directories; one backup at a time. Clones share them.
#[derive(Debug, Clone)]
pub struct ControllerBackups {
    dir: PathBuf,
    extra: Option<PathBuf>,
    /// How many holders of the current backup are still running (the async caller and any
    /// blocking task it started); zero when idle.
    busy: Arc<AtomicUsize>,
    log_n: u8,
}

/// Keeps the backups busy while any blocking task still runs, even if its async caller was
/// cancelled or stopped. Clones count separately, so dropping the caller's guard early does not
/// release the backup while a blocking clone continues.
struct BusyGuard(Arc<AtomicUsize>);

impl Clone for BusyGuard {
    fn clone(&self) -> Self {
        self.0.fetch_add(1, Ordering::AcqRel);
        Self(Arc::clone(&self.0))
    }
}

impl Drop for BusyGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// A backup taken, and why its copy to the extra directory failed, if it did.
#[derive(Debug)]
pub struct Taken {
    pub backup: ControllerBackup,
    pub copy_error: Option<String>,
}

impl ControllerBackups {
    /// Backups in `dir` (local: the snapshot passes through it) and copied to `extra`.
    pub fn new(dir: PathBuf, extra: Option<PathBuf>) -> Self {
        Self {
            dir,
            extra,
            busy: Arc::default(),
            log_n: LOG_N,
        }
    }

    /// The same with scrypt's work factor `log_n` instead of age's 18: cheap ones for tests.
    #[must_use]
    pub fn with_work_factor(mut self, log_n: u8) -> Self {
        self.log_n = log_n;
        self
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn extra(&self) -> Option<&Path> {
        self.extra.as_deref()
    }

    /// Whether a backup is being taken.
    pub fn running(&self) -> bool {
        self.busy.load(Ordering::Acquire) > 0
    }

    fn try_busy(&self) -> Option<BusyGuard> {
        self.busy
            .compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| BusyGuard(Arc::clone(&self.busy)))
    }

    /// Deletes leftovers of an interrupted backup (stale snapshots and partial files) from both
    /// backup directories; does nothing while a backup is running.
    pub fn clean_leftovers(&self) {
        if self.running() {
            return;
        }
        remove_leftovers(&self.dir);
        if let Some(extra) = &self.extra {
            remove_leftovers(extra);
        }
    }

    /// Takes a backup of `store` and `key` under `passphrase`; `version` is uniwrt's. Fails with
    /// [`Error::Conflict`] while another is taken.
    pub async fn take(
        &self,
        store: &Store,
        key: &MasterKey,
        passphrase: &[u8],
        version: &str,
    ) -> Result<Taken> {
        let busy = self.try_busy().ok_or(Error::Conflict {
            what: "controller backup",
            key: "now".to_owned(),
        })?;
        let now = store.now();
        let name = unique_file_name(&self.dir, self.extra.as_deref(), now);
        let dir = self.dir.clone();
        let extra = self.extra.clone();
        let snapshot = dir.join(format!(".snapshot-{}.db", now.as_unix_ms()));
        task::spawn_blocking({
            let (dir, snapshot, busy) = (dir.clone(), snapshot.clone(), busy.clone());
            move || -> Result<()> {
                let _busy = busy;
                fs::DirBuilder::new()
                    .recursive(true)
                    .mode(0o700)
                    .create(&dir)
                    .map_err(io_err(&dir))?;
                remove_leftovers(&dir);
                if let Some(extra) = &extra {
                    remove_leftovers(extra);
                }
                // VACUUM INTO takes an empty file as it is, so the snapshot is private from the start.
                private_file(&snapshot).map_err(io_err(&snapshot))?;
                Ok(())
            }
        })
        .await
        .map_err(|_| Error::Aborted)??;
        let result = async {
            store
                .snapshot_into_holding(snapshot.clone(), busy.clone())
                .await?;
            let manifest = BackupManifest {
                format: BackupManifest::FORMAT,
                version: version.to_owned(),
                schema: i64::try_from(crate::migrate::latest()).unwrap_or(i64::MAX),
                taken_at: now,
                unpacked_bytes: None,
            };
            let key_text = key.to_text();
            let passphrase = Zeroizing::new(passphrase.to_vec());
            let (target, snapshot, log_n, busy) =
                (dir.join(&name), snapshot.clone(), self.log_n, busy.clone());
            task::spawn_blocking(move || {
                let _busy = busy;
                let written =
                    write_backup(&target, &snapshot, &manifest, &key_text, &passphrase, log_n);
                let _ = fs::remove_file(&snapshot);
                written
            })
            .await
            .map_err(|_| Error::Aborted)?
        }
        .await;
        if result.is_err() {
            let _ = fs::remove_file(&snapshot);
        }
        let size_bytes = result?;
        let copy_error = match &self.extra {
            Some(extra) => {
                let shown = extra.display().to_string();
                let (from, extra, name, busy) =
                    (dir.join(&name), extra.clone(), name.clone(), busy.clone());
                task::spawn_blocking(move || {
                    let _busy = busy;
                    copy_to(&from, &extra, &name)
                })
                .await
                .map_err(|_| Error::Aborted)?
                .err()
                .map(|err| format!("cannot copy it to {shown}: {}", chain(&err)))
            }
            None => None,
        };
        let dirs: Vec<PathBuf> = std::iter::once(dir).chain(self.extra.clone()).collect();
        task::spawn_blocking(move || {
            let _busy = busy;
            for dir in &dirs {
                prune(dir);
            }
        })
        .await
        .map_err(|_| Error::Aborted)?;
        Ok(Taken {
            backup: ControllerBackup {
                copied: self.extra.is_some() && copy_error.is_none(),
                name,
                taken_at: Timestamp::from_unix_secs(now.as_unix_ms().div_euclid(1_000)),
                size_bytes,
            },
            copy_error,
        })
    }

    /// Takes a backup under the passphrase the vault holds and records how it went
    /// ([`BackupOutcome`], unless another was being taken); [`Error::NotFound`] when no
    /// passphrase is set.
    pub async fn run(&self, store: &Store, vault: &Vault, version: &str) -> Result<Taken> {
        let Some(passphrase) = vault.secret(PASSPHRASE_SECRET).await? else {
            return Err(Error::NotFound {
                what: "backup passphrase",
                key: PASSPHRASE_SECRET.to_owned(),
            });
        };
        let result = self
            .take(store, vault.master_key(), &passphrase, version)
            .await;
        if matches!(result, Err(Error::Conflict { .. })) {
            return result;
        }
        let outcome = BackupOutcome {
            at: store.now(),
            error: match &result {
                Ok(taken) => taken.copy_error.clone(),
                Err(err) => Some(chain(err)),
            },
        };
        let recorded = match serde_json::to_value(&outcome) {
            Ok(value) => store.put_setting(BackupOutcome::KEY, value).await,
            Err(source) => Err(Error::Encode {
                what: "backup outcome",
                source,
            }),
        };
        if let Err(err) = recorded {
            warn!(%err, "cannot record how the controller backup went");
        }
        result
    }

    /// The backups in the backup directory, newest first.
    pub async fn list(&self) -> Result<Vec<ControllerBackup>> {
        let (dir, extra) = (self.dir.clone(), self.extra.clone());
        task::spawn_blocking(move || {
            let mut found = backups_in(&dir);
            found.sort_by_key(|b| std::cmp::Reverse((b.1, b.2)));
            let backups: Vec<ControllerBackup> = found
                .into_iter()
                .filter_map(|(name, taken_at, _)| {
                    let size_bytes = fs::metadata(dir.join(&name)).ok()?.len();
                    let copied = extra
                        .as_ref()
                        .is_some_and(|extra| extra.join(&name).is_file());
                    Some(ControllerBackup {
                        name,
                        taken_at,
                        size_bytes,
                        copied,
                    })
                })
                .collect();
            backups
        })
        .await
        .map_err(|_| Error::Aborted)
    }

    /// The file of backup `name`, if it is one of the backup directory's (or, lost there, the
    /// extra one's).
    pub fn file(&self, name: &str) -> Option<PathBuf> {
        parse_name(name)?;
        std::iter::once(&self.dir)
            .chain(&self.extra)
            .map(|dir| dir.join(name))
            .find(|path| path.is_file())
    }
}

impl Store {
    /// Writes a consistent copy of the database to `path` (an empty file) with `VACUUM INTO`, on
    /// a read connection so that writes go on meanwhile.
    #[cfg(test)]
    pub(crate) async fn snapshot_into(&self, path: PathBuf) -> Result<()> {
        self.snapshot_into_holding(path, ()).await
    }

    /// [`Self::snapshot_into`] while keeping `hold` alive until the blocking copy finishes, so a
    /// cancelled caller cannot release a guard while SQLite still writes.
    pub(crate) async fn snapshot_into_holding<H: Send + 'static>(
        &self,
        path: PathBuf,
        hold: H,
    ) -> Result<()> {
        self.read(move |conn| {
            let _hold = hold;
            let path = path.to_str().ok_or_else(|| {
                Error::NotBackup("the backup directory's path is not UTF-8".to_owned())
            })?;
            conn.execute("VACUUM INTO ?1", [path])?;
            Ok(())
        })
        .await
    }
}

fn time_text(at: Timestamp) -> String {
    let time = Timestamp::from_unix_secs(at.as_unix_ms().div_euclid(1_000)).to_string();
    time.replace(':', "")
}

/// A name for this backup that neither backup directory holds already: two backups in the same
/// second get a numeric suffix instead of replacing each other.
fn unique_file_name(dir: &Path, extra: Option<&Path>, at: Timestamp) -> String {
    let time = time_text(at);
    let exists = |name: &str| {
        dir.join(name).exists() || extra.is_some_and(|extra| extra.join(name).exists())
    };
    let base = format!("{PREFIX}{time}{SUFFIX}");
    if !exists(&base) {
        return base;
    }
    for n in 2u32.. {
        let name = format!("{PREFIX}{time}-{n}{SUFFIX}");
        if !exists(&name) {
            return name;
        }
    }
    unreachable!("u32 has enough suffixes for one second's backups")
}

/// When the backup named `name` was taken, its time and same-second suffix.
fn parse_name(name: &str) -> Option<(Timestamp, u32)> {
    let time = name.strip_prefix(PREFIX)?.strip_suffix(SUFFIX)?;
    // 2026-11-18T020000Z, optionally -<n> when another backup was taken that second.
    let base = time.get(..18)?;
    let rest = &time[18..];
    let attempt = if rest.is_empty() {
        1
    } else {
        let digits = rest.strip_prefix('-')?;
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        digits.parse::<u32>().ok()?
    };
    if !base.is_ascii() {
        return None;
    }
    let at = Timestamp::parse_utc(&format!(
        "{}:{}:{}",
        &base[..13],
        &base[13..15],
        &base[15..]
    ))?;
    Some((at, attempt))
}

fn backups_in(dir: &Path) -> Vec<(String, Timestamp, u32)> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .filter_map(|entry| {
            let name = entry.ok()?.file_name().into_string().ok()?;
            let (at, attempt) = parse_name(&name)?;
            Some((name, at, attempt))
        })
        .collect()
}

/// Deletes all but the newest [`KEEP`] backups in `dir`.
fn prune(dir: &Path) {
    let mut backups = backups_in(dir);
    backups.sort_by_key(|b| std::cmp::Reverse((b.1, b.2)));
    for (name, _, _) in backups.into_iter().skip(KEEP) {
        if let Err(err) = fs::remove_file(dir.join(&name)) {
            warn!(%err, name, "cannot delete an old controller backup");
        }
    }
}

/// Deletes what an interrupted backup left: snapshots and partial files.
fn remove_leftovers(dir: &Path) {
    let mut removed = false;
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() {
            continue;
        }
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let leftover = (name.starts_with(".snapshot-") && name.ends_with(".db"))
            || (name.starts_with(PREFIX) && name.ends_with(".part"));
        if leftover && fs::remove_file(entry.path()).is_ok() {
            removed = true;
        }
    }
    if removed {
        let _ = sync_dir(dir);
    }
}

/// `fsync`s a directory so a rename or deletion in it is durable.
fn sync_dir(dir: &Path) -> io::Result<()> {
    File::open(dir)?.sync_all()
}

fn private_file(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

/// Creates a fresh private `.part` file beside `target`; `create_new` never opens an existing
/// path or follows a symlink, so a pre-existing file or link just moves on to the next suffix.
fn create_part(target: &Path) -> io::Result<(File, PathBuf)> {
    let base = part_path(target);
    for attempt in 0..64u32 {
        let path = if attempt == 0 {
            base.clone()
        } else {
            let mut name = target.as_os_str().to_owned();
            name.push(format!(".{attempt}.part"));
            PathBuf::from(name)
        };
        match private_file(&path) {
            Ok(file) => return Ok((file, path)),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
            Err(err) => return Err(err),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "cannot create a unique partial backup file",
    ))
}

/// Writes the backup to `target` through a unique `.part` file; returns its size.
fn write_backup(
    target: &Path,
    snapshot: &Path,
    manifest: &BackupManifest,
    key_text: &str,
    passphrase: &[u8],
    log_n: u8,
) -> Result<u64> {
    let (file, part) = create_part(target).map_err(io_err(target))?;
    let written = (|| -> Result<u64> {
        let age = Encryptor::new(file, passphrase, log_n)?;
        let mut gz = GzEncoder::new(age, Compression::default());
        let mtime = manifest.taken_at.as_unix_ms().div_euclid(1_000);
        let key = Zeroizing::new(format!("{key_text}\n"));
        let mut database = File::open(snapshot).map_err(io_err(snapshot))?;
        let len = database.metadata().map_err(io_err(snapshot))?.len();
        let manifest = BackupManifest {
            unpacked_bytes: Some(len),
            ..manifest.clone()
        };
        let manifest = serde_json::to_vec_pretty(&manifest).map_err(|source| Error::Encode {
            what: "backup manifest",
            source,
        })?;
        (|| -> io::Result<File> {
            tar::write_file(
                &mut gz,
                BackupManifest::NAME,
                manifest.len() as u64,
                mtime,
                &mut manifest.as_slice(),
            )?;
            tar::write_file(
                &mut gz,
                MASTER_KEY,
                key.len() as u64,
                mtime,
                &mut key.as_bytes(),
            )?;
            tar::write_file(&mut gz, DATABASE, len, mtime, &mut database)?;
            tar::finish(&mut gz)?;
            let file = gz.finish()?.finish()?;
            file.sync_all()?;
            Ok(file)
        })()
        .map_err(io_err(&part))?;
        drop(key);
        let size = fs::metadata(&part).map_err(io_err(&part))?.len();
        fs::rename(&part, target).map_err(io_err(target))?;
        if let Some(dir) = target.parent() {
            sync_dir(dir).map_err(io_err(target))?;
        }
        Ok(size)
    })();
    if written.is_err() {
        let _ = fs::remove_file(&part);
    }
    written
}

/// Copies `from` into `dir` as `name`, through a unique `.part` file created with `create_new`.
fn copy_to(from: &Path, dir: &Path, name: &str) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    let target = dir.join(name);
    let (mut out, part) = create_part(&target)?;
    let copied = (|| {
        io::copy(&mut File::open(from)?, &mut out)?;
        out.flush()?;
        out.sync_all()?;
        fs::rename(&part, &target)?;
        sync_dir(dir)?;
        Ok(())
    })();
    if copied.is_err() {
        let _ = fs::remove_file(&part);
    }
    copied
}

fn part_path(target: &Path) -> PathBuf {
    let mut part = target.as_os_str().to_owned();
    part.push(".part");
    PathBuf::from(part)
}

pub(super) fn io_err(path: &Path) -> impl Fn(io::Error) -> Error + '_ {
    move |source| Error::Io {
        what: path.display().to_string(),
        source,
    }
}

/// An error and its causes, for people.
fn chain(err: &dyn std::error::Error) -> String {
    let mut text = err.to_string();
    let mut source = err.source();
    while let Some(cause) = source {
        text.push_str(": ");
        text.push_str(&cause.to_string());
        source = cause.source();
    }
    text
}
