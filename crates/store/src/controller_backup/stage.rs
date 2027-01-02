//! Restoring a controller backup (D-129): [`unpack`] checks one whole and writes its database
//! (with the backup's master key in memory) into a directory; [`Staging`] keeps an uploaded file
//! and the restore it unpacks in `<data dir>/restore` until the next start puts it in place
//! ([`Staging::ready`]), sealing the backup's key under the host's key.

use std::{
    cell::Cell,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write as _},
    os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _},
    path::{Path, PathBuf},
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use flate2::read::GzDecoder;
use tokio::{sync::Mutex, task};
use uniwrt_core::SystemClock;
use uniwrt_model::controller_backup::{BackupManifest, RestoreState};
use zeroize::Zeroizing;

use super::{DATABASE, MASTER_KEY, RESERVE_BYTES, io_err, sync_dir, tar};
use crate::{Error, MasterKey, Result, Store, Vault, age::Decryptor, vault::Sealer};

/// The manifest's and the key's largest sizes.
const MAX_SMALL: u64 = 64 * 1024;
/// The staged backup's master key is sealed under the host key in this file; no plaintext key
/// sits beside the staged database.
const SEALED_KEY: &str = "master.key.sealed";
/// Identifies one staging of a restore, so an interrupted apply never resumes against a
/// different staged backup.
const RESTORE_ID: &str = "restore.id";
/// Cross-process lock file serialising staging changes (the CLI stages while the controller
/// serves); never removed.
const LOCK: &str = ".lock";
const SEALED_KEY_AAD: &str = "controller_backup/staged_key/v1";
const HOST_KEY_ENV: &str = "UNIWRT_MASTER_KEY";
/// The most the database may unpack to per byte of the backup read so far, plus
/// [`UNPACK_ALLOWANCE`]: gzip packs SQLite several times over (real backups can reach about
/// 7×), so any real backup fits, while a crafted one (a gzip bomb packs zeros ~1,000×) can't
/// fill the disk; while setup is open its upload needs no session (threat-model.md §1). The
/// API preflights a realistic estimate ([`unpacked_estimate`]) and the unpack checks the exact
/// database size against free space before writing it.
pub const UNPACK_RATIO: u64 = 32;
pub const UNPACK_ALLOWANCE: u64 = 64 << 20;
/// A realistic expansion for preflighting a restore: real backup databases compress about 7×,
/// so 8× plus a small allowance, while the hard pack limit stays [`unpacked_bound`].
pub const ESTIMATE_RATIO: u64 = 8;
pub const ESTIMATE_ALLOWANCE: u64 = 16 << 20;
/// The most zero padding read after the last entry (tar pads to 10 KiB records).
const MAX_PADDING: u64 = 1 << 20;

/// The most a backup of `compressed` bytes may unpack to (the crafted-archive cap).
pub fn unpacked_bound(compressed: u64) -> u64 {
    compressed
        .saturating_mul(UNPACK_RATIO)
        .saturating_add(UNPACK_ALLOWANCE)
}

/// A realistic free-space need for unlocking a backup of `compressed` bytes, for the early
/// preflight; [`unpack`] also checks the archive's exact database size before writing it.
pub fn unpacked_estimate(compressed: u64) -> u64 {
    compressed
        .saturating_mul(ESTIMATE_RATIO)
        .saturating_add(ESTIMATE_ALLOWANCE)
}

/// Free bytes on the filesystem holding `dir`, if it can be read.
fn free_bytes(dir: &Path) -> Option<u64> {
    rustix::fs::statvfs(dir)
        .ok()
        .map(|stat| stat.f_bavail.saturating_mul(stat.f_frsize))
}

/// Decrypts a backup from `input` and writes its database into `dir` (which must exist), mode
/// 0600; returns its manifest and the backup's master key. It is read to its end, so a truncated
/// or altered file fails here; a database newer than this uniwrt's fails with
/// [`Error::TooNew`].
pub fn unpack(
    input: impl Read,
    passphrase: &[u8],
    dir: &Path,
) -> Result<(BackupManifest, MasterKey)> {
    unpack_within(input, passphrase, dir, UNPACK_ALLOWANCE)
}

pub(super) fn unpack_within(
    input: impl Read,
    passphrase: &[u8],
    dir: &Path,
    allowance: u64,
) -> Result<(BackupManifest, MasterKey)> {
    unpack_within_available(input, passphrase, dir, allowance, &free_bytes)
}

pub(super) fn unpack_within_available(
    input: impl Read,
    passphrase: &[u8],
    dir: &Path,
    allowance: u64,
    available: &dyn Fn(&Path) -> Option<u64>,
) -> Result<(BackupManifest, MasterKey)> {
    let bad = |why: &str| Error::NotBackup(why.to_owned());
    let read = Rc::new(Cell::new(0));
    let input = Counted {
        inner: input,
        read: Rc::clone(&read),
    };
    let mut gz = GzDecoder::new(Decryptor::new(input, passphrase)?);
    let read_err =
        |source: io::Error| match source.get_ref().and_then(|e| e.downcast_ref::<Error>()) {
            Some(Error::NotAge(why)) => Error::NotAge(why.clone()),
            _ => Error::NotBackup(format!("cannot read it: {source}")),
        };
    let mut manifest = None;
    let mut key = None;
    let mut database = false;
    while let Some((name, size)) = tar::next_entry(&mut gz).map_err(read_err)? {
        match name.as_str() {
            BackupManifest::NAME | MASTER_KEY if size > MAX_SMALL => {
                return Err(bad("an entry is too large"));
            }
            BackupManifest::NAME if manifest.is_none() => {
                let mut text = Vec::new();
                tar::read_data(&mut gz, size, &mut text).map_err(read_err)?;
                manifest = Some(
                    serde_json::from_slice::<BackupManifest>(&text)
                        .map_err(|_| bad("its manifest is malformed"))?,
                );
            }
            MASTER_KEY if key.is_none() => {
                let mut text = Zeroizing::new(Vec::new());
                tar::read_data(&mut gz, size, &mut *text).map_err(read_err)?;
                let text =
                    std::str::from_utf8(&text).map_err(|_| bad("its master key is malformed"))?;
                key = Some(MasterKey::parse(text).map_err(|_| bad("its master key is malformed"))?);
            }
            DATABASE if !database => {
                // Running free-space check before writing the database: its exact size is in
                // the tar header, so a disk that cannot hold it is refused before anything fills.
                let need = size.saturating_add(RESERVE_BYTES);
                if let Some(free) = available(dir)
                    && free < need
                {
                    return Err(Error::NoSpace {
                        what: "the restore's database",
                        need,
                    });
                }
                let path = dir.join(DATABASE);
                let mut file = fs::OpenOptions::new()
                    .write(true)
                    .create(true)
                    .truncate(true)
                    .mode(0o600)
                    .open(&path)
                    .map_err(io_err(&path))?;
                let mut bounded = Bounded {
                    out: &mut file,
                    written: 0,
                    read: &read,
                    allowance,
                };
                tar::read_data(&mut gz, size, &mut bounded).map_err(read_err)?;
                file.sync_all().map_err(io_err(&path))?;
                database = true;
            }
            _ => return Err(bad(&format!("unexpected entry {name}"))),
        }
    }
    // The end-of-archive's zero blocks and the gzip stream's end, then the age file's: its last
    // chunk is checked only there.
    let mut padding = ZerosOnly(true);
    let padded = io::copy(&mut (&mut gz).take(MAX_PADDING + 1), &mut padding).map_err(read_err)?;
    if padded > MAX_PADDING {
        return Err(bad("it goes on after its last entry"));
    }
    let rest = io::copy(&mut gz.into_inner(), &mut io::sink()).map_err(read_err)?;
    let (Some(manifest), Some(key), true, true, 0) = (manifest, key, database, padding.0, rest)
    else {
        return Err(bad("it is incomplete"));
    };
    if manifest.format != BackupManifest::FORMAT {
        return Err(bad(&format!(
            "format {} is not one this uniwrt reads",
            manifest.format
        )));
    }
    let supported = crate::migrate::latest();
    if usize::try_from(manifest.schema).map_or(true, |schema| schema > supported) {
        return Err(Error::TooNew {
            found: manifest.schema,
            supported,
            snapshot: None,
        });
    }
    Ok((manifest, key))
}

/// A reader that counts what it reads.
struct Counted<R> {
    inner: R,
    read: Rc<Cell<u64>>,
}

impl<R: Read> Read for Counted<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.read.set(self.read.get().saturating_add(n as u64));
        Ok(n)
    }
}

/// A writer that refuses to grow past [`MAX_RATIO`] times what was read, plus an allowance.
struct Bounded<'a, W> {
    out: &'a mut W,
    written: u64,
    read: &'a Cell<u64>,
    allowance: u64,
}

impl<W: io::Write> io::Write for Bounded<'_, W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let limit = self
            .read
            .get()
            .saturating_mul(UNPACK_RATIO)
            .saturating_add(self.allowance);
        if self.written.saturating_add(buf.len() as u64) > limit {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "its database unpacks to far more than the backup's size",
            ));
        }
        let n = self.out.write(buf)?;
        self.written += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.out.flush()
    }
}

/// A sink that notes whether it was given anything but zeros.
struct ZerosOnly(bool);

impl io::Write for ZerosOnly {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0 &= buf.iter().all(|&b| b == 0);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// A restore unpacked and checked, waiting for the next start.
#[derive(Debug)]
pub struct Staged {
    /// Holds `uniwrt.db`, its manifest and `master.key.sealed`.
    pub dir: PathBuf,
    pub manifest: BackupManifest,
    pub key: MasterKey,
}

/// Where the host's master key comes from: `UNIWRT_MASTER_KEY` when set, else the key file at
/// `path` (the default `<data dir>/master.key`, or `--master-key-file` when `named`).
#[derive(Debug, Clone)]
pub struct HostKeySource {
    path: PathBuf,
    named: bool,
}

impl HostKeySource {
    /// A key file at `path`; `named` when `--master-key-file` chose it rather than the default.
    pub fn new(path: impl Into<PathBuf>, named: bool) -> Self {
        Self {
            path: path.into(),
            named,
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn named(&self) -> bool {
        self.named
    }

    /// The host's master key: `UNIWRT_MASTER_KEY`, else `path`. A missing default file is
    /// created when `create_default` is set; a named key file is never created as a side effect.
    /// Returns the key and the default key file when this call created it.
    fn load(&self, create_default: bool) -> Result<(MasterKey, Option<PathBuf>)> {
        self.load_with(std::env::var(HOST_KEY_ENV), create_default)
    }

    /// [`Self::load`] with the environment lookup given explicitly (tests the env/key-file
    /// parity without touching the process environment).
    pub(super) fn load_with(
        &self,
        env: std::result::Result<String, std::env::VarError>,
        create_default: bool,
    ) -> Result<(MasterKey, Option<PathBuf>)> {
        match env {
            Ok(text) => {
                let key = MasterKey::parse(&text)
                    .map_err(|_| Error::StagedKey(format!("{HOST_KEY_ENV} is malformed")))?;
                return Ok((key, None));
            }
            Err(std::env::VarError::NotUnicode(_)) => {
                return Err(Error::StagedKey(format!("{HOST_KEY_ENV} is not UTF-8")));
            }
            Err(std::env::VarError::NotPresent) => {}
        }
        match fs::read_to_string(&self.path) {
            Ok(text) => MasterKey::parse(&text).map(|key| (key, None)).map_err(|_| {
                Error::StagedKey(format!(
                    "the host master key {} is malformed",
                    self.path.display()
                ))
            }),
            Err(err) if err.kind() == io::ErrorKind::NotFound && !self.named && create_default => {
                create_host_key(&self.path).map(|key| (key, Some(self.path.clone())))
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => Err(Error::StagedKey(format!(
                "the host master key {} is missing; cannot open the staged restore",
                self.path.display()
            ))),
            Err(source) => Err(Error::Io {
                what: self.path.display().to_string(),
                source,
            }),
        }
    }
}

/// `<data dir>/restore`: `upload.age` (a file uploaded, its passphrase still to come),
/// `upload.age.part` (an upload streaming in, swept when or after it stops), and `ready/` (the
/// restore the next start applies).
#[derive(Debug, Clone)]
pub struct Staging {
    root: PathBuf,
    host_key: HostKeySource,
    /// Serialises staging operations with state/discard so sweeping leftovers cannot touch an
    /// unpack in progress.
    lock: Arc<Mutex<()>>,
    /// Counts the API uploads streaming into `upload.age.part`, so sweeping leftovers in
    /// `state` does not remove an active upload's part file.
    uploading: Arc<AtomicUsize>,
}

/// Keeps [`Staging::sweep_leftovers`] from removing the upload part while an upload streams;
/// dropped on every exit, including cancellation.
pub struct Uploading {
    uploading: Arc<AtomicUsize>,
}

impl Drop for Uploading {
    fn drop(&mut self) {
        self.uploading.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Staging {
    /// Staging in `data_dir`, sealing the staged key under the default `<data dir>/master.key`
    /// (created on demand, unless `UNIWRT_MASTER_KEY` is set).
    pub fn new(data_dir: &Path) -> Self {
        Self::new_with_key(
            data_dir,
            HostKeySource::new(data_dir.join(MASTER_KEY), false),
        )
    }

    /// Staging with the controller's resolved host-key source (`UNIWRT_MASTER_KEY` still takes
    /// precedence when set).
    pub fn new_with_key(data_dir: &Path, host_key: HostKeySource) -> Self {
        Self {
            root: data_dir.join("restore"),
            host_key,
            lock: Arc::default(),
            uploading: Arc::default(),
        }
    }

    /// The staging root inside the data directory.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Where an upload is written (its directory created).
    pub fn upload_path(&self) -> Result<PathBuf> {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.root)
            .map_err(io_err(&self.root))?;
        Ok(self.root.join("upload.age"))
    }

    /// Where the in-progress upload is written.
    pub fn upload_part_path(&self) -> PathBuf {
        self.root.join("upload.age.part")
    }

    /// Marks an upload in progress until the returned guard drops.
    pub fn uploading(&self) -> Uploading {
        self.uploading.fetch_add(1, Ordering::SeqCst);
        Uploading {
            uploading: Arc::clone(&self.uploading),
        }
    }

    /// Where a checked restore waits for the next start.
    pub fn ready_dir(&self) -> PathBuf {
        self.root.join("ready")
    }

    /// The manifest of the restore ready now, without opening its sealed key.
    pub fn manifest(&self) -> Option<BackupManifest> {
        read_manifest(&self.ready_dir())
    }

    /// The identity of the restore staged now, written when it was staged.
    pub fn restore_id(&self) -> Option<String> {
        let text = fs::read_to_string(self.ready_dir().join(RESTORE_ID)).ok()?;
        let id = text.trim();
        (!id.is_empty()).then(|| id.to_owned())
    }

    fn ensure_no_apply_pending(&self) -> Result<()> {
        let path = self.root.join("apply.json");
        match fs::symlink_metadata(&path) {
            Ok(_) => Err(Error::ApplyPending),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(source) => Err(Error::Io {
                what: path.display().to_string(),
                source,
            }),
        }
    }

    /// Removes leftovers of interrupted uploads, staging or restore migrations: the partial
    /// upload (unless one is streaming now), `ready.part`, `apply.json.tmp` and any migration
    /// snapshots inside the staged restore (which could hold legacy plaintext). Takes the
    /// cross-process lock, skipping the sweep when another process is staging now.
    pub fn sweep_leftovers(&self) -> Result<()> {
        let Some(_lock) = try_lock_file(&self.root)? else {
            return Ok(());
        };
        if self.uploading.load(Ordering::SeqCst) == 0 {
            let part = self.upload_part_path();
            remove_path(&part).map_err(io_err(&part))?;
        }
        let part = self.root.join("ready.part");
        remove_path(&part).map_err(io_err(&part))?;
        let ready = self.ready_dir();
        let old = self.root.join("ready.old");
        if !ready.exists() && old.exists() {
            let _ = fs::rename(&old, &ready);
        }
        if ready.exists() && old.exists() {
            remove_path(&old).map_err(io_err(&old))?;
        }
        let snapshots = ready.join("migration-snapshots");
        remove_path(&snapshots).map_err(io_err(&snapshots))?;
        let temp = self.root.join("apply.json.tmp");
        remove_path(&temp).map_err(io_err(&temp))?;
        sync_dir_if_exists(&self.root).map_err(io_err(&self.root))
    }

    /// What is staged. Read-only: it never sweeps or changes staging files, so a running
    /// controller's status reads cannot race a CLI restore staging in another process.
    pub async fn state(&self) -> RestoreState {
        let _one = self.lock.lock().await;
        let staging = self.clone();
        task::spawn_blocking(move || {
            if let Some(manifest) = read_manifest(&staging.ready_dir()) {
                return RestoreState::Ready { manifest };
            }
            match fs::metadata(staging.root.join("upload.age")) {
                Ok(meta) if meta.is_file() => RestoreState::Uploaded {
                    size_bytes: meta.len(),
                },
                _ => RestoreState::None,
            }
        })
        .await
        .unwrap_or(RestoreState::None)
    }

    /// Unpacks the uploaded file with `passphrase` and checks that its key opens its database;
    /// on success the upload is gone and the restore is ready.
    pub async fn unlock(&self, passphrase: &[u8]) -> Result<BackupManifest> {
        let _one = self.lock.lock().await;
        let upload = self.root.join("upload.age");
        let manifest = self.stage_locked(upload.clone(), passphrase).await?;
        let _ = remove_path(&upload);
        let _ = sync_dir_if_exists(&self.root);
        Ok(manifest)
    }

    /// Unpacks the backup at `file` with `passphrase` and checks that its key opens its database;
    /// replaces a restore already ready.
    pub async fn stage(&self, file: PathBuf, passphrase: &[u8]) -> Result<BackupManifest> {
        let _one = self.lock.lock().await;
        self.stage_locked(file, passphrase).await
    }

    async fn lock_staging(&self) -> Result<FileLock> {
        let lock = task::spawn_blocking({
            let root = self.root.clone();
            move || try_lock_file(&root)
        })
        .await
        .map_err(|_| Error::Aborted)??;
        lock.ok_or(Error::StagingBusy)
    }

    #[expect(
        clippy::too_many_lines,
        reason = "staging unpacks, validates, seals and swaps one restore in place"
    )]
    async fn stage_locked(&self, file: PathBuf, passphrase: &[u8]) -> Result<BackupManifest> {
        let _lock = self.lock_staging().await?;
        self.ensure_no_apply_pending()?;
        let part = self.root.join("ready.part");
        let ready = self.ready_dir();
        let passphrase = Zeroizing::new(passphrase.to_vec());
        let (manifest, key) = task::spawn_blocking({
            let part = part.clone();
            let root = self.root.clone();
            move || -> Result<_> {
                let _ = remove_path(&part);
                fs::DirBuilder::new()
                    .recursive(true)
                    .mode(0o700)
                    .create(&root)
                    .map_err(io_err(&root))?;
                fs::DirBuilder::new()
                    .recursive(true)
                    .mode(0o700)
                    .create(&part)
                    .map_err(io_err(&part))?;
                let input = File::open(&file).map_err(io_err(&file))?;
                unpack(input, &passphrase, &part)
            }
        })
        .await
        .map_err(|_| Error::Aborted)?
        .inspect_err(|_| {
            let _ = remove_path(&part);
        })?;
        let checked = async {
            let database = part.join(DATABASE);
            let schema = manifest.schema;
            let staged_db = database.clone();
            task::spawn_blocking(move || {
                crate::connection::validate_restore_database(&staged_db, schema)
            })
            .await
            .map_err(|_| Error::Aborted)??;
            // Migrates the copy to this uniwrt's schema; refuses a key that doesn't open it.
            let store = Store::open(database, Arc::new(SystemClock)).await?;
            let opened = async {
                let vault = Vault::open(&store, &key).await?;
                vault.verify_sealed().await
            }
            .await;
            store.close().await;
            opened
        }
        .await;
        let finished = checked.and_then(|()| {
            // The staged copy needs no migration snapshots; they could hold legacy plaintext.
            let _ = remove_path(&part.join("migration-snapshots"));
            let created = seal_staged_key(&self.host_key, &part, &key)?;
            let result = (|| -> Result<()> {
                write_restore_id(&part)?;
                let json = serde_json::to_vec(&manifest).map_err(|source| Error::Encode {
                    what: "backup manifest",
                    source,
                })?;
                let path = part.join(BackupManifest::NAME);
                let mut file = OpenOptions::new()
                    .write(true)
                    .create(true)
                    .truncate(true)
                    .mode(0o600)
                    .open(&path)
                    .map_err(io_err(&path))?;
                file.write_all(&json).map_err(io_err(&path))?;
                file.sync_all().map_err(io_err(&path))?;
                sync_dir(&part).map_err(io_err(&part))?;
                if let Ok(meta) = fs::symlink_metadata(&ready)
                    && !meta.is_dir()
                {
                    return Err(Error::Io {
                        what: ready.display().to_string(),
                        source: io::Error::new(
                            io::ErrorKind::AlreadyExists,
                            "the staged restore path is not a directory",
                        ),
                    });
                }
                let old = self.root.join("ready.old");
                if ready.exists() && old.exists() {
                    remove_path(&old).map_err(io_err(&old))?;
                }
                if ready.exists() {
                    fs::rename(&ready, &old).map_err(io_err(&old))?;
                    sync_dir_if_exists(&self.root).map_err(io_err(&self.root))?;
                }
                match fs::rename(&part, &ready) {
                    Ok(()) => {
                        sync_dir_if_exists(&self.root).map_err(io_err(&self.root))?;
                        let _ = remove_path(&old);
                        let _ = sync_dir_if_exists(&self.root);
                        Ok(())
                    }
                    Err(source) => {
                        if old.exists() {
                            let _ = fs::rename(&old, &ready);
                            let _ = sync_dir_if_exists(&self.root);
                        }
                        Err(io_err(&ready)(source))
                    }
                }
            })();
            if result.is_err()
                && let Some(created) = created
            {
                let _ = fs::remove_file(created);
            }
            result
        });
        if finished.is_err() {
            let _ = remove_path(&part);
        }
        finished.map(|()| manifest)
    }

    /// Prepares for a new upload: removes a stale partial upload, keeping any ready restore
    /// until the new upload is complete. Fails with [`Error::StagingBusy`] while another process
    /// stages a restore.
    pub async fn begin_upload(&self) -> Result<()> {
        let _one = self.lock.lock().await;
        let root = self.root.clone();
        task::spawn_blocking(move || -> Result<()> {
            let _lock = try_lock_file(&root)?.ok_or(Error::StagingBusy)?;
            let part = root.join("upload.age.part");
            remove_path(&part).map_err(io_err(&part))?;
            sync_dir_if_exists(&root).map_err(io_err(&root))
        })
        .await
        .map_err(|_| Error::Aborted)?
    }

    /// Installs the completed upload, replacing any staged restore. Fails with
    /// [`Error::StagingBusy`] while another process stages a restore.
    pub async fn finish_upload(&self) -> Result<()> {
        let _one = self.lock.lock().await;
        let root = self.root.clone();
        task::spawn_blocking(move || -> Result<()> {
            let _lock = try_lock_file(&root)?.ok_or(Error::StagingBusy)?;
            let part = root.join("upload.age.part");
            let upload = root.join("upload.age");
            fs::rename(&part, &upload).map_err(io_err(&upload))?;
            let _ = remove_path(&root.join("ready.part"));
            let _ = remove_path(&root.join("ready"));
            let _ = remove_path(&root.join("ready.old"));
            let _ = remove_path(&root.join("replaced"));
            let _ = remove_path(&root.join("apply.json"));
            let _ = remove_path(&root.join("apply.json.tmp"));
            sync_dir_if_exists(&root).map_err(io_err(&root))
        })
        .await
        .map_err(|_| Error::Aborted)?
    }

    /// Forgets the upload and the restore, including an interrupted apply's state and replaced
    /// files. Fails with [`Error::StagingBusy`] while another process stages a restore.
    pub async fn discard(&self) -> Result<()> {
        let _one = self.lock.lock().await;
        let root = self.root.clone();
        task::spawn_blocking(move || -> Result<()> {
            let _lock = try_lock_file(&root)?.ok_or(Error::StagingBusy)?;
            let _ = remove_path(&root.join("upload.age"));
            let _ = remove_path(&root.join("upload.age.part"));
            let _ = remove_path(&root.join("ready.part"));
            let _ = remove_path(&root.join("ready"));
            let _ = remove_path(&root.join("ready.old"));
            let _ = remove_path(&root.join("replaced"));
            let _ = remove_path(&root.join("apply.json"));
            let _ = remove_path(&root.join("apply.json.tmp"));
            let _ = sync_dir_if_exists(&root);
            Ok(())
        })
        .await
        .map_err(|_| Error::Aborted)?
    }

    /// The restore ready, for the start that applies it (blocking; before the store opens).
    pub fn ready(&self) -> Result<Option<Staged>> {
        self.sweep_leftovers()?;
        let dir = self.ready_dir();
        let Some(manifest) = read_manifest(&dir) else {
            return Ok(None);
        };
        Ok(Some(Staged {
            key: read_staged_key(&self.host_key, &dir)?,
            dir,
            manifest,
        }))
    }

    /// Where the start that applies a restore keeps the database (and key) it replaced.
    pub fn previous_dir(&self) -> PathBuf {
        self.root.join("previous")
    }

    /// Where an apply in progress sets the old database (and key) aside before rotating it into
    /// [`Self::previous_dir`] once the restored one is in place.
    pub fn replaced_dir(&self) -> PathBuf {
        self.root.join("replaced")
    }
}

/// An exclusive cross-process lock on the staging root; released when dropped.
struct FileLock {
    _file: File,
}

/// Takes the staging root's cross-process lock without waiting, returning `None` when another
/// process holds it.
fn try_lock_file(root: &Path) -> Result<Option<FileLock>> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(root)
        .map_err(io_err(root))?;
    let path = root.join(LOCK);
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(&path)
        .map_err(io_err(&path))?;
    match rustix::fs::flock(&file, rustix::fs::FlockOperation::NonBlockingLockExclusive) {
        Ok(()) => Ok(Some(FileLock { _file: file })),
        Err(err) if err == rustix::io::Errno::WOULDBLOCK || err == rustix::io::Errno::AGAIN => {
            Ok(None)
        }
        Err(err) => Err(Error::Io {
            what: path.display().to_string(),
            source: io::Error::from_raw_os_error(err.raw_os_error()),
        }),
    }
}

/// Removes a file, symlink or directory if it exists.
fn remove_path(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

fn sync_dir_if_exists(dir: &Path) -> io::Result<()> {
    match sync_dir(dir) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

fn read_manifest(dir: &Path) -> Option<BackupManifest> {
    serde_json::from_slice(&fs::read(dir.join(BackupManifest::NAME)).ok()?).ok()
}

fn create_host_key(path: &Path) -> Result<MasterKey> {
    if let Some(dir) = path.parent() {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
            .map_err(io_err(dir))?;
    }
    let key = MasterKey::generate()?;
    let mut text = key.to_text();
    text.push('\n');
    match OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
    {
        Ok(mut file) => {
            file.write_all(text.as_bytes()).map_err(io_err(path))?;
            file.sync_all().map_err(io_err(path))?;
            if let Some(dir) = path.parent() {
                sync_dir_if_exists(dir).map_err(io_err(dir))?;
            }
            Ok(key)
        }
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
            let text = Zeroizing::new(fs::read_to_string(path).map_err(io_err(path))?);
            MasterKey::parse(&text).map_err(|_| {
                Error::StagedKey(format!(
                    "the host master key {} is malformed",
                    path.display()
                ))
            })
        }
        Err(source) => Err(Error::Io {
            what: path.display().to_string(),
            source,
        }),
    }
}

/// Seals `key` into `dir/master.key.sealed` under the host key; returns the default key file if
/// this created it (removed when sealing fails).
fn seal_staged_key(source: &HostKeySource, dir: &Path, key: &MasterKey) -> Result<Option<PathBuf>> {
    let (host, created) = source.load(true)?;
    let result = (|| -> Result<()> {
        let sealer = Sealer::new(&host);
        let text = key.to_text();
        let ciphertext = sealer.seal(SEALED_KEY_AAD, text.as_bytes())?;
        let path = dir.join(SEALED_KEY);
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&path)
            .map_err(io_err(&path))?;
        file.write_all(&ciphertext).map_err(io_err(&path))?;
        file.sync_all().map_err(io_err(&path))?;
        sync_dir_if_exists(dir).map_err(io_err(dir))?;
        Ok(())
    })();
    if result.is_err()
        && let Some(created) = &created
    {
        let _ = fs::remove_file(created);
    }
    result.map(|()| created)
}

/// Writes a random identity for this staging into `dir`, mode 0600 and synced.
fn write_restore_id(dir: &Path) -> Result<()> {
    use ring::rand::{SecureRandom as _, SystemRandom};
    let mut bytes = [0u8; 16];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| Error::Random)?;
    let id = data_encoding::HEXLOWER.encode(&bytes);
    let path = dir.join(RESTORE_ID);
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
        .map_err(io_err(&path))?;
    file.write_all(id.as_bytes()).map_err(io_err(&path))?;
    file.write_all(b"\n").map_err(io_err(&path))?;
    file.sync_all().map_err(io_err(&path))?;
    Ok(())
}

/// Opens the staged restore's key, migrating a legacy plaintext `master.key` (from an older
/// uniwrt) to `master.key.sealed` and removing the plaintext file.
fn read_staged_key(source: &HostKeySource, dir: &Path) -> Result<MasterKey> {
    let sealed_path = dir.join(SEALED_KEY);
    if sealed_path.is_file() {
        let (host, _) = source.load(false)?;
        let sealer = Sealer::new(&host);
        let ciphertext = fs::read(&sealed_path).map_err(io_err(&sealed_path))?;
        let text = sealer.open(SEALED_KEY_AAD, &ciphertext).ok_or_else(|| {
            Error::StagedKey(
                "the host master key does not open the staged restore's key".to_owned(),
            )
        })?;
        let text = std::str::from_utf8(&text)
            .map_err(|_| Error::StagedKey("the staged restore's key is malformed".to_owned()))?;
        let key = MasterKey::parse(text)
            .map_err(|_| Error::StagedKey("the staged restore's key is malformed".to_owned()))?;
        let legacy = dir.join(MASTER_KEY);
        if legacy.is_file() {
            let _ = fs::remove_file(&legacy);
            let _ = sync_dir_if_exists(dir);
        }
        return Ok(key);
    }
    let legacy = dir.join(MASTER_KEY);
    if legacy.is_file() {
        let text = Zeroizing::new(fs::read_to_string(&legacy).map_err(io_err(&legacy))?);
        let key = MasterKey::parse(&text)?;
        seal_staged_key(source, dir, &key)?;
        let _ = fs::remove_file(&legacy);
        sync_dir_if_exists(dir).map_err(io_err(dir))?;
        return Ok(key);
    }
    Err(Error::StagedKey(
        "the staged restore has no sealed master key".to_owned(),
    ))
}
