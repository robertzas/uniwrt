//! Speed tests over the scripted gateway, whose script answers as a 100/20 Mbit/s line would:
//! 12 ms idle, more under load unless SQM shapes it.

use std::{fmt::Write as _, time::Duration};

use serde_json::json;
use uniwrt_model::{
    job::{Job, JobErrorCode, JobState, StepName, StepState},
    node::{NodeMode, NodeRole},
    speed::Grade,
};
use uniwrt_store::{NodeRepo as _, SpeedTestRepo as _};

use super::SpeedTestRequest;
use crate::{
    Error,
    apply::tests::fleet::{Fleet, fleet, output},
    testing::states,
};

const GW: (NodeRole, &str) = (NodeRole::Gateway, "192.168.1.1");

/// The script's output for `phase`: `kbps` on the loaded counter, replies of `loaded_ms`.
fn phase(phase: &str, kbps: u64, loaded_ms: f64) -> String {
    let mut out = String::new();
    if phase == "idle" {
        for i in 0..10 {
            let _ = writeln!(out, "{{\"rtt\":{}}}", 12.0 + f64::from(i % 3) * 0.1);
        }
        return out;
    }
    let per_s = kbps * 1000 / 8;
    for i in 0..=12u64 {
        let (rx, tx) = if phase == "down" {
            (i * per_s, 0)
        } else {
            (0, i * per_s)
        };
        let _ = writeln!(out, "{}", json!({"t": 5000 + i * 100, "rx": rx, "tx": tx}));
    }
    for _ in 0..12 {
        let _ = writeln!(out, "{{\"rtt\":{loaded_ms}}}");
    }
    out
}

fn line(fleet: &Fleet, wan_up: bool) {
    let fake = fleet.fake(0);
    *fake.collect_hook.lock().unwrap() = Some(Box::new(move |_, collected| {
        if !wan_up {
            return;
        }
        collected["sets"]["interfaces"]["dump"]["interface"]
            .as_array_mut()
            .unwrap()
            .push(json!({
                "interface": "wan", "up": true, "pending": false, "available": true,
                "autostart": true, "dynamic": false, "uptime": 10, "l3_device": "eth1.201",
                "proto": "dhcp", "device": "eth1.201",
                "ipv4-address": [{"address": "203.0.113.10", "mask": 24}],
                "ipv6-address": [], "ipv6-prefix": [], "ipv6-prefix-assignment": [],
                "route": [{"target": "0.0.0.0", "mask": 0, "nexthop": "203.0.113.1"}],
                "dns-server": [], "dns-search": [], "neighbors": [], "data": {},
            }));
    }));
    *fake.exec_hook.lock().unwrap() = Some(Box::new(|_, argv| {
        if argv[..3] != ["sh", "-s", "--"] {
            return None;
        }
        assert_eq!(argv[4], "eth1.201", "measured on the WAN's device");
        let bypass = argv[7] == "1";
        // Shaped, the queue stays short; the line alone bloats.
        let loaded = if bypass { 180.0 } else { 14.0 };
        Some(output(
            0,
            &match argv[3].as_str() {
                "idle" => phase("idle", 0, 0.0),
                "down" => phase("down", 100_000, loaded),
                _ => phase("up", 20_000, loaded),
            },
        ))
    }));
}

async fn run(fleet: &Fleet, bypass_sqm: bool) -> Job {
    let mut updates = fleet.jobs.subscribe();
    let started = fleet
        .jobs
        .speed_test(SpeedTestRequest { bypass_sqm }, None)
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let job = updates.recv().await.unwrap();
            if job.id == started.id && job.state != JobState::Running {
                return (*job).clone();
            }
        }
    })
    .await
    .expect("the test ends")
}

#[tokio::test]
async fn a_speed_test_measures_the_line_and_keeps_the_result() {
    let fleet = fleet(&[GW]).await;
    line(&fleet, true);
    let job = run(&fleet, false).await;
    assert_eq!(job.state, JobState::Succeeded, "{:?}", job.error);
    assert!(
        states(&job)
            .iter()
            .all(|(_, state)| *state == StepState::Done)
    );
    let detail = |name| {
        job.steps
            .iter()
            .find(|s| s.name == name)
            .and_then(|s| s.detail.clone())
            .unwrap()
    };
    assert_eq!(detail(StepName::Idle), "12.1 ms");
    assert_eq!(
        detail(StepName::Download),
        "100.0 Mbit/s, 14.0 ms under load"
    );
    let tests = fleet.store.speed_tests(10).await.unwrap();
    assert_eq!(tests.len(), 1);
    let test = &tests[0];
    assert_eq!(
        (
            test.download_kbps,
            test.upload_kbps,
            test.idle_us,
            test.download_us
        ),
        (100_000, 20_000, 12_100, 14_000)
    );
    assert_eq!(
        (test.grade, test.bypassed, test.job),
        (Grade::APlus, false, job.id)
    );

    // The line alone, SQM stopped: bloated.
    let job = run(&fleet, true).await;
    assert_eq!(job.state, JobState::Succeeded, "{:?}", job.error);
    let tests = fleet.store.speed_tests(10).await.unwrap();
    assert_eq!((tests[0].grade, tests[0].bypassed), (Grade::C, true));
}

#[test]
fn the_idle_phase_pings_with_busybox_s_whole_second_interval() {
    use std::{fs, os::unix::fs::PermissionsExt as _, process::Command};

    let root = tempfile::tempdir().unwrap();
    let bin = root.path().join("bin");
    fs::create_dir_all(&bin).unwrap();
    let calls = root.path().join("ping.calls");
    let write = |name: &str, body: &str| {
        let path = bin.join(name);
        fs::write(&path, body).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    };
    // BusyBox ping rejects a fractional -i and prints one RTT line per reply.
    write(
        "ping",
        "#!/bin/sh\necho \"$*\" >>\"$PING_CALLS\"\n\
         while [ $# -gt 0 ]; do\n\
         \tif [ \"$1\" = -i ]; then\n\
         \t\tcase $2 in *.*) echo \"ping: invalid number '$2'\" >&2; exit 1 ;; esac\n\
         \tfi\n\
         \tshift\n\
         done\n\
         printf '64 bytes from 1.1.1.1: icmp_seq=1 ttl=57 time=12.3 ms\\n'\n\
         printf '64 bytes from 1.1.1.1: icmp_seq=2 ttl=57 time=12.4 ms\\n'\n",
    );
    write("uclient-fetch", "#!/bin/sh\nexit 0\n");
    let script = root.path().join("speedtest.sh");
    let text = include_str!("../../../../node-agent/speedtest.sh").replace(
        "work=/var/run/uniwrt-speedtest",
        &format!("work={}", root.path().join("work").display()),
    );
    fs::write(&script, text).unwrap();
    let output = Command::new("sh")
        .arg(&script)
        .args(["idle", "lo", "2", "4", "0", "-", "1.1.1.1"])
        .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
        .env("PING_CALLS", &calls)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(stdout.lines().count(), 2, "{stdout}");
    assert!(stdout.contains("{\"rtt\":12.3}"), "{stdout}");
    let calls = fs::read_to_string(&calls).unwrap();
    assert!(calls.contains("-i 1"), "{calls}");
    assert!(!calls.contains("-i 0."), "{calls}");
}

#[test]
fn load_workers_back_off_on_failed_transfers() {
    use std::{fs, os::unix::fs::PermissionsExt as _, process::Command};

    let root = tempfile::tempdir().unwrap();
    let bin = root.path().join("bin");
    fs::create_dir_all(&bin).unwrap();
    let calls = root.path().join("fetch.calls");
    let write = |name: &str, body: &str| {
        let path = bin.join(name);
        fs::write(&path, body).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    };
    write(
        "uclient-fetch",
        "#!/bin/sh\necho call >>\"$FETCH_CALLS\"\nexit 1\n",
    );
    write("ping", "#!/bin/sh\necho '64 bytes time=1.0 ms'\n");
    let script = root.path().join("speedtest.sh");
    let text = include_str!("../../../../node-agent/speedtest.sh").replace(
        "work=/var/run/uniwrt-speedtest",
        &format!("work={}", root.path().join("work").display()),
    );
    fs::write(&script, text).unwrap();
    let output = Command::new("sh")
        .arg(&script)
        .args([
            "down",
            "lo",
            "1",
            "2",
            "0",
            "http://example.invalid/",
            "1.1.1.1",
        ])
        .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
        .env("FETCH_CALLS", &calls)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let calls = fs::read_to_string(&calls).unwrap();
    let count = calls.lines().count();
    assert!(
        count <= 6,
        "two workers each backed off for a second: {count} fetch attempts"
    );
}

#[test]
fn cleanup_terminates_transfers_when_the_script_stops() {
    use std::{
        fs,
        os::unix::fs::PermissionsExt as _,
        process::{Command, Stdio},
        time::{Duration, Instant},
    };

    let root = tempfile::tempdir().unwrap();
    let bin = root.path().join("bin");
    fs::create_dir_all(&bin).unwrap();
    let pids = root.path().join("fetch.pids");
    let write = |name: &str, body: &str| {
        let path = bin.join(name);
        fs::write(&path, body).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    };
    write(
        "uclient-fetch",
        "#!/bin/sh\necho $$ >>\"$FETCH_PIDS\"\nexec sleep 30\n",
    );
    write("ping", "#!/bin/sh\nsleep 30\n");
    let script = root.path().join("speedtest.sh");
    let text = include_str!("../../../../node-agent/speedtest.sh").replace(
        "work=/var/run/uniwrt-speedtest",
        &format!("work={}", root.path().join("work").display()),
    );
    fs::write(&script, text).unwrap();
    let mut child = Command::new("sh")
        .arg(&script)
        .args([
            "down",
            "lo",
            "5",
            "2",
            "0",
            "http://example.invalid/",
            "1.1.1.1",
        ])
        .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
        .env("FETCH_PIDS", &pids)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let start = Instant::now();
    loop {
        if fs::read_to_string(&pids).is_ok_and(|text| text.lines().count() >= 2) {
            break;
        }
        assert!(
            start.elapsed() < Duration::from_secs(3),
            "no transfer started"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
    let status = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .unwrap();
    assert!(status.success());
    loop {
        if child.try_wait().unwrap().is_some() {
            break;
        }
        assert!(
            start.elapsed() < Duration::from_secs(3),
            "the script did not stop"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
    let pids = fs::read_to_string(&pids).unwrap();
    let alive = |pid: &str| {
        fs::read_to_string(format!("/proc/{pid}/status"))
            .is_ok_and(|status| !status.lines().any(|line| line == "State:\tZ (zombie)"))
    };
    let deadline = Instant::now() + Duration::from_secs(2);
    while pids.lines().any(alive) {
        assert!(
            Instant::now() < deadline,
            "a transfer outlived the script: {pids}"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[tokio::test]
async fn a_speed_test_needs_the_wan_up_and_a_managed_gateway_to_bypass_sqm() {
    let fleet = fleet(&[GW]).await;
    line(&fleet, false);
    let job = run(&fleet, false).await;
    assert_eq!(job.state, JobState::Failed);
    assert_eq!(job.error.unwrap().code, JobErrorCode::NoInternet);
    assert_eq!(fleet.store.speed_tests(10).await.unwrap(), []);

    let id = fleet.nodes[0].0.id;
    fleet
        .store
        .set_node_mode(id, NodeMode::Observe)
        .await
        .unwrap();
    assert!(matches!(
        fleet.jobs.speed_test(SpeedTestRequest { bypass_sqm: true }, None).await,
        Err(Error::Observed(node)) if node == id
    ));
}
