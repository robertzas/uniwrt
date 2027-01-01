//! Restoring a controller backup (features/lifecycle.md, Backups; D-129): `uniwrt restore FILE`
//! stages it as an upload in the UI does ([`run`]), and the next start puts it in place before the
//! store opens ([`apply_staged`]).
//!
//! Applying moves the database it replaces (and the key file, when that is replaced too) to
//! `<data dir>/restore/previous`, kept until the next restore. The key: a host that keeps its own
//! (`UNIWRT_MASTER_KEY`, or a `--master-key-file` that exists, such as a Docker secret) keeps it,
//! and the restored vault is resealed under it; otherwise the backup's key becomes the key file.

use std::{
    fs,
    io::{self, BufRead as _, IsTerminal as _, Write as _},
    os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _},
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::{Context as _, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use tracing::{info, warn};
use uniwrt_core::SystemClock;
use uniwrt_store::{
    MasterKey, Store, Vault,
    controller_backup::{DATABASE, HostKeySource, Staging},
};
use zeroize::Zeroizing;

use crate::{cli::RestoreArgs, master_key};

/// The passphrase's environment variable, for scripts.
const PASSPHRASE_ENV: &str = "UNIWRT_BACKUP_PASSPHRASE";

/// Where the key file is, and whether it was named (`--master-key-file`) rather than defaulted.
pub(crate) struct KeyFile<'a> {
    pub(crate) path: &'a Path,
    pub(crate) named: bool,
}

/// Stages the backup at `args.file` for the next start.
pub(crate) fn run(args: &RestoreArgs) -> anyhow::Result<()> {
    let passphrase = passphrase()?;
    let data_dir = std::path::absolute(&args.data_dir)?;
    let key = key_source(&data_dir, args.master_key_file.as_deref());
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("cannot start the async runtime")?;
    let manifest = runtime
        .block_on(
            Staging::new_with_key(&data_dir, key).stage(args.file.clone(), passphrase.as_bytes()),
        )
        .with_context(|| format!("cannot restore {}", args.file.display()))?;
    println!(
        "Staged the backup taken at {} by uniwrt {}: the next start of the controller with the data \
         directory {} restores it.",
        manifest.taken_at,
        manifest.version,
        data_dir.display()
    );
    Ok(())
}

/// The host key source the controller uses: `--master-key-file` when named, else the default
/// `<data dir>/master.key`; `UNIWRT_MASTER_KEY` takes precedence over both.
fn key_source(data_dir: &Path, master_key_file: Option<&Path>) -> HostKeySource {
    let path =
        master_key_file.map_or_else(|| data_dir.join("master.key"), std::path::Path::to_path_buf);
    HostKeySource::new(path, master_key_file.is_some())
}

/// The passphrase: from [`PASSPHRASE_ENV`], else a line on stdin (not echoed on a terminal).
fn passphrase() -> anyhow::Result<Zeroizing<String>> {
    if let Some(text) = std::env::var_os(PASSPHRASE_ENV) {
        return Ok(Zeroizing::new(text.into_string().map_err(|_| {
            anyhow::anyhow!("{PASSPHRASE_ENV} is not valid UTF-8")
        })?));
    }
    let stdin = io::stdin();
    let terminal = stdin.is_terminal();
    let echo = if terminal {
        eprint!("Passphrase: ");
        io::stderr().flush()?;
        quiet(&stdin)
    } else {
        None
    };
    let mut line = Zeroizing::new(String::new());
    let read = stdin.lock().read_line(&mut line);
    if let Some(termios) = echo {
        let _ = rustix::termios::tcsetattr(&stdin, rustix::termios::OptionalActions::Now, &termios);
        eprintln!();
    }
    read.context("cannot read the passphrase")?;
    let text = Zeroizing::new(line.trim_end_matches(['\n', '\r']).to_owned());
    if text.is_empty() {
        bail!("no passphrase given (type it, pipe it in, or set {PASSPHRASE_ENV})");
    }
    Ok(text)
}

/// Turns the terminal's echo off; returns the settings to put back.
fn quiet(stdin: &io::Stdin) -> Option<rustix::termios::Termios> {
    let saved = rustix::termios::tcgetattr(stdin).ok()?;
    let mut quiet = saved.clone();
    quiet.local_modes.remove(rustix::termios::LocalModes::ECHO);
    rustix::termios::tcsetattr(stdin, rustix::termios::OptionalActions::Now, &quiet).ok()?;
    Some(saved)
}

/// Where an apply in progress is, so a crash at any point resumes without losing the previous
/// database or key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ApplyPhase {
    /// Started, or moving the databases in place.
    Started,
    /// The restored database is in `data_dir`.
    Restored,
    /// The restored master key is in place too.
    KeyReplaced,
}

#[derive(Debug, Serialize, Deserialize)]
struct ApplyState {
    replace_key: bool,
    phase: ApplyPhase,
    /// The staged restore this apply belongs to; an apply never resumes against another one.
    #[serde(default)]
    restore_id: Option<String>,
    /// SHA-256 of the restored key's canonical text, recorded before replacing the key so a
    /// crash after the write is recognized even when no old key file existed to compare against.
    #[serde(default)]
    key_digest: Option<String>,
}

/// Puts a staged restore in place in `data_dir` (whose database is [`DATABASE`]), before the store
/// opens; nothing when none is staged.
pub(crate) async fn apply_staged(data_dir: &Path, key: &KeyFile<'_>) -> anyhow::Result<()> {
    apply_staged_inner(data_dir, key, None).await
}

#[expect(
    clippy::too_many_lines,
    reason = "the crash-safe restore steps read best in order"
)]
async fn apply_staged_inner(
    data_dir: &Path,
    key: &KeyFile<'_>,
    crash_after: Option<usize>,
) -> anyhow::Result<()> {
    let staging = Staging::new_with_key(
        data_dir,
        HostKeySource::new(key.path.to_path_buf(), key.named),
    );
    staging
        .sweep_leftovers()
        .context("cannot clear staging leftovers")?;
    let root = staging.root().to_path_buf();
    let state_path = root.join("apply.json");
    let mut state = read_state(&state_path)?;
    let Some(manifest) = staging.manifest() else {
        // A crash after clearing `ready` leaves only the marker.
        if state.is_some() {
            let _ = remove_path(&state_path);
            let _ = sync_dir(&root);
        }
        return Ok(());
    };
    let host_key = master_key::host_key(key.path, key.named)?;
    if let Some(expected) = state.as_ref().and_then(|state| state.restore_id.as_deref())
        && staging.restore_id().as_deref() != Some(expected)
    {
        bail!(
            "the staged restore changed while a restore was partly applied; start the controller \
             once to finish it, or discard the staged restore before staging another"
        );
    }
    if state.is_none() {
        // A replaced directory without apply state is a leftover of an older discard.
        let replaced = staging.replaced_dir();
        if replaced.exists() {
            remove_path(&replaced).context("cannot clear a stale replaced restore directory")?;
            sync_dir(&root)?;
        }
        let initial = ApplyState {
            replace_key: host_key.is_none(),
            phase: ApplyPhase::Started,
            restore_id: staging.restore_id(),
            key_digest: None,
        };
        write_state(&root, &initial)?;
        checkpoint(crash_after, 0)?;
        state = Some(initial);
    }
    let Some(mut state) = state else {
        anyhow::bail!("the restore state marker disappeared");
    };
    let replace_key = state.replace_key;
    let ready = staging.ready_dir();
    let replaced = staging.replaced_dir();
    let previous = staging.previous_dir();
    let ready_db = ready.join(DATABASE);
    let data_db = data_dir.join(DATABASE);
    let old_key = replaced.join("master.key");
    let mut key_replaced = replace_key
        && (state.phase == ApplyPhase::KeyReplaced
            || (state.phase == ApplyPhase::Restored
                && (key_file_replaced(key.path, &old_key)
                    || state.key_digest.as_deref().is_some_and(|digest| {
                        key_file_digest(key.path).as_deref() == Some(digest)
                    }))));

    // Unseal the staged key while the old host key is still in place; after replacement the
    // staged key is no longer needed.
    let staged_key = if key_replaced {
        None
    } else {
        Some(
            staging
                .ready()
                .context("cannot read the staged restore")?
                .context("the staged restore disappeared")?
                .key,
        )
    };

    if ready_db.exists()
        && !key_replaced
        && !replace_key
        && let Some(host) = &host_key
        && let Some(staged_key) = &staged_key
        && host.to_text() != staged_key.to_text()
    {
        rekey_ready_db(&ready_db, host, staged_key).await?;
    }

    if state.phase == ApplyPhase::Started {
        move_databases(data_dir, &ready, &replaced, crash_after)?;
        state.phase = ApplyPhase::Restored;
        write_state(&root, &state)?;
        checkpoint(crash_after, 3)?;
    }

    if replace_key && !key_replaced {
        let staged_key = staged_key
            .as_ref()
            .context("the staged restore's key is no longer available")?;
        if state.key_digest.is_none() {
            state.key_digest = Some(key_digest(staged_key));
            write_state(&root, &state)?;
        }
        install_restored_key(key.path, &old_key, Some(staged_key), crash_after)?;
        checkpoint(crash_after, 8)?;
        key_replaced = true;
        state.phase = ApplyPhase::KeyReplaced;
        write_state(&root, &state)?;
        checkpoint(crash_after, 5)?;
    } else if replace_key && state.phase != ApplyPhase::KeyReplaced {
        state.phase = ApplyPhase::KeyReplaced;
        write_state(&root, &state)?;
    }

    // Only now that the restored database and key are in place may the old `previous` go.
    if data_db.is_file() && !ready_db.exists() && (!replace_key || key_replaced) {
        finish_restore(
            &ready,
            &replaced,
            &previous,
            &state_path,
            &root,
            &manifest,
            host_key.is_some(),
            crash_after,
        )?;
        return Ok(());
    }
    // A crash between steps: the next start resumes from the marker.
    warn!(
        phase = ?state.phase,
        "the staged controller restore is only partly applied; it will be finished on the next start"
    );
    Ok(())
}

#[expect(clippy::too_many_arguments, reason = "the restore's paths and outcome")]
fn finish_restore(
    ready: &Path,
    replaced: &Path,
    previous: &Path,
    state_path: &Path,
    root: &Path,
    manifest: &uniwrt_model::controller_backup::BackupManifest,
    resealed: bool,
    crash_after: Option<usize>,
) -> anyhow::Result<()> {
    if replaced.exists() {
        remove_path(previous).context("cannot clear the older previous restore")?;
        fs::rename(replaced, previous)
            .context("cannot keep what the restored database replaced")?;
        sync_dir(root)?;
        checkpoint(crash_after, 6)?;
    }
    remove_path(ready).context("cannot clear the staged restore")?;
    sync_dir(root)?;
    checkpoint(crash_after, 7)?;
    remove_path(state_path)?;
    sync_dir(root)?;
    info!(
        taken_at = %manifest.taken_at,
        version = manifest.version,
        previous = %previous.display(),
        resealed,
        "restored the controller backup; what it replaced is kept aside"
    );
    Ok(())
}

async fn rekey_ready_db(
    ready_db: &Path,
    host: &MasterKey,
    staged_key: &MasterKey,
) -> anyhow::Result<()> {
    let store = Store::open(ready_db, Arc::new(SystemClock))
        .await
        .context("cannot open the restored database")?;
    // The rekey is one transaction: either the vault opens and verifies under the backup's
    // key, or the previous start rekeyed it and stopped before cleaning up (so the host's key
    // opens and verifies). Verifying the large sealed rows matters when the vault table itself
    // is empty, where opening lazily succeeds under either key.
    let rekeyed = match Vault::open(&store, staged_key).await {
        Ok(vault) => match vault.verify_sealed().await {
            Ok(()) => vault.rekey(host).await.map(|_| ()),
            Err(uniwrt_store::Error::WrongMasterKey { .. }) => verify_with(&store, host).await,
            Err(err) => Err(err),
        },
        Err(uniwrt_store::Error::WrongMasterKey { .. }) => verify_with(&store, host).await,
        Err(err) => Err(err),
    };
    store.close().await;
    rekeyed.context("cannot reseal the restored vault under this host's master key")
}

/// Opens the vault with `key` and verifies every sealed row under it.
async fn verify_with(store: &Store, key: &MasterKey) -> uniwrt_store::Result<()> {
    Vault::open(store, key).await?.verify_sealed().await
}

/// Moves the database being replaced aside (without touching `previous`) and puts the restored
/// database in `data_dir`, syncing both directories.
fn move_databases(
    data_dir: &Path,
    ready: &Path,
    replaced: &Path,
    crash_after: Option<usize>,
) -> anyhow::Result<()> {
    let ready_db = ready.join(DATABASE);
    if ready_db.exists() {
        let old_files = ["uniwrt.db-wal", "uniwrt.db-shm", DATABASE];
        let any_old = old_files.iter().any(|name| data_dir.join(name).exists());
        if any_old {
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(replaced)
                .context("cannot create the restore's replaced directory")?;
            for name in old_files {
                move_if_there(&data_dir.join(name), &replaced.join(name))
                    .context("cannot set the replaced database aside")?;
            }
            sync_dir(replaced)?;
            sync_dir(data_dir)?;
        }
        checkpoint(crash_after, 1)?;
        fs::rename(&ready_db, data_dir.join(DATABASE))
            .context("cannot put the restored database in place")?;
        sync_dir(data_dir)?;
        sync_dir(ready)?;
        checkpoint(crash_after, 2)?;
    }
    Ok(())
}

/// Preserves the old key once in `replaced/` and atomically writes the restored one.
fn install_restored_key(
    key_path: &Path,
    old_key: &Path,
    staged_key: Option<&MasterKey>,
    crash_after: Option<usize>,
) -> anyhow::Result<()> {
    let staged_key = staged_key.context("the staged restore's key is no longer available")?;
    if key_path.is_file() && !old_key.exists() && !key_file_matches(key_path, staged_key) {
        preserve_key(key_path, old_key)?;
        checkpoint(crash_after, 4)?;
    }
    master_key::replace(key_path, staged_key).with_context(|| {
        format!(
            "cannot write the restored master key to {}",
            key_path.display()
        )
    })
}

fn checkpoint(crash_after: Option<usize>, step: usize) -> anyhow::Result<()> {
    if crash_after == Some(step) {
        bail!("injected restore crash after step {step}");
    }
    Ok(())
}

fn read_state(path: &Path) -> anyhow::Result<Option<ApplyState>> {
    match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .with_context(|| format!("the restore state {} is unreadable", path.display())),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err).with_context(|| format!("cannot read {}", path.display())),
    }
}

fn write_state(root: &Path, state: &ApplyState) -> anyhow::Result<()> {
    let path = root.join("apply.json");
    let temp = root.join("apply.json.tmp");
    let json = serde_json::to_vec(state)?;
    let _ = fs::remove_file(&temp);
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temp)
        .with_context(|| format!("cannot write {}", temp.display()))?;
    let written = (|| -> io::Result<()> {
        file.write_all(&json)?;
        file.sync_all()
    })();
    drop(file);
    if let Err(err) = written {
        let _ = fs::remove_file(&temp);
        return Err(err).with_context(|| format!("cannot write {}", temp.display()));
    }
    if let Err(err) = fs::rename(&temp, &path) {
        let _ = fs::remove_file(&temp);
        return Err(err).with_context(|| format!("cannot write {}", path.display()));
    }
    sync_dir(root)?;
    Ok(())
}

/// The SHA-256 of a master key's canonical hex text.
fn key_digest(key: &MasterKey) -> String {
    use std::fmt::Write as _;
    let text = key.to_text();
    Sha256::digest(text.as_bytes())
        .iter()
        .fold(String::new(), |mut hex, byte| {
            let _ = write!(hex, "{byte:02x}");
            hex
        })
}

/// The SHA-256 of the key file's canonical key, when the file holds a valid key.
fn key_file_digest(key_path: &Path) -> Option<String> {
    let text = Zeroizing::new(fs::read_to_string(key_path).ok()?);
    let key = MasterKey::parse(&text).ok()?;
    Some(key_digest(&key))
}

fn key_file_matches(key_path: &Path, key: &MasterKey) -> bool {
    key_file_digest(key_path).is_some_and(|digest| digest == key_digest(key))
}

/// Whether the key file already holds the restored key while the old one is kept in `old`.
fn key_file_replaced(key_path: &Path, old: &Path) -> bool {
    let Ok(old_bytes) = fs::read(old) else {
        return false;
    };
    let Ok(current) = fs::read(key_path) else {
        return false;
    };
    let old = Zeroizing::new(old_bytes);
    let current = Zeroizing::new(current);
    old.trim_ascii() != current.trim_ascii()
}

/// Copies the old key into `to` once, atomically and privately.
fn preserve_key(from: &Path, to: &Path) -> anyhow::Result<()> {
    let dir = to
        .parent()
        .context("no directory for the replaced master key")?;
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .with_context(|| format!("cannot create {}", dir.display()))?;
    let bytes = Zeroizing::new(
        fs::read(from)
            .with_context(|| format!("cannot read the old master key {}", from.display()))?,
    );
    let temp = dir.join("master.key.tmp");
    let _ = fs::remove_file(&temp);
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temp)
        .with_context(|| format!("cannot write {}", temp.display()))?;
    let written = (|| -> io::Result<()> {
        file.write_all(&bytes)?;
        file.sync_all()
    })();
    drop(file);
    if let Err(err) = written {
        let _ = fs::remove_file(&temp);
        return Err(err).with_context(|| format!("cannot write {}", temp.display()));
    }
    fs::rename(&temp, to)
        .with_context(|| format!("cannot preserve the old key in {}", to.display()))?;
    sync_dir(dir)?;
    Ok(())
}

fn remove_path(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

fn sync_dir(dir: &Path) -> io::Result<()> {
    fs::File::open(dir)?.sync_all()
}

fn move_if_there(from: &Path, to: &PathBuf) -> io::Result<()> {
    match fs::rename(from, to) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

#[cfg(test)]
#[path = "restore_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "restore_regression_tests.rs"]
mod regression_tests;
