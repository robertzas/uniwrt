//! The age file format (`age-encryption.org/v1`) with one recipient, a passphrase (age's scrypt
//! stanza), so that a controller backup also opens without uniwrt: `age -d FILE | tar xz`
//! (features/lifecycle.md, Backups; D-129).
//!
//! - **Header:** the version line, one `-> scrypt <salt> <log2 N>` stanza whose body is the
//!   16-byte file key sealed with ChaCha20-Poly1305 (zero nonce) under scrypt(passphrase,
//!   `age-encryption.org/v1/scrypt` ‖ salt, N, r = 8, p = 1), then `---` and an HMAC-SHA256 of
//!   the header under HKDF(file key, "header").
//! - **Payload:** a 16-byte nonce, then STREAM: 64 KiB chunks sealed with ChaCha20-Poly1305
//!   under HKDF(file key, nonce, "payload"), each nonce an 11-byte counter and a last-chunk flag,
//!   so a truncated or reordered file fails.
//! - [`Encryptor`] writes it through any [`Write`](std::io::Write), [`Decryptor`] reads it from
//!   any [`Read`](std::io::Read), both in constant memory. Files of other recipients (X25519,
//!   plugins) are refused, as are work factors over [`MAX_LOG_N`].
//! - [`armor`]: age's ASCII armor, for an age file inside text (a site export's secrets, D-130).

pub mod armor;
mod stream;

use std::{
    io::{self, BufRead, Write as _},
    path::{Path, PathBuf},
    sync::{Condvar, Mutex, OnceLock, PoisonError},
};

use data_encoding::BASE64_NOPAD;
use ring::{
    aead::{self, Aad, CHACHA20_POLY1305, LessSafeKey, UnboundKey},
    hkdf, hmac,
    rand::{SecureRandom as _, SystemRandom},
};
use zeroize::Zeroizing;

#[cfg(test)]
use stream::CHUNK as CHUNK_FOR_TESTS;
pub use stream::{Decryptor, Encryptor};

use crate::{Error, Result};

/// The scrypt work factor written: age's own default (N = 2¹⁸, 256 MiB for about a second).
pub const LOG_N: u8 = 18;
/// The lowest work factor a new file is sealed with (N = 2¹², 4 MiB): never silently emit a
/// trivially weak header; sealing fails with a clear error when even this does not fit.
pub const MIN_SEAL_LOG_N: u8 = 12;
/// The highest work factor read (N = 2²⁰, 1 GiB): what a small controller can still afford.
pub const MAX_LOG_N: u8 = 20;
/// scrypt's block size (r) and parallelisation (p) as age's scrypt stanza defines them.
const SCRYPT_R: u32 = 8;
const SCRYPT_P: u32 = 1;
/// Extra memory kept free beside scrypt's allocation: a quarter plus this much.
const SCRYPT_MARGIN_BASE: u64 = 16 << 20;
/// The most scrypt derivations running at once across this process: each can allocate up to
/// 1 GiB for an untrusted header's work factor, so a burst must not exhaust a small controller.
const SCRYPT_PERMITS: usize = 2;

#[derive(Default)]
struct GateState {
    /// Permits in use.
    active: usize,
    /// scrypt allocations currently reserved by those permits.
    reserved: u64,
}

/// A blocking counting semaphore shared by every scrypt derivation: the age API is synchronous
/// and runs on blocking threads (or test threads), so a std gate fits every caller. A permit
/// reserves the work factor's actual scrypt memory under the same lock, so concurrent callers
/// cannot each see the same free memory and overcommit the host.
struct ScryptGate {
    state: Mutex<GateState>,
    ready: Condvar,
    permits: usize,
}

struct ScryptPermit<'a> {
    gate: &'a ScryptGate,
    reserved: u64,
}

impl ScryptGate {
    fn new(permits: usize) -> Self {
        Self {
            state: Mutex::new(GateState::default()),
            ready: Condvar::new(),
            permits: permits.max(1),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, GateState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    #[cfg(test)]
    fn acquire(&self) -> ScryptPermit<'_> {
        let mut state = self.lock();
        while state.active >= self.permits {
            state = self
                .ready
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
        state.active += 1;
        ScryptPermit {
            gate: self,
            reserved: 0,
        }
    }

    fn acquire_memory(
        &self,
        log_n: u8,
        r: u32,
        available: Option<u64>,
    ) -> Result<ScryptPermit<'_>> {
        let required =
            scrypt_memory(log_n, r).ok_or_else(|| malformed("bad scrypt work factor"))?;
        // Fail fast when even an idle host cannot afford this work factor; otherwise wait for
        // active reservations to make enough room.
        if !scrypt_fits(log_n, r, available) {
            return Err(scrypt_too_costly(log_n));
        }
        let mut state = self.lock();
        loop {
            let fits = match available {
                Some(available) => {
                    scrypt_fits(log_n, r, Some(available.saturating_sub(state.reserved)))
                }
                None => true,
            };
            if state.active < self.permits && fits {
                break;
            }
            state = self
                .ready
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
        state.active += 1;
        state.reserved = state.reserved.saturating_add(required);
        Ok(ScryptPermit {
            gate: self,
            reserved: required,
        })
    }

    fn release(&self, reserved: u64) {
        let mut state = self.lock();
        state.active = state.active.saturating_sub(1);
        state.reserved = state.reserved.saturating_sub(reserved);
        self.ready.notify_all();
    }

    #[cfg(test)]
    fn with<R>(&self, run: impl FnOnce() -> R) -> R {
        let _permit = self.acquire();
        run()
    }

    fn with_memory<R>(
        &self,
        log_n: u8,
        r: u32,
        available: Option<u64>,
        run: impl FnOnce() -> Result<R>,
    ) -> Result<R> {
        let _permit = self.acquire_memory(log_n, r, available)?;
        run()
    }
}

impl Drop for ScryptPermit<'_> {
    fn drop(&mut self) {
        self.gate.release(self.reserved);
    }
}

static SCRYPT_GATE: OnceLock<ScryptGate> = OnceLock::new();

fn scrypt_gate() -> &'static ScryptGate {
    SCRYPT_GATE.get_or_init(|| ScryptGate::new(SCRYPT_PERMITS))
}

const VERSION: &[u8] = b"age-encryption.org/v1";
const SCRYPT_LABEL: &[u8] = b"age-encryption.org/v1/scrypt";
const FILE_KEY: usize = 16;
const SALT: usize = 16;
const NONCE: usize = 16;
const TAG: usize = 16;
/// A stanza's body is wrapped at 64 columns; a shorter line ends it.
const COLUMNS: usize = 64;
/// The longest header line read: far more than a scrypt stanza needs.
const MAX_LINE: usize = 256;

type FileKey = Zeroizing<[u8; FILE_KEY]>;
/// A scrypt salt; zeroized on drop like the file key, and generated by the system RNG.
type Salt = Zeroizing<[u8; SALT]>;

/// The bytes scrypt with work factor `log_n` (N = 2 to the `log_n`) and block size `r`
/// allocates: 128 · r · N. `None` when that does not fit in a `u64`.
fn scrypt_memory(log_n: u8, r: u32) -> Option<u64> {
    let n = 1u64.checked_shl(u32::from(log_n))?;
    u64::from(r).checked_mul(n)?.checked_mul(128)
}

/// The memory the host must have free to run scrypt at `log_n`: its allocation plus a safety
/// margin (a quarter of it, and at least 16 MiB).
fn scrypt_budget(log_n: u8, r: u32) -> Option<u64> {
    let required = scrypt_memory(log_n, r)?;
    let margin = (required / 4).saturating_add(SCRYPT_MARGIN_BASE);
    required.checked_add(margin)
}

/// Whether the host with `available` bytes free can afford `log_n`; `None` when it cannot say.
fn scrypt_fits(log_n: u8, r: u32, available: Option<u64>) -> bool {
    let Some(budget) = scrypt_budget(log_n, r) else {
        return false;
    };
    available.is_none_or(|available| available >= budget)
}

/// Reads `MemAvailable` from `/proc/meminfo`'s text.
fn parse_meminfo(text: &str) -> Option<u64> {
    text.lines().find_map(|line| {
        let rest = line.strip_prefix("MemAvailable:")?;
        let mut fields = rest.split_whitespace();
        let kb: u64 = fields.next()?.parse().ok()?;
        (fields.next()? == "kB")
            .then(|| kb.checked_mul(1024))
            .flatten()
    })
}

/// Reclaimable inactive file pages from a cgroup's `memory.stat`: `total_inactive_file` on
/// cgroup v1 (which matches the hierarchical usage), else `inactive_file` (cgroup v2).
fn parse_inactive_file(text: &str) -> Option<u64> {
    let mut inactive = None;
    let mut total = None;
    for line in text.lines() {
        let mut fields = line.split_whitespace();
        let (Some(key), Some(value)) = (fields.next(), fields.next()) else {
            continue;
        };
        let Ok(value) = value.parse::<u64>() else {
            continue;
        };
        match key {
            "total_inactive_file" => total = Some(value),
            "inactive_file" => inactive = Some(value),
            _ => {}
        }
    }
    total.or(inactive)
}

/// Available bytes from a cgroup's memory limit, current usage and `memory.stat` (`max` means
/// unlimited). `memory.current`/`memory.usage_in_bytes` include reclaimable page cache, so the
/// inactive file pages are subtracted before comparing with the limit.
fn parse_cgroup_available(limit: &str, usage: &str, memory_stat: &str) -> Option<u64> {
    let limit = limit.trim();
    if limit == "max" {
        return None;
    }
    let limit: u64 = limit.parse().ok()?;
    let usage: u64 = usage.trim().parse().ok()?;
    let reclaimable = parse_inactive_file(memory_stat).unwrap_or(0);
    Some(limit.saturating_sub(usage.saturating_sub(reclaimable)))
}

fn cgroup_available_in(dir: &Path) -> Option<u64> {
    let (limit, usage) = match (
        std::fs::read_to_string(dir.join("memory.max")),
        std::fs::read_to_string(dir.join("memory.current")),
    ) {
        (Ok(limit), Ok(usage)) => (limit, usage),
        _ => (
            std::fs::read_to_string(dir.join("memory.limit_in_bytes")).ok()?,
            std::fs::read_to_string(dir.join("memory.usage_in_bytes")).ok()?,
        ),
    };
    let stat = std::fs::read_to_string(dir.join("memory.stat")).unwrap_or_default();
    parse_cgroup_available(&limit, &usage, &stat)
}

/// The available bytes under the cgroup at `dir`, taking the smallest headroom across the
/// nested cgroup hierarchy: a parent limit applies even when a child is unlimited (`max`).
fn cgroup_available_walking(dir: &Path) -> Option<u64> {
    dir.ancestors().filter_map(cgroup_available_in).min()
}

fn cgroup_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Ok(text) = std::fs::read_to_string("/proc/self/cgroup") {
        for line in text.lines() {
            let mut parts = line.splitn(3, ':');
            let (Some(_), Some(controllers), Some(path)) =
                (parts.next(), parts.next(), parts.next())
            else {
                continue;
            };
            let path = path.trim_start_matches('/');
            if controllers.is_empty() {
                dirs.push(Path::new("/sys/fs/cgroup").join(path));
            } else if controllers.split(',').any(|c| c == "memory") {
                dirs.push(Path::new("/sys/fs/cgroup/memory").join(path));
            }
        }
    }
    // In case `/proc/self/cgroup` is unavailable or the hierarchy is mounted at the default
    // roots; the ancestor walk covers nested limits from here.
    dirs.push(PathBuf::from("/sys/fs/cgroup"));
    dirs.push(PathBuf::from("/sys/fs/cgroup/memory"));
    dirs
}

/// The host's available memory in bytes: `/proc/meminfo` and any cgroup limit (including
/// ancestor limits), whichever is smaller. `None` when neither can be read.
fn available_memory() -> Option<u64> {
    let meminfo = std::fs::read_to_string("/proc/meminfo")
        .ok()
        .and_then(|text| parse_meminfo(&text));
    let cgroup = cgroup_dirs()
        .iter()
        .filter_map(|dir| cgroup_available_walking(dir))
        .min();
    match (meminfo, cgroup) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

fn random(bytes: &mut [u8]) -> Result<()> {
    SystemRandom::new().fill(bytes).map_err(|_| Error::Random)
}

/// HKDF-SHA256 of the file key: 32 bytes for `info`.
fn derive(file_key: &FileKey, salt: &[u8], info: &[u8]) -> Zeroizing<[u8; 32]> {
    struct Len32;
    impl hkdf::KeyType for Len32 {
        fn len(&self) -> usize {
            32
        }
    }
    let mut out = Zeroizing::new([0; 32]);
    // Cannot fail: 32 bytes is far below HKDF-SHA256's limit of 255 × 32.
    hkdf::Salt::new(hkdf::HKDF_SHA256, salt)
        .extract(file_key.as_ref())
        .expand(&[info], Len32)
        .and_then(|okm| okm.fill(out.as_mut()))
        .expect("HKDF output of 32 bytes");
    out
}

fn chacha(key: &[u8; 32]) -> LessSafeKey {
    // Cannot fail: the key has ChaCha20-Poly1305's length.
    LessSafeKey::new(UnboundKey::new(&CHACHA20_POLY1305, key).expect("a 32-byte key"))
}

fn scrypt_budget_message(log_n: u8) -> String {
    let budget = scrypt_budget(log_n, SCRYPT_R).unwrap_or(u64::MAX);
    format!(
        "the scrypt work factor 2^{log_n} needs about {} MiB of memory, more than this host has available",
        budget.div_ceil(1 << 20)
    )
}

fn scrypt_too_costly(log_n: u8) -> Error {
    malformed(&scrypt_budget_message(log_n))
}

fn wrapping_key_within(
    passphrase: &[u8],
    salt: &[u8; SALT],
    log_n: u8,
    available: Option<u64>,
) -> Result<LessSafeKey> {
    scrypt_key(passphrase, salt, log_n, available)
}

/// scrypt of the passphrase at `log_n`, with at most [`SCRYPT_PERMITS`] derivations at once
/// and their scrypt allocations reserved against the host's available memory.
fn scrypt_key(
    passphrase: &[u8],
    salt: &[u8; SALT],
    log_n: u8,
    available: Option<u64>,
) -> Result<LessSafeKey> {
    let mut label = Vec::with_capacity(SCRYPT_LABEL.len() + SALT);
    label.extend_from_slice(SCRYPT_LABEL);
    label.extend_from_slice(salt);
    let params = scrypt::Params::new(log_n, SCRYPT_R, SCRYPT_P)
        .map_err(|_| malformed("bad scrypt work factor"))?;
    let mut key = Zeroizing::new([0; 32]);
    scrypt_gate().with_memory(log_n, SCRYPT_R, available, || {
        scrypt::scrypt(passphrase, &label, &params, key.as_mut())
            .map_err(|_| malformed("bad scrypt output length"))
    })?;
    Ok(chacha(&key))
}

/// The work factor a new file is sealed with: the requested one, or the highest at most that
/// fits this host, never below [`MIN_SEAL_LOG_N`] (and sealing fails if even that does not fit).
/// Reading untrusted input still enforces [`scrypt_fits`] in `open_header_within`.
fn sealing_log_n(requested: u8, available: Option<u64>) -> u8 {
    let mut log_n = requested.clamp(MIN_SEAL_LOG_N, MAX_LOG_N);
    while log_n > MIN_SEAL_LOG_N && !scrypt_fits(log_n, SCRYPT_R, available) {
        log_n -= 1;
    }
    log_n
}

fn malformed(why: &str) -> Error {
    Error::NotAge(why.to_owned())
}

/// The header of a new file and the file key it wraps.
fn seal_header(passphrase: &[u8], log_n: u8) -> Result<(Vec<u8>, FileKey)> {
    seal_header_within(passphrase, log_n, available_memory())
}

fn seal_header_within(
    passphrase: &[u8],
    log_n: u8,
    available: Option<u64>,
) -> Result<(Vec<u8>, FileKey)> {
    let log_n = sealing_log_n(log_n, available);
    if !scrypt_fits(log_n, SCRYPT_R, available) {
        return Err(malformed(&format!(
            "cannot seal the file: {}",
            scrypt_budget_message(log_n)
        )));
    }
    let mut file_key = FileKey::default();
    random(file_key.as_mut())?;
    let mut salt = Salt::default();
    random(salt.as_mut())?;
    let mut body = file_key.to_vec();
    scrypt_key(passphrase, &salt, log_n, available)?
        .seal_in_place_append_tag(
            aead::Nonce::assume_unique_for_key([0; 12]),
            Aad::empty(),
            &mut body,
        )
        .map_err(|_| malformed("cannot wrap the file key"))?;
    let mut header = Vec::with_capacity(160);
    header.extend_from_slice(VERSION);
    // Writes to a Vec cannot fail.
    let _ = write!(
        header,
        "\n-> scrypt {} {log_n}\n{}\n---",
        BASE64_NOPAD.encode(salt.as_ref()),
        BASE64_NOPAD.encode(&body)
    );
    let mac = hmac::sign(&header_key(&file_key), &header);
    header.push(b' ');
    header.extend_from_slice(BASE64_NOPAD.encode(mac.as_ref()).as_bytes());
    header.push(b'\n');
    Ok((header, file_key))
}

fn header_key(file_key: &FileKey) -> hmac::Key {
    hmac::Key::new(hmac::HMAC_SHA256, derive(file_key, &[], b"header").as_ref())
}

/// Reads and checks the header, then unwraps the file key with `passphrase`.
fn open_header(input: &mut impl BufRead, passphrase: &[u8]) -> Result<FileKey> {
    open_header_within(input, passphrase, available_memory())
}

fn open_header_within(
    input: &mut impl BufRead,
    passphrase: &[u8],
    available: Option<u64>,
) -> Result<FileKey> {
    let mut header = Vec::with_capacity(160);
    if line(input, &mut header)? != VERSION {
        return Err(malformed("not an age file"));
    }
    let stanza = line(input, &mut header)?;
    let args: Vec<&[u8]> = stanza
        .strip_prefix(b"-> ")
        .ok_or_else(|| malformed("no recipient"))?
        .split(|&b| b == b' ')
        .collect();
    let [b"scrypt", salt, log_n] = args.as_slice() else {
        return Err(malformed("not encrypted with a passphrase"));
    };
    let salt: [u8; SALT] = decode(salt)?
        .try_into()
        .map_err(|_| malformed("bad scrypt salt"))?;
    let log_n = std::str::from_utf8(log_n)
        .ok()
        .filter(|n| !n.starts_with('0'))
        .and_then(|n| n.parse::<u8>().ok())
        .filter(|n| (1..=MAX_LOG_N).contains(n))
        .ok_or_else(|| malformed("bad or too costly scrypt work factor"))?;
    let mut body = decode(&line(input, &mut header)?)?;
    if body.len() != FILE_KEY + TAG {
        return Err(malformed("bad scrypt stanza body"));
    }
    // The MAC covers the header up to and including `---`, without the space after it.
    let covered = header.len() + 3;
    let mac = line(input, &mut header)?;
    let Some(mac) = mac.strip_prefix(b"--- ") else {
        return Err(malformed("more than one recipient"));
    };
    let mac = decode(mac)?;
    header.truncate(covered);
    let file_key = wrapping_key_within(passphrase, &salt, log_n, available)?
        .open_in_place(
            aead::Nonce::assume_unique_for_key([0; 12]),
            Aad::empty(),
            &mut body,
        )
        .map_err(|_| Error::Passphrase)
        .map(|key| {
            let mut file_key = FileKey::default();
            file_key.copy_from_slice(key);
            file_key
        })?;
    body.fill(0);
    hmac::verify(&header_key(&file_key), &header, &mac)
        .map_err(|_| malformed("the header was altered"))?;
    Ok(file_key)
}

/// One header line, without its newline; the raw line, newline included, is added to `header`.
fn line(input: &mut impl BufRead, header: &mut Vec<u8>) -> Result<Vec<u8>> {
    let mut line = Vec::new();
    let read = io::Read::take(&mut *input, MAX_LINE as u64)
        .read_until(b'\n', &mut line)
        .map_err(|source| Error::Io {
            what: "the encrypted file".to_owned(),
            source,
        })?;
    if read == 0 || line.pop() != Some(b'\n') {
        return Err(malformed("truncated or overlong header"));
    }
    header.extend_from_slice(&line);
    header.push(b'\n');
    Ok(line)
}

fn decode(text: &[u8]) -> Result<Vec<u8>> {
    if text.len() >= COLUMNS {
        return Err(malformed("overlong header field"));
    }
    BASE64_NOPAD
        .decode(text)
        .map_err(|_| malformed("bad base64 in the header"))
}

fn io_error(error: Error) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, error)
}

#[cfg(test)]
mod tests;
