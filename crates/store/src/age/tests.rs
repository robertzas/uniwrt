use std::io::{Read as _, Write as _};

use super::{CHUNK_FOR_TESTS as CHUNK, Decryptor, Encryptor};
use crate::Error;

/// The lowest work factor a seal may use: the format is the same, only scrypt's cost differs.
const LOG_N: u8 = super::MIN_SEAL_LOG_N;

fn encrypt(plain: &[u8], passphrase: &str) -> Vec<u8> {
    let mut age = Encryptor::new(Vec::new(), passphrase.as_bytes(), LOG_N).unwrap();
    // Uneven writes cross the chunk boundaries anywhere.
    for part in plain.chunks(7_777) {
        age.write_all(part).unwrap();
    }
    age.finish().unwrap()
}

fn decrypt(file: &[u8], passphrase: &str) -> std::io::Result<Vec<u8>> {
    let mut age = Decryptor::new(file, passphrase.as_bytes()).map_err(std::io::Error::other)?;
    let mut plain = Vec::new();
    age.read_to_end(&mut plain)?;
    Ok(plain)
}

fn data(len: usize) -> Vec<u8> {
    (0..len)
        .map(|i| u8::try_from(i * 31 % 251).unwrap())
        .collect()
}

#[test]
fn files_of_any_length_round_trip() {
    for len in [0, 1, CHUNK - 1, CHUNK, CHUNK + 1, 3 * CHUNK, 3 * CHUNK + 5] {
        let plain = data(len);
        let file = encrypt(&plain, "correct horse");
        let chunks = len.div_ceil(CHUNK).max(1);
        assert!(file.len() > len + 16 * chunks, "{len}");
        assert_eq!(decrypt(&file, "correct horse").unwrap(), plain, "{len}");
    }
}

#[test]
fn the_header_is_age_s_scrypt_stanza() {
    let file = encrypt(b"x", "pass");
    let text = String::from_utf8_lossy(&file);
    let mut lines = text.lines();
    assert_eq!(lines.next(), Some("age-encryption.org/v1"));
    let stanza: Vec<_> = lines.next().unwrap().split(' ').collect();
    assert_eq!(stanza[..2], ["->", "scrypt"]);
    assert_eq!(stanza[2].len(), 22);
    assert_eq!(stanza[3].parse::<u8>().unwrap(), LOG_N);
    assert_eq!(lines.next().unwrap().len(), 43);
    assert!(lines.next().unwrap().starts_with("--- "));
    // Two files of the same plaintext share nothing.
    assert_ne!(encrypt(b"x", "pass")[..60], file[..60]);
}

#[test]
fn a_wrong_passphrase_is_told_apart_from_a_bad_file() {
    let file = encrypt(b"secret", "right");
    assert!(matches!(
        Decryptor::new(file.as_slice(), b"wrong"),
        Err(Error::Passphrase)
    ));
    for bad in [
        &b"hello"[..],
        b"",
        b"age-encryption.org/v1\n-> X25519 abc\nxyz\n--- abc\n",
    ] {
        assert!(
            matches!(Decryptor::new(bad, b"x"), Err(Error::NotAge(_))),
            "{:?}",
            String::from_utf8_lossy(bad)
        );
    }
    // A costlier work factor than a small controller affords.
    let text = String::from_utf8(file[..file.len() - 16 - 6 - 16].to_vec()).unwrap();
    let costly = text.replacen(&format!(" {LOG_N}\n"), " 21\n", 1);
    assert!(matches!(
        Decryptor::new(costly.as_bytes(), b"right"),
        Err(Error::NotAge(why)) if why.contains("work factor")
    ));
}

#[test]
fn an_altered_header_fails_its_mac() {
    let mut file = encrypt(b"secret", "pass");
    let at = file.windows(4).position(|w| w == b"--- ").unwrap() + 4;
    file[at] = if file[at] == b'A' { b'B' } else { b'A' };
    assert!(matches!(
        Decryptor::new(file.as_slice(), b"pass"),
        Err(Error::NotAge(_))
    ));
}

#[test]
fn a_truncated_or_altered_payload_fails() {
    let plain = data(2 * CHUNK);
    let file = encrypt(&plain, "pass");
    // Cut at the end of the first chunk: it was sealed as not the last.
    let header = file.len() - (2 * CHUNK + 32);
    assert!(decrypt(&file[..header + CHUNK + 16], "pass").is_err());
    assert!(decrypt(&file[..file.len() - 1], "pass").is_err());
    let mut altered = file.clone();
    altered[header + 100] ^= 1;
    assert!(decrypt(&altered, "pass").is_err());
    let mut longer = file;
    longer.push(0);
    assert!(decrypt(&longer, "pass").is_err());
}

/// Written by age 1.3.2 (`age -p`, passphrase `uniwrt`, plaintext `hello from age\n`): this reads
/// what age writes. That age reads what this writes was checked with `age -d` (D-129).
#[test]
fn a_file_written_by_age_opens() {
    let file = include_bytes!("testdata/hello.age");
    assert_eq!(decrypt(file, "uniwrt").unwrap(), b"hello from age\n");
}

#[test]
fn the_scrypt_memory_budget_leaves_a_safety_margin() {
    use super::{scrypt_budget, scrypt_fits, scrypt_memory};
    assert_eq!(scrypt_memory(18, 8), Some(256 << 20));
    assert_eq!(scrypt_memory(20, 8), Some(1 << 30));
    assert_eq!(scrypt_memory(21, 8), Some(2 << 30));
    let budget = scrypt_budget(20, 8).unwrap();
    assert_eq!(budget, (1 << 30) + (1 << 28) + (16 << 20));
    assert!(!scrypt_fits(20, 8, Some(1 << 30)));
    assert!(!scrypt_fits(20, 8, Some(budget - 1)));
    assert!(scrypt_fits(20, 8, Some(budget)));
    // With a quarter GiB free, a 256 MiB scrypt would nearly fill it.
    assert!(!scrypt_fits(18, 8, Some(300 << 20)));
    assert!(scrypt_fits(18, 8, Some(512 << 20)));
    // Unknown memory keeps the old maximum readable; a cheap work factor always fits.
    assert!(scrypt_fits(20, 8, None));
    assert!(scrypt_fits(4, 8, Some(20 << 20)));
    assert!(!scrypt_fits(4, 8, Some(16 << 20)));
}

#[test]
fn memory_sources_are_parsed_from_meminfo_and_cgroup_files() {
    use super::{parse_cgroup_available, parse_inactive_file, parse_meminfo};
    let meminfo = "MemTotal:        1024 kB\nMemFree:          100 kB\nMemAvailable:     512 kB\n";
    assert_eq!(parse_meminfo(meminfo), Some(512 << 10));
    assert_eq!(parse_meminfo("MemTotal: 1 kB\n"), None);
    assert_eq!(parse_meminfo("MemAvailable: not-a-number kB\n"), None);
    assert_eq!(
        parse_cgroup_available("1048576\n", "262144\n", ""),
        Some(786_432)
    );
    assert_eq!(parse_cgroup_available("max\n", "262144\n", ""), None);
    // A limit under current usage leaves nothing, not a negative number.
    assert_eq!(parse_cgroup_available("100\n", "200\n", ""), Some(0));
    // Reclaimable inactive file cache counts as available: a 512 MiB container with 460 MiB
    // current usage of which 200 MiB is inactive file cache still has 252 MiB free.
    let limit = 512 << 20;
    let usage = 460 << 20;
    let stat = format!(
        "anon 260000000\ninactive_file {}\nfile 200000000\n",
        200 << 20
    );
    assert_eq!(
        parse_cgroup_available(&limit.to_string(), &usage.to_string(), &stat),
        Some(252 << 20)
    );
    // Cgroup v1 names the hierarchical counter total_inactive_file; prefer it to inactive_file.
    let v1 = "inactive_file 10\ntotal_inactive_file 300\n";
    assert_eq!(parse_inactive_file(v1), Some(300));
    assert_eq!(parse_inactive_file("inactive_file 42\n"), Some(42));
    assert_eq!(parse_inactive_file("cache 99\n"), None);
}

#[test]
fn cgroup_headroom_walks_ancestors_and_subtracts_reclaimable_cache() {
    use super::{cgroup_available_in, cgroup_available_walking};
    let root = tempfile::tempdir().unwrap();
    let parent = root.path().join("parent");
    let leaf = parent.join("leaf");
    std::fs::create_dir_all(&leaf).unwrap();
    // The leaf is unlimited; its parent has a 512 MiB limit with 460 MiB usage, 200 MiB of
    // which is inactive file cache. Only walking ancestors finds the parent's limit.
    std::fs::write(parent.join("memory.max"), (512u64 << 20).to_string()).unwrap();
    std::fs::write(parent.join("memory.current"), (460u64 << 20).to_string()).unwrap();
    std::fs::write(
        parent.join("memory.stat"),
        format!("inactive_file {}\n", 200u64 << 20),
    )
    .unwrap();
    std::fs::write(leaf.join("memory.max"), "max\n").unwrap();
    std::fs::write(leaf.join("memory.current"), (100u64 << 20).to_string()).unwrap();
    std::fs::write(leaf.join("memory.stat"), "inactive_file 0\n").unwrap();
    assert_eq!(cgroup_available_in(&leaf), None);
    assert_eq!(cgroup_available_walking(&leaf), Some(252 << 20));

    // A stricter child limit wins over the parent's.
    std::fs::write(leaf.join("memory.max"), (200u64 << 20).to_string()).unwrap();
    std::fs::write(leaf.join("memory.current"), "0\n").unwrap();
    assert_eq!(cgroup_available_walking(&leaf), Some(200 << 20));

    // Cgroup v1's files and total_inactive_file work too.
    let v1 = root.path().join("memory-v1/child");
    std::fs::create_dir_all(&v1).unwrap();
    std::fs::write(v1.join("memory.limit_in_bytes"), (1u64 << 30).to_string()).unwrap();
    std::fs::write(v1.join("memory.usage_in_bytes"), (900u64 << 20).to_string()).unwrap();
    std::fs::write(
        v1.join("memory.stat"),
        format!("total_inactive_file {}\n", 600u64 << 20),
    )
    .unwrap();
    assert_eq!(cgroup_available_in(&v1), Some(724 << 20));
}

#[test]
fn an_over_budget_crafted_header_is_refused_before_allocating() {
    use std::io::Cursor;

    use super::open_header_within;
    let file = encrypt(b"secret", "right");
    // Claim the maximum work factor (2^20, ~1 GiB) on a tiny file, then offer a host with
    // only 64 MiB free: the header is refused without ever calling scrypt.
    let crafted = String::from_utf8_lossy(&file).replacen(&format!(" {LOG_N}\n"), " 20\n", 1);
    let started = std::time::Instant::now();
    let result = open_header_within(
        &mut Cursor::new(crafted.as_bytes()),
        b"right",
        Some(64 << 20),
    );
    assert!(
        matches!(&result, Err(Error::NotAge(why)) if why.contains("scrypt work factor") && why.contains("memory")),
        "{result:?}"
    );
    assert!(started.elapsed() < std::time::Duration::from_secs(1));
}

#[test]
fn writing_on_a_small_host_lowers_the_work_factor_and_opens_again() {
    use std::io::Cursor;

    use super::{LOG_N, MIN_SEAL_LOG_N, open_header_within, seal_header_within, sealing_log_n};
    // A 256 MB router has less than the 336 MiB budget of age's default 2^18; sealing picks
    // the highest factor that fits (2^17, 176 MiB) instead of failing the backup or export.
    let available = Some(256 << 20);
    assert_eq!(sealing_log_n(LOG_N, available), 17);
    let (header, _key) = seal_header_within(b"right", LOG_N, available).expect("sealing fits");
    let text = String::from_utf8_lossy(&header);
    assert!(text.lines().nth(1).unwrap().ends_with(" 17"), "{text}");
    open_header_within(&mut Cursor::new(header.as_slice()), b"right", available)
        .expect("the lowered factor opens on the same host");

    // Reading an untrusted header that asks for 2^18 on the same host is still refused.
    let (good, _) = seal_header_within(b"right", MIN_SEAL_LOG_N, available).unwrap();
    let crafted =
        String::from_utf8_lossy(&good).replacen(&format!(" {MIN_SEAL_LOG_N}\n"), " 18\n", 1);
    let refused = open_header_within(&mut Cursor::new(crafted.as_bytes()), b"right", available);
    assert!(
        matches!(&refused, Err(Error::NotAge(why)) if why.contains("scrypt work factor") && why.contains("memory")),
        "{refused:?}"
    );
}

#[test]
fn sealing_never_goes_below_the_work_factor_floor() {
    use std::io::Cursor;

    use super::{
        LOG_N, MIN_SEAL_LOG_N, open_header_within, scrypt_budget, seal_header_within, sealing_log_n,
    };
    // A low request is raised to the floor instead of emitting a trivially weak header.
    let roomy = Some(1 << 30);
    assert_eq!(sealing_log_n(1, roomy), MIN_SEAL_LOG_N);
    assert_eq!(
        sealing_log_n(MIN_SEAL_LOG_N.saturating_sub(1), roomy),
        MIN_SEAL_LOG_N
    );

    // Below even the floor's budget, sealing fails clearly instead of emitting log_n = 1.
    let too_small = Some(scrypt_budget(MIN_SEAL_LOG_N, super::SCRYPT_R).unwrap() - 1);
    assert_eq!(sealing_log_n(LOG_N, too_small), MIN_SEAL_LOG_N);
    let refused = seal_header_within(b"right", LOG_N, too_small);
    assert!(
        matches!(&refused, Err(Error::NotAge(why)) if why.contains("cannot seal") && why.contains("work factor") && why.contains("memory")),
        "{refused:?}"
    );
    // The floor itself still works and opens on a host with exactly its budget.
    let floor = Some(scrypt_budget(MIN_SEAL_LOG_N, super::SCRYPT_R).unwrap());
    let (header, _) = seal_header_within(b"right", 1, floor).expect("the floor fits");
    let text = String::from_utf8_lossy(&header);
    assert!(
        text.lines()
            .nth(1)
            .unwrap()
            .ends_with(&format!(" {MIN_SEAL_LOG_N}")),
        "{text}"
    );
    open_header_within(&mut Cursor::new(header.as_slice()), b"right", floor)
        .expect("the floor opens on the same host");
}

#[test]
fn scrypt_derivations_reserve_memory_under_the_gate() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    use super::{ScryptGate, scrypt_budget};

    let run = |available: Option<u64>| {
        let gate = Arc::new(ScryptGate::new(2));
        let active = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let threads: Vec<_> = (0..4)
            .map(|_| {
                let (gate, active, peak) =
                    (Arc::clone(&gate), Arc::clone(&active), Arc::clone(&peak));
                std::thread::spawn(move || {
                    gate.with_memory(17, 8, available, || {
                        let now = active.fetch_add(1, Ordering::SeqCst) + 1;
                        peak.fetch_max(now, Ordering::SeqCst);
                        std::thread::sleep(std::time::Duration::from_millis(20));
                        active.fetch_sub(1, Ordering::SeqCst);
                        Ok(())
                    })
                    .unwrap();
                })
            })
            .collect();
        for thread in threads {
            thread.join().unwrap();
        }
        peak.load(Ordering::SeqCst)
    };
    // 2^17 reserves 128 MiB; its budget is 176 MiB. With 300 MiB free only one fits at a time
    // even though two permits exist, while 512 MiB allows both permits.
    assert!(2 * scrypt_budget(17, 8).unwrap() > 300 << 20);
    assert_eq!(run(Some(300 << 20)), 1);
    assert_eq!(run(Some(512 << 20)), 2);
}

#[test]
fn scrypt_derivations_are_bounded_to_the_shared_permits() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    use super::{SCRYPT_PERMITS, ScryptGate};
    let gate = Arc::new(ScryptGate::new(SCRYPT_PERMITS));
    let active = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let threads: Vec<_> = (0..6)
        .map(|_| {
            let (gate, active, peak) = (Arc::clone(&gate), Arc::clone(&active), Arc::clone(&peak));
            std::thread::spawn(move || {
                gate.with(|| {
                    let now = active.fetch_add(1, Ordering::SeqCst) + 1;
                    peak.fetch_max(now, Ordering::SeqCst);
                    std::thread::sleep(std::time::Duration::from_millis(20));
                    active.fetch_sub(1, Ordering::SeqCst);
                });
            })
        })
        .collect();
    for thread in threads {
        thread.join().unwrap();
    }
    assert_eq!(peak.load(Ordering::SeqCst), SCRYPT_PERMITS);
    assert_eq!(active.load(Ordering::SeqCst), 0);
}
