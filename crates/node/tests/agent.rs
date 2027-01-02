//! The node agent on real OpenWrt (TESTING.md, Agent): installing the bundle, the ops in both
//! loop modes, collect sets parsed into facts, and the pushes of the event loop. Ignored by default: `just test-agent` boots
//! an OpenWrt rootfs container per release with procd, so ubus, netifd and logd run, and runs
//! these against it with `UNIWRT_NODE=<host:port>`, `UNIWRT_NODE_PASSWORD` and
//! `UNIWRT_NODE_RELEASE`.

// Test code throughout: clippy.toml allows unwrap in tests, but not in their helpers.
#![allow(clippy::unwrap_used)]

mod openwrt;

use std::{
    env,
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};

use openwrt::{adopt, link, next_push, run};
use uniwrt_core::{Clock as _, SystemClock};
use uniwrt_model::{
    blocklists::header,
    event::NodeEvent,
    facts::{DeviceKind, NodeFacts, PackageManager},
    log::Severity,
    site::blocking::{BLOCKLIST_FILE, CONF_DIR, CONF_DIR_OPTION},
};
use uniwrt_node::{
    AgentLaunch, Bundle, Error, NodeLink as _, Output,
    events::Push,
    facts,
    proto::ops::{
        Collect, Exec, LogFollow, LogMode, Ping, ReadFile, Scan, Set, SetInterval, Subscribe,
        Topic, Ubus, Unsubscribe, code,
    },
};

const LONG: Duration = Duration::from_secs(20);

static NEXT_PATH: AtomicU64 = AtomicU64::new(0);

/// A remote path unique to this test process and call: tests share one container and run one
/// at a time (`scripts/test-agent.sh`).
fn remote_test_path(label: &str) -> String {
    format!(
        "/var/run/uniwrt-test-{label}-{}-{}",
        std::process::id(),
        NEXT_PATH.fetch_add(1, Ordering::Relaxed)
    )
}

fn release() -> String {
    env::var("UNIWRT_NODE_RELEASE").expect("UNIWRT_NODE_RELEASE")
}

/// The 25.12 rootfs has ucode-mod-uloop and the 24.10 one has not (24.10 images with Wi-Fi
/// have it, through hostapd), so 24.10 tests the synchronous mode.
fn has_event_loop() -> bool {
    !release().starts_with("24.")
}

/// Whether `pid` no longer exists in the node container.
async fn child_gone(session: &uniwrt_node::Session, pid: &str) -> bool {
    let request = uniwrt_node::ExecRequest::new([
        "sh",
        "-c",
        &format!("kill -0 {pid} 2>/dev/null || echo gone"),
    ]);
    session
        .exec(&request)
        .await
        .is_ok_and(|out| String::from_utf8_lossy(&out.stdout) == "gone\n")
}

fn remote_code<T: std::fmt::Debug>(result: Result<T, Error>) -> String {
    match result {
        Err(Error::Remote { code, .. }) => code,
        other => panic!("expected an agent error, got {other:?}"),
    }
}

#[tokio::test]
#[ignore = "needs an OpenWrt container booted with procd: just test-agent"]
async fn the_bundle_installs_by_hash_and_its_agent_says_hello() {
    let (session, node) = adopt().await;
    let bundle = Bundle::get();
    bundle.ensure(&session).await.unwrap();
    assert!(!bundle.ensure(&session).await.unwrap(), "installed already");
    let version = run(&session, &["cat", "/var/run/uniwrt/agent/VERSION"]).await;
    assert_eq!(version.trim(), bundle.hash());
    let mode = run(&session, &["ls", "-ld", "/var/run/uniwrt"]).await;
    assert!(mode.starts_with("drwx------"), "{mode}");

    // Another version on the node is replaced.
    run(
        &session,
        &["sh", "-c", "echo stale >/var/run/uniwrt/agent/VERSION"],
    )
    .await;
    assert!(bundle.ensure(&session).await.unwrap());

    let (link, hello) = link(&node, AgentLaunch::Bundle).await;
    assert_eq!(hello.agent, bundle.hash());
    assert_eq!(hello.release.as_deref(), Some(release().as_str()));
    assert_eq!(hello.caps.events, has_event_loop());
    assert!(Set::ALL.iter().all(|&set| hello.caps.has_set(set)));
    assert_eq!(
        hello.caps.ops,
        [
            "ban",
            "bss",
            "btm",
            "collect",
            "exec",
            "leds",
            "log_follow",
            "mtu",
            "ping",
            "read_file",
            "rrm",
            "scan",
            "set_interval",
            "subscribe",
            "tailscale",
            "ubus",
            "unsubscribe"
        ]
    );
    assert_eq!(
        Topic::ALL.iter().all(|&topic| hello.caps.has_topic(topic)),
        has_event_loop()
    );
    link.shutdown().await;
}

#[tokio::test]
#[ignore = "needs an OpenWrt container booted with procd: just test-agent"]
async fn collected_sets_parse_into_facts() {
    let (session, node) = adopt().await;
    let (link, _) = link(&node, AgentLaunch::Bundle).await;
    // Keep the main dnsmasq's original confdir: other tests on this container (adoption's
    // "only authorized_keys changes") rely on /etc/config/dhcp being left as it was.
    let original = session
        .exec(&uniwrt_node::ExecRequest::new([
            "uci",
            "-q",
            "get",
            "dhcp.@dnsmasq[0].confdir",
        ]))
        .await
        .unwrap();
    let original = original
        .status
        .success()
        .then(|| String::from_utf8_lossy(&original.stdout).trim().to_owned());
    // The DNS blocklist as the controller pushes it (D-133): its header line is reported when
    // the main dnsmasq is pointed at the new confdir.
    let confdir = format!("dhcp.@dnsmasq[0].confdir={CONF_DIR_OPTION}");
    run(&session, &["uci", "-q", "set", confdir.as_str()]).await;
    run(&session, &["uci", "-q", "commit", "dhcp"]).await;
    let sha = "ab".repeat(32);
    let list = format!("{}\nserver=/ads.example/\n", header(&sha, 1));
    run(&session, &["mkdir", "-p", CONF_DIR]).await;
    link.upload(BLOCKLIST_FILE, list.into(), 0o644)
        .await
        .unwrap();
    let mut facts = NodeFacts::default();
    for _ in 0..2 {
        // The second round has a CPU percentage: the first only takes the baseline.
        let collected = link.request(&Collect::all(), LONG).await.unwrap();
        assert_eq!(facts::apply(&collected, &mut facts), []);
        tokio::time::sleep(Duration::from_millis(600)).await;
    }
    assert_eq!(facts.board.release.version, release());
    assert_eq!(facts.board.release.arch, "x86_64");
    assert!(!facts.board.hostname.is_empty(), "{:?}", facts.board);
    assert!(facts.system.uptime_s > 0 && facts.system.memory.total_bytes > 0);
    assert!(facts.system.cpu_percent.is_some());
    // The `config` set's hashes are sha256sum's (drift, features/lifecycle.md).
    let network = run(&session, &["sha256sum", "/etc/config/network"]).await;
    assert_eq!(
        facts.config.get("network").map(String::as_str),
        network.split_whitespace().next(),
        "{:?}",
        facts.config
    );
    let lan = facts.interfaces.iter().find(|i| i.name == "lan").unwrap();
    assert!(lan.up, "{lan:?}");
    assert_eq!(lan.device.as_deref(), Some("br-lan"));
    assert_eq!(lan.ipv4.len(), 1, "the container's address");
    let bridge = facts.devices.iter().find(|d| d.name == "br-lan").unwrap();
    assert_eq!(bridge.kind, DeviceKind::Bridge);
    let port = facts.devices.iter().find(|d| d.name == "eth0").unwrap();
    assert_eq!(port.master.as_deref(), Some("br-lan"));
    assert!(port.counters.rx_bytes > 0);
    let expected = if release().starts_with("24.") {
        PackageManager::Opkg
    } else {
        PackageManager::Apk
    };
    assert_eq!(facts.capabilities.package_manager, Some(expected));
    let blocklist = &facts.services.blocklist;
    assert_eq!(blocklist.sha256.as_deref(), Some(sha.as_str()));
    assert_eq!((blocklist.domains, blocklist.conf), (Some(1), false));
    // A migration that committed the new confdir but hasn't restarted dnsmasq yet leaves its
    // pending-restart marker: the files are reported stale (no active hash) until it is gone.
    let restart_marker = "/var/run/uniwrt-dnsmasq.d/.restarting";
    run(&session, &["touch", restart_marker]).await;
    let collected = link.request(&Collect::all(), LONG).await.unwrap();
    let mut pending = NodeFacts::default();
    assert_eq!(facts::apply(&collected, &mut pending), []);
    assert_eq!(pending.services.blocklist.sha256, None);
    assert!(pending.services.blocklist.conf);
    run(&session, &["rm", "-f", restart_marker]).await;
    let collected = link.request(&Collect::all(), LONG).await.unwrap();
    let mut restored = NodeFacts::default();
    assert_eq!(facts::apply(&collected, &mut restored), []);
    assert_eq!(
        restored.services.blocklist.sha256.as_deref(),
        Some(sha.as_str())
    );
    assert!(!restored.services.blocklist.conf);
    // OpenWrt's one dropbear, open to passwords on every network (D-150).
    let ssh = facts.services.ssh.as_deref().expect("procd runs dropbear");
    assert!(
        ssh.iter()
            .any(|s| s.running && s.password && s.root_password && s.device.is_none()),
        "{ssh:?}"
    );
    assert!(ssh.iter().any(|s| s.listen == ["22"]), "{ssh:?}");
    // Put dnsmasq's confdir back and remove the blocklist's directory.
    let restore = match &original {
        Some(value) => format!("uci -q set 'dhcp.@dnsmasq[0].confdir={value}'"),
        None => "uci -q delete dhcp.@dnsmasq[0].confdir".to_owned(),
    };
    run(
        &session,
        &[
            "sh",
            "-c",
            &format!("{restore}; uci -q commit dhcp; rm -rf {CONF_DIR}"),
        ],
    )
    .await;
    link.shutdown().await;
}

#[tokio::test]
#[ignore = "needs an OpenWrt container booted with procd: just test-agent"]
async fn ops_answer_or_fail_with_a_code() {
    let (session, node) = adopt().await;
    let (link, _) = link(&node, AgentLaunch::Bundle).await;

    let pong = link.request(&Ping {}, LONG).await.unwrap();
    let skew = pong.ts.as_unix_ms() - SystemClock.now().as_unix_ms();
    assert!(
        skew.abs() < 60_000,
        "the container shares the host's clock: {skew} ms"
    );

    let board = link
        .request(&Ubus::new("system", "board"), LONG)
        .await
        .unwrap();
    assert!(board.get().contains(r#""board_name""#));
    let missing = link.request(&Ubus::new("system", "nope"), LONG).await;
    assert_eq!(remote_code(missing), code::NOT_FOUND);

    let tricky = ["printf", "%s|", "a b", "it's", "$HOME", "*", "line\nbreak"];
    let printed = link.request(&Exec::new(tricky), LONG).await.unwrap();
    assert_eq!(printed.stdout, "a b|it's|$HOME|*|line\nbreak|");
    let failed = link
        .request(&Exec::new(["sh", "-c", "echo oops >&2; exit 3"]), LONG)
        .await
        .unwrap();
    assert_eq!((failed.code, failed.stderr.as_str()), (Some(3), "oops\n"));
    let killed = link
        .request(&Exec::new(["sh", "-c", "kill -TERM $$"]), LONG)
        .await
        .unwrap();
    assert_eq!((killed.code, killed.signal), (None, Some(15)));
    let mut slow = Exec::new(["sleep", "5"]);
    slow.timeout_ms = 300;
    assert_eq!(remote_code(link.request(&slow, LONG).await), code::TIMEOUT);
    // A timed-out command takes the children it spawned with it (the wrapper's process group).
    let pidfile = remote_test_path("child-ops");
    let child = format!("sleep 30 & echo $! >'{pidfile}'; wait");
    let mut spawn = Exec::new(["sh", "-c", child.as_str()]);
    spawn.timeout_ms = 300;
    assert_eq!(remote_code(link.request(&spawn, LONG).await), code::TIMEOUT);
    let pid = run(&session, &["cat", pidfile.as_str()]).await;
    let pid = pid.trim().to_owned();
    assert!(pid.parse::<u32>().is_ok(), "child pid: {pid:?}");
    let start = Instant::now();
    while !child_gone(&session, &pid).await {
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "child {pid} lives"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    run(&session, &["rm", "-f", pidfile.as_str()]).await;
    let mut chatty = Exec::new(["head", "-c", "5000", "/dev/zero"]);
    chatty.max_output = 1000;
    assert_eq!(
        remote_code(link.request(&chatty, LONG).await),
        code::TOO_LARGE
    );
    let missing = link
        .request(&Exec::new(["no-such-command"]), LONG)
        .await
        .unwrap();
    assert_eq!(missing.code, Some(127));

    let mut head = ReadFile::new("/etc/openwrt_release");
    head.max_bytes = 10;
    let file = link.request(&head, LONG).await.unwrap();
    assert_eq!((file.data.as_str(), file.truncated), ("DISTRIB_ID", true));
    let mut binary = ReadFile::new("/etc/openwrt_release");
    binary.max_bytes = 3;
    binary.base64 = true;
    assert_eq!(link.request(&binary, LONG).await.unwrap().data, "RElT");
    let missing = link.request(&ReadFile::new("/nope"), LONG).await;
    assert_eq!(remote_code(missing), code::NOT_FOUND);

    // Without Wi-Fi (no nl80211 module, or no such interface) a scan cannot run.
    let scan = link.request(&Scan::new("phy0-ap0", vec![5180]), LONG).await;
    let scan_code = remote_code(scan);
    assert!(
        [code::UNSUPPORTED, code::NOT_FOUND].contains(&scan_code.as_str()),
        "{scan_code}"
    );
    let bad = link.request(&Scan::new("a b; reboot", vec![]), LONG).await;
    assert_eq!(remote_code(bad), code::BAD_REQUEST);

    let args = serde_json::value::to_raw_value(&serde_json::json!({})).unwrap();
    let unknown = link.call("bogus", &args, LONG).await;
    assert_eq!(remote_code(unknown), code::BAD_REQUEST);
    link.shutdown().await;
}

/// Installing the version a node holds leaves its copy in place, so an agent starting from it
/// (another session's) never finds a file missing mid-swap: the tests share one container, and
/// two of them installing at once once failed `the_synchronous_mode_serves_the_same_ops`.
#[tokio::test]
#[ignore = "needs an OpenWrt container booted with procd: just test-agent"]
async fn installing_the_same_version_again_keeps_the_node_s_copy() {
    let (session, _node) = adopt().await;
    let bundle = Bundle::get();
    bundle.ensure(&session).await.unwrap();
    // A file the bundle lacks survives only if the directory isn't replaced.
    let kept = format!(
        "/var/run/uniwrt/agent/.kept-{}-{}",
        std::process::id(),
        NEXT_PATH.fetch_add(1, Ordering::Relaxed)
    );
    run(&session, &["touch", kept.as_str()]).await;
    bundle.install(&session).await.unwrap();
    run(&session, &["test", "-f", kept.as_str()]).await;
    run(&session, &["rm", kept.as_str()]).await;
}

#[tokio::test]
#[ignore = "needs an OpenWrt container booted with procd: just test-agent"]
async fn the_synchronous_mode_serves_the_same_ops() {
    let (session, node) = adopt().await;
    let bundle = Bundle::get();
    bundle.ensure(&session).await.unwrap();
    let mut argv = bundle.argv();
    argv.push("--sync".to_owned());
    let (link, hello) = link(&node, AgentLaunch::Command(argv)).await;
    assert!(!hello.caps.events);
    let collected = link
        .request(
            &Collect {
                sets: vec![Set::System, Set::Board],
            },
            LONG,
        )
        .await
        .unwrap();
    let mut facts = NodeFacts::default();
    assert_eq!(facts::apply(&collected, &mut facts), []);
    assert_eq!(facts.board.release.version, release());
    let mut slow = Exec::new(["sleep", "5"]);
    slow.timeout_ms = 300;
    assert_eq!(remote_code(link.request(&slow, LONG).await), code::TIMEOUT);
    // A timed-out command takes the children it spawned with it (the wrapper's process group).
    let pidfile = remote_test_path("child-sync");
    let child = format!("sleep 30 & echo $! >'{pidfile}'; wait");
    let mut spawn = Exec::new(["sh", "-c", child.as_str()]);
    spawn.timeout_ms = 300;
    assert_eq!(remote_code(link.request(&spawn, LONG).await), code::TIMEOUT);
    let pid = run(&session, &["cat", pidfile.as_str()]).await;
    let pid = pid.trim().to_owned();
    assert!(pid.parse::<u32>().is_ok(), "child pid: {pid:?}");
    let start = Instant::now();
    while !child_gone(&session, &pid).await {
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "child {pid} lives"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    run(&session, &["rm", "-f", pidfile.as_str()]).await;
    let echoed = link.request(&Exec::new(["echo", "hi"]), LONG).await;
    assert_eq!(echoed.unwrap().stdout, "hi\n");
    // Nothing is pushed without the event loop: the engine polls instead.
    let topics = || Topic::ALL.to_vec();
    let unsupported = [
        remote_code(link.request(&Subscribe { topics: topics() }, LONG).await),
        remote_code(link.request(&Unsubscribe { topics: topics() }, LONG).await),
        remote_code(link.request(&LogFollow::new(LogMode::Poll), LONG).await),
        remote_code(
            link.request(
                &SetInterval {
                    interval_ms: 1000,
                    sets: vec![Set::System],
                },
                LONG,
            )
            .await,
        ),
    ];
    assert_eq!(unsupported, [code::UNSUPPORTED; 4]);
    link.shutdown().await;
}

/// Ticks, both ways of following the log, and netifd's notifications, on the 25.12 rootfs: its
/// container has no Wi-Fi and no working dnsmasq (the hwsim lab covers those topics).
#[tokio::test]
#[ignore = "needs an OpenWrt container booted with procd: just test-agent"]
#[allow(clippy::too_many_lines)]
async fn under_the_event_loop_the_agent_pushes_ticks_logs_and_netifd_events() {
    if !has_event_loop() {
        return;
    }
    let (session, node) = adopt().await;
    let (link, _) = link(&node, AgentLaunch::Bundle).await;
    let mut pushes = link.events();

    let every_second = SetInterval {
        interval_ms: 1000,
        sets: vec![Set::System, Set::Interfaces],
    };
    let schedule = link.request(&every_second, LONG).await.unwrap();
    assert_eq!(
        schedule.intervals.values().collect::<Vec<_>>(),
        [&1000, &1000]
    );
    let collected = next_push(&mut pushes, LONG, |push| match push {
        Push::Tick(collected) => Some(collected),
        _ => None,
    })
    .await;
    let mut facts = NodeFacts::default();
    assert_eq!(facts::apply(&collected, &mut facts), []);
    assert!(facts.interfaces.iter().any(|i| i.name == "lan"));
    let stopped = SetInterval {
        interval_ms: 0,
        sets: every_second.sets.clone(),
    };
    assert!(
        link.request(&stopped, LONG)
            .await
            .unwrap()
            .intervals
            .is_empty()
    );
    let mut fast = every_second.clone();
    fast.interval_ms = 10;
    assert_eq!(
        remote_code(link.request(&fast, LONG).await),
        code::BAD_REQUEST
    );

    let netifd = Subscribe {
        topics: vec![Topic::Netifd],
    };
    let subscribed = link.request(&netifd, LONG).await.unwrap();
    assert_eq!(subscribed.topics, [Topic::Netifd]);
    let bounce = Exec::new(["sh", "-c", "ifdown loopback && ifup loopback"]);
    assert!(link.request(&bounce, LONG).await.unwrap().success());
    for up in [false, true] {
        next_push(&mut pushes, LONG, |push| match push {
            Push::Event(NodeEvent::Interface(iface))
                if iface.name == "loopback" && iface.up == up =>
            {
                Some(())
            }
            _ => None,
        })
        .await;
    }
    let unsubscribe = Unsubscribe {
        topics: vec![Topic::Netifd],
    };
    let subscribed = link.request(&unsubscribe, LONG).await.unwrap();
    assert_eq!(subscribed.topics, []);

    for mode in [LogMode::Poll, LogMode::Stream] {
        let mut follow = LogFollow::new(mode);
        follow.backfill = 5;
        let following = link.request(&follow, LONG).await.unwrap();
        assert_eq!(following.mode, mode);
        let text = format!("followed by {mode:?}");
        let logger = Exec::new(["logger", "-t", "uniwrt-test", "-p", "daemon.warn", &text]);
        assert!(link.request(&logger, LONG).await.unwrap().success());
        let entry = next_push(&mut pushes, LONG, |push| match push {
            Push::Log {
                entries,
                dropped: 0,
            } => entries.into_iter().find(|e| e.message == text),
            _ => None,
        })
        .await;
        assert_eq!(entry.program.as_deref(), Some("uniwrt-test"));
        assert_eq!((entry.facility, entry.severity), (3, Severity::Warning));
        // logd's sequence numbers come only with polling.
        assert_eq!(entry.seq.is_some(), mode == LogMode::Poll);
    }
    // A stream backfill larger than logd's buffer keeps every line: none is dropped as a
    // readiness marker.
    let existing = run(&session, &["sh", "-c", "logread -t -l 1000 | wc -l"])
        .await
        .trim()
        .parse::<usize>()
        .unwrap();
    assert!(
        existing < 1000,
        "logd holds {existing} entries; use a larger backfill"
    );
    let mut full = LogFollow::new(LogMode::Stream);
    full.backfill = 1000;
    assert_eq!(
        link.request(&full, LONG).await.unwrap().mode,
        LogMode::Stream
    );
    let mut got = 0;
    while got < existing {
        got += next_push(&mut pushes, LONG, |push| match push {
            Push::Log {
                entries,
                dropped: 0,
            } => Some(entries.len()),
            _ => None,
        })
        .await;
    }
    let off = link
        .request(&LogFollow::new(LogMode::Off), LONG)
        .await
        .unwrap();
    assert_eq!(off.mode, LogMode::Off);
    let left = link
        .request(&Exec::new(["pidof", "logread"]), LONG)
        .await
        .unwrap();
    assert!(!left.success(), "logread outlived its follow: {left:?}");
    link.shutdown().await;
}

#[tokio::test]
#[ignore = "needs an OpenWrt container booted with procd: just test-agent"]
async fn under_the_event_loop_a_slow_command_holds_up_nothing() {
    if !has_event_loop() {
        return;
    }
    let (_, node) = adopt().await;
    let (link, _) = link(&node, AgentLaunch::Bundle).await;
    let mut slow = Exec::new(["sleep", "2"]);
    slow.timeout_ms = 10_000;
    let started = Instant::now();
    let (slept, pinged) = tokio::join!(link.request(&slow, LONG), async {
        tokio::time::sleep(Duration::from_millis(200)).await;
        link.request(&Ping {}, LONG).await.unwrap();
        started.elapsed()
    });
    assert!(slept.unwrap().success());
    assert!(pinged < Duration::from_secs(1), "{pinged:?}");
    link.shutdown().await;
}

/// Closing the agent's stdin ends it, even with a command still running.
#[tokio::test]
#[ignore = "needs an OpenWrt container booted with procd: just test-agent"]
async fn the_agent_exits_when_its_stdin_closes() {
    let (session, _) = adopt().await;
    let bundle = Bundle::get();
    bundle.ensure(&session).await.unwrap();
    let mut stream = session.stream(&bundle.argv()).await.unwrap();
    stream
        .write(
            r#"{"id":1,"op":"exec","args":{"argv":["sleep","3"],"timeout_ms":10000}}"#.to_owned()
                + "\n",
        )
        .await
        .unwrap();
    let mut stdout = String::new();
    while !stdout.contains("hello") {
        match stream.next().await.unwrap().unwrap() {
            Output::Stdout(data) => stdout.push_str(std::str::from_utf8(&data).unwrap()),
            other => panic!("{other:?}"),
        }
    }
    // The synchronous agent is in the middle of the command, and reads EOF after it.
    let limit = if has_event_loop() { 2 } else { 5 };
    let closed = Instant::now();
    stream.close_stdin();
    let exit = tokio::time::timeout(Duration::from_secs(limit), async {
        loop {
            if let Output::Exit(status) = stream.next().await.unwrap().unwrap() {
                return status;
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("still running after {:?}", closed.elapsed()));
    assert!(exit.success(), "{exit:?}");
}

#[tokio::test]
#[ignore = "needs an OpenWrt container booted with procd: just test-agent"]
async fn probe_validates_targets_like_the_model_and_passes_argv_safely() {
    let (session, _) = adopt().await;
    Bundle::get().ensure(&session).await.unwrap();
    let probe = "/var/run/uniwrt/agent/probe.uc";
    let bad_count = session
        .exec(&uniwrt_node::ExecRequest::new([
            "ucode",
            probe,
            r#"{"count":"10","icmp":[]}"#,
        ]))
        .await
        .unwrap();
    assert!(!bad_count.status.success());
    let long = format!(
        "{}.{}.{}.{}.",
        "a".repeat(63),
        "b".repeat(63),
        "c".repeat(63),
        "d".repeat(61)
    );
    assert_eq!(long.len(), 254);
    let spec = serde_json::json!({
        "count": 10,
        "icmp": [
            {"key": "a", "host": "-c1"},
            {"key": "a2", "host": "999.999.999.999"},
            {"key": "a3", "host": "1.2.3"},
            {"key": "a4", "host": "::::"},
        ],
        "dns": [
            {"key": "b", "server": null, "name": "-x"},
            {"key": "b2", "server": "a'b", "name": "openwrt.org"},
            {"key": "b3", "server": null, "name": "openwrt.org\n"},
            {"key": "b4", "server": "999.999.999.999", "name": "openwrt.org"},
            {"key": "b5", "server": "0.0.0.0", "name": "openwrt.org"},
            {"key": "b6", "server": "127.0.0.1", "name": long},
        ],
        "http": [
            {"key": "c", "url": "-http://x"},
            {"key": "c2", "url": "http://127.0.0.1:1/a'b\\c"},
            {"key": "c3", "url": "http://127.0.0.1:1/a b"},
            {"key": "c4", "url": "http://127.0.0.1:1/a\nb"},
            {"key": "c5", "url": "http://999.999.999.999/"},
            {"key": "c6", "url": "http://1.2.3/"},
            {"key": "c7", "url": "http://[::::]/"},
            {"key": "c8", "url": "http://[::1]/"},
            {"key": "c9", "url": "http://::1/"},
            {"key": "c10", "url": "http://::ffff:1.2.3.4/"},
            {"key": "c11", "url": "http://2001:db8::1/"},
        ],
    });
    let out = session
        .exec(&uniwrt_node::ExecRequest::new([
            "ucode",
            probe,
            &spec.to_string(),
        ]))
        .await
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let answer: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let results = answer["results"].as_array().unwrap();
    assert_eq!(results.len(), 21, "{answer}");
    let by_key = |key: &str| {
        results
            .iter()
            .find(|result| result["key"] == key)
            .unwrap_or_else(|| panic!("{key} in {answer}"))
    };
    for key in [
        "a", "a2", "a3", "a4", "b", "b2", "b3", "b4", "b5", "c", "c3", "c4", "c5", "c6", "c7",
        "c9", "c10", "c11",
    ] {
        let result = by_key(key);
        assert_eq!(result["sent"], 0, "{key}: {result}");
        let error = result["error"].as_str().unwrap_or_default();
        assert!(error.contains("bad"), "{key}: {result}");
        assert_eq!(result["rtt_ms"].as_array().unwrap().len(), 0);
    }
    // Valid targets the model accepts are attempted rather than rejected: an HTTP URL with an
    // apostrophe and a backslash (uclient-fetch receives argv, not shell text), a bracketed
    // IPv6 literal, and a 254-byte DNS name ending in a dot (253 bytes without it).
    let quote = by_key("c2");
    assert_eq!(quote["sent"], 1, "{quote}");
    assert_ne!(quote["error"], "bad url", "{quote}");
    assert_eq!(quote["rtt_ms"].as_array().unwrap().len(), 0);
    let v6 = by_key("c8");
    assert_eq!(v6["sent"], 1, "{v6}");
    assert_ne!(v6["error"], "bad url", "{v6}");
    let trailing = by_key("b6");
    assert_eq!(trailing["sent"], 1, "{trailing}");
    assert_ne!(trailing["error"], "bad name or server", "{trailing}");
}

/// The next resolv file is read when the first exists but has no valid nameservers (OpenWrt
/// creates /tmp/resolv.conf.d/resolv.conf.auto empty before DHCP or DNS populates it).
#[tokio::test]
#[ignore = "needs an OpenWrt container booted with procd: just test-agent"]
async fn probe_reads_the_next_resolv_file_when_the_first_has_no_nameservers() {
    let (session, _) = adopt().await;
    Bundle::get().ensure(&session).await.unwrap();
    let dir = remote_test_path("probe-resolv");
    let stub = format!("{dir}/nslookup");
    let script = "#!/bin/sh\n\
        echo 'Server: 192.0.2.53'\n\
        echo 'Address: 192.0.2.53:53'\n\
        printf 'Name: %s\\nAddress: 192.0.2.1\\n' \"$1\"\n\
        exit 0\n";
    let write = "mkdir -p \"$1\" && printf %s \"$2\" >\"$3\" \
        && printf '#!/bin/sh\\nexec \"$@\"\\n' >\"$1/setsid\" && chmod 755 \"$3\" \"$1/setsid\"";
    run(
        &session,
        &["sh", "-c", write, "sh", dir.as_str(), script, stub.as_str()],
    )
    .await;
    let backup = remote_test_path("probe-resolv-backup");
    // First file empty; second file holds the server.
    run(
        &session,
        &[
            "sh",
            "-c",
            "mkdir -p \"$1\" \"$4\" \
             && if [ -f \"$2\" ]; then cp -p \"$2\" \"$1/first\" && touch \"$1/had-first\"; fi \
             && if [ -e \"$3\" ]; then cp -p \"$3\" \"$1/second\" && touch \"$1/had-second\"; fi \
             && : >\"$2\" && printf 'nameserver 192.0.2.53\\n' >\"$3\"",
            "sh",
            backup.as_str(),
            "/tmp/resolv.conf.d/resolv.conf.auto",
            "/tmp/resolv.conf.auto",
            "/tmp/resolv.conf.d",
        ],
    )
    .await;
    let spec = serde_json::json!({
        "count": 1,
        "icmp": [],
        "dns": [{"key": "isp", "server": "upstreams", "name": "openwrt.org"}],
        "http": [],
    });
    let probe = "/var/run/uniwrt/agent/probe.uc";
    let invoke = "PATH=\"$1:$PATH\"; export PATH; exec ucode \"$2\" \"$3\"";
    let out = session
        .exec(&uniwrt_node::ExecRequest::new([
            "sh",
            "-c",
            invoke,
            "sh",
            dir.as_str(),
            probe,
            &spec.to_string(),
        ]))
        .await
        .unwrap();
    // Restore the resolver files before asserting.
    run(
        &session,
        &[
            "sh",
            "-c",
            "if [ -f \"$1/had-first\" ]; then cp -p \"$1/first\" \"$2\"; else rm -f \"$2\"; fi \
             && if [ -f \"$1/had-second\" ]; then cp -p \"$1/second\" \"$3\"; else rm -f \"$3\"; fi",
            "sh",
            backup.as_str(),
            "/tmp/resolv.conf.d/resolv.conf.auto",
            "/tmp/resolv.conf.auto",
        ],
    )
    .await;
    run(&session, &["rm", "-rf", dir.as_str(), backup.as_str()]).await;
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let answer: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let results = answer["results"].as_array().unwrap();
    let result = results
        .iter()
        .find(|result| result["key"] == "isp@192.0.2.53")
        .unwrap_or_else(|| panic!("the second resolv file's server in {answer}"));
    assert_eq!(result["sent"], 1, "{result}");
    assert!(result["error"].is_null(), "{result}");
}

/// BusyBox's nslookup prints rcodes uppercase (`REFUSED`, ...) on its `** server can't find
/// <name>: <RCODE>` lines and still prints a `Server:` / `Address:` header before them; a failed
/// rcode isn't an answer, while NXDOMAIN (the server answered that the name doesn't exist) and a
/// NOERROR answer are, even for names containing rcode words (`nodata.example.com`).
#[tokio::test]
#[ignore = "needs an OpenWrt container booted with procd: just test-agent"]
#[allow(clippy::too_many_lines)]
async fn probe_rejects_failed_dns_rcodes_and_accepts_nxdomain_and_answers() {
    let (session, _) = adopt().await;
    Bundle::get().ensure(&session).await.unwrap();
    let dir = remote_test_path("probe-dns");
    let stub = format!("{dir}/nslookup");
    let script = r#"#!/bin/sh
case "$1" in
refused.test)
	echo "Server: 127.0.0.1"
	echo "Address: 127.0.0.1:53"
	echo
	echo "** server can't find $1: REFUSED"
	exit 1
	;;
refused-lower.test)
	echo "Server: 127.0.0.1"
	echo "Address: 127.0.0.1:53"
	echo
	echo "** server can't find $1: refused"
	exit 1
	;;
formerr.test)
	echo "Server: 127.0.0.1"
	echo "Address: 127.0.0.1:53"
	echo
	echo "** server can't find $1: FORMERR"
	exit 1
	;;
notimp.test)
	echo "Server: 127.0.0.1"
	echo "Address: 127.0.0.1:53"
	echo
	echo "** server can't find $1: NOTIMP"
	exit 1
	;;
servfail.test)
	echo "Server: 127.0.0.1"
	echo "Address: 127.0.0.1:53"
	echo
	echo "** server can't find $1: SERVFAIL"
	exit 1
	;;
nxdomain.test)
	echo "Server: 127.0.0.1"
	echo "Address: 127.0.0.1:53"
	echo
	echo "** server can't find $1: NXDOMAIN"
	exit 1
	;;
nodata-fail.test)
	echo "Server: 127.0.0.1"
	echo "Address: 127.0.0.1:53"
	echo
	echo "** server can't find $1: NODATA"
	exit 1
	;;
nodata.example.com|servfail.example.com|refused.example.com|formerr.example.com|notimp.example.com)
	echo "Server: 127.0.0.1"
	echo "Address: 127.0.0.1:53"
	echo
	echo "Name: $1"
	echo "Address: 192.0.2.53"
	exit 0
	;;
ok.test)
	echo "Server: 127.0.0.1"
	echo "Address: 127.0.0.1:53"
	echo
	echo "Name: $1"
	echo "Address: 192.0.2.53"
	exit 0
	;;
*) exit 1 ;;
esac
"#;
    // exec.uc runs commands through `setsid`, whose BusyBox applet does not search our PATH:
    // a pass-through setsid beside the stub makes `nslookup` resolve to it.
    let write = "mkdir -p \"$1\" && printf %s \"$2\" >\"$3\" \
        && printf '#!/bin/sh\\nexec \"$@\"\\n' >\"$1/setsid\" && chmod 755 \"$3\" \"$1/setsid\"";
    run(
        &session,
        &["sh", "-c", write, "sh", dir.as_str(), script, stub.as_str()],
    )
    .await;
    let spec = serde_json::json!({
        "count": 1,
        "icmp": [],
        "dns": [
            {"key": "refused", "server": "127.0.0.1", "name": "refused.test"},
            {"key": "refused-lower", "server": "127.0.0.1", "name": "refused-lower.test"},
            {"key": "formerr", "server": "127.0.0.1", "name": "formerr.test"},
            {"key": "notimp", "server": "127.0.0.1", "name": "notimp.test"},
            {"key": "servfail", "server": "127.0.0.1", "name": "servfail.test"},
            {"key": "nxdomain", "server": "127.0.0.1", "name": "nxdomain.test"},
            {"key": "nodata-fail", "server": "127.0.0.1", "name": "nodata-fail.test"},
            {"key": "nodata-name", "server": "127.0.0.1", "name": "nodata.example.com"},
            {"key": "servfail-name", "server": "127.0.0.1", "name": "servfail.example.com"},
            {"key": "refused-name", "server": "127.0.0.1", "name": "refused.example.com"},
            {"key": "formerr-name", "server": "127.0.0.1", "name": "formerr.example.com"},
            {"key": "notimp-name", "server": "127.0.0.1", "name": "notimp.example.com"},
            {"key": "ok", "server": "127.0.0.1", "name": "ok.test"},
        ],
        "http": [],
    });
    let probe = "/var/run/uniwrt/agent/probe.uc";
    let invoke = "PATH=\"$1:$PATH\"; export PATH; exec ucode \"$2\" \"$3\"";
    let out = session
        .exec(&uniwrt_node::ExecRequest::new([
            "sh",
            "-c",
            invoke,
            "sh",
            dir.as_str(),
            probe,
            &spec.to_string(),
        ]))
        .await
        .unwrap();
    run(&session, &["rm", "-rf", dir.as_str()]).await;
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let answer: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let results = answer["results"].as_array().unwrap();
    assert_eq!(results.len(), 13, "{answer}");
    let by_key = |key: &str| {
        results
            .iter()
            .find(|result| result["key"] == key)
            .unwrap_or_else(|| panic!("{key} in {answer}"))
    };
    for key in [
        "refused",
        "refused-lower",
        "formerr",
        "notimp",
        "servfail",
        "nodata-fail",
    ] {
        let result = by_key(key);
        assert_eq!(result["sent"], 1, "{key}: {result}");
        assert_eq!(
            result["rtt_ms"].as_array().unwrap().len(),
            0,
            "{key}: {result}"
        );
        assert!(!result["error"].is_null(), "{key}: {result}");
    }
    for key in [
        "nxdomain",
        "ok",
        "nodata-name",
        "servfail-name",
        "refused-name",
        "formerr-name",
        "notimp-name",
    ] {
        let result = by_key(key);
        assert_eq!(result["sent"], 1, "{key}: {result}");
        assert_eq!(
            result["rtt_ms"].as_array().unwrap().len(),
            1,
            "{key}: {result}"
        );
        assert!(result["error"].is_null(), "{key}: {result}");
    }
}

/// Closing the agent's stdin ends its running command and the command's children, not only
/// the agent itself.
#[tokio::test]
#[ignore = "needs an OpenWrt container booted with procd: just test-agent"]
async fn closing_the_agent_takes_its_commands_children_with_it() {
    if !has_event_loop() {
        return;
    }
    let (session, _) = adopt().await;
    let bundle = Bundle::get();
    bundle.ensure(&session).await.unwrap();
    let pidfile = remote_test_path("child-disconnect");
    let argv = bundle.argv();
    let mut stream = session.stream(&argv).await.unwrap();
    let child = format!("sleep 30 & echo $! >'{pidfile}'; wait");
    let request = serde_json::json!({
        "id": 1,
        "op": "exec",
        "args": { "argv": ["sh", "-c", child], "timeout_ms": 30000 }
    });
    stream.write(format!("{request}\n")).await.unwrap();
    let mut stdout = String::new();
    while !stdout.contains("hello") {
        match stream.next().await.unwrap().unwrap() {
            Output::Stdout(data) => stdout.push_str(std::str::from_utf8(&data).unwrap()),
            other => panic!("{other:?}"),
        }
    }
    let start = Instant::now();
    loop {
        let ready = session
            .exec(&uniwrt_node::ExecRequest::new([
                "test",
                "-s",
                pidfile.as_str(),
            ]))
            .await
            .unwrap();
        if ready.status.success() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(start.elapsed() < Duration::from_secs(5), "no child pid yet");
    }
    let pid = run(&session, &["cat", pidfile.as_str()]).await;
    let pid = pid.trim().to_owned();
    stream.close_stdin();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Output::Exit(_) = stream.next().await.unwrap().unwrap() {
                return;
            }
        }
    })
    .await
    .expect("the agent exits");
    let start = Instant::now();
    while !child_gone(&session, &pid).await {
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "child {pid} lives"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    run(&session, &["rm", "-f", pidfile.as_str()]).await;
}

/// The agent's pipe helper kills a hung command (and its children) at its timeout, and keeps
/// quoted arguments literal.
#[tokio::test]
#[ignore = "needs an OpenWrt container booted with procd: just test-agent"]
async fn read_pipe_times_out_and_kills_its_command() {
    let (session, _) = adopt().await;
    Bundle::get().ensure(&session).await.unwrap();
    run(&session, &["mkdir", "-p", "/var/run/uniwrt/run"]).await;
    let pidfile = remote_test_path("hung");
    let script = r#"
import * as fs from "fs";
import * as exec from "/var/run/uniwrt/agent/exec.uc";
let ok = exec.read_pipe(["printf", "%s", "a b'c"], 1, 1000);
let start = clock(true);
let hung = exec.read_pipe(["sh", "-c", "sleep 30 & echo $! >__PIDFILE__; wait"], 1, 1000);
let secs = clock(true)[0] - start[0];
let quick = exec.read_pipe(["printf", "%s", "quick"], 37, 1000);
sleep(100);
let left = 0;
for (let path in fs.glob("/proc/*/cmdline") ?? []) {
	let args = split(fs.readfile(path, 4096) ?? "", "\0");
	if (length(args) >= 2 && match(args[0], /(^|\/)sleep$/) && args[1] == "37")
		left++;
}
print(sprintf("%J\n", { ok: ok, hung: hung, secs: secs, quick: quick, sleepers: left }));
"#
    .replace("__PIDFILE__", &pidfile);
    let out = session
        .exec(&uniwrt_node::ExecRequest::new(["ucode", "-e", &script]))
        .await
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let answer: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(answer["ok"], "a b'c");
    assert!(answer["hung"].is_null(), "{answer}");
    assert!(answer["secs"].as_i64().unwrap() <= 3, "{answer}");
    assert_eq!(answer["quick"], "quick");
    assert_eq!(
        answer["sleepers"], 0,
        "the watchdog's sleep child is gone: {answer}"
    );
    let pid = run(&session, &["cat", pidfile.as_str()]).await;
    let pid = pid.trim().to_owned();
    assert!(pid.parse::<u32>().is_ok(), "child pid: {pid:?}");
    let start = Instant::now();
    while !child_gone(&session, &pid).await {
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "child {pid} lives"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    run(&session, &["rm", "-f", pidfile.as_str()]).await;
}

/// Collect budget: sub-second remainders do not round up to a whole second, and an exhausted
/// budget is an error (never an empty/partial success).
#[tokio::test]
#[ignore = "needs an OpenWrt container booted with procd: just test-agent"]
async fn the_collect_budget_is_sub_second_safe_and_exhaustion_is_an_error() {
    let (session, _) = adopt().await;
    Bundle::get().ensure(&session).await.unwrap();
    let script = r#"
import * as bus from "/var/run/uniwrt/agent/bus.uc";
import * as board from "/var/run/uniwrt/agent/collect/board.uc";
import { budget_start, budget_stop, budget_seconds } from "/var/run/uniwrt/agent/util.uc";
budget_start(500);
let short = budget_seconds(2);
budget_stop();
let unlimited = budget_seconds(2);
budget_start(1500);
let capped = budget_seconds(2);
budget_stop();
budget_start(0);
let failed = null;
try {
	board.collect();
}
catch (e) {
	failed = e.message;
}
let call = null;
let call_err = null;
try {
	call = bus.call("system", "board");
}
catch (e) {
	call_err = e.message;
}
budget_stop();
print(sprintf("%J\n", {
	short: short, unlimited: unlimited, capped: capped,
	failed: failed, call: call, call_err: call_err,
}));
"#;
    let out = session
        .exec(&uniwrt_node::ExecRequest::new(["ucode", "-e", script]))
        .await
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let answer: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(answer["short"], 0, "{answer}");
    assert_eq!(answer["unlimited"], 2, "{answer}");
    assert_eq!(answer["capped"], 1, "{answer}");
    assert!(
        answer["failed"]
            .as_str()
            .is_some_and(|m| m.contains("budget")),
        "{answer}"
    );
    assert!(answer["call"].is_null(), "{answer}");
    assert!(
        answer["call_err"]
            .as_str()
            .is_some_and(|m| m.contains("budget")),
        "{answer}"
    );
}

/// Per-set collect budgets: a set that crosses its own budget fails alone (with an error, not
/// an empty success), while the sets after it still get a fresh budget; batman overrunning
/// cannot hide board and system.
#[tokio::test]
#[ignore = "needs an OpenWrt container booted with procd: just test-agent"]
async fn collect_budgets_are_per_set_so_a_slow_set_cannot_starve_others() {
    let (session, _) = adopt().await;
    Bundle::get().ensure(&session).await.unwrap();
    let script = r#"
import * as collect from "/var/run/uniwrt/agent/collect.uc";
collect.BUDGETS.batman = 50;
collect.SETS.batman = () => {
	sleep(150);
	return { meshes: {} };
};
let batman = collect.run(["batman", "board", "system"]);
collect.BUDGETS.board = 50;
collect.SETS.board = () => {
	sleep(150);
	return { board: {} };
};
let board = collect.run(["board", "system"]);
print(sprintf("%J\n", {
	batman_sets: keys(batman.sets),
	batman_errors: keys(batman.errors),
	batman_msg: batman.errors.batman?.msg,
	board_sets: keys(board.sets),
	board_errors: keys(board.errors),
	board_msg: board.errors.board?.msg,
}));
"#;
    let out = session
        .exec(&uniwrt_node::ExecRequest::new(["ucode", "-e", script]))
        .await
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let answer: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let keys = |field: &str| -> Vec<String> {
        answer[field]
            .as_array()
            .unwrap_or_else(|| panic!("{field} in {answer}"))
            .iter()
            .map(|v| v.as_str().unwrap().to_owned())
            .collect()
    };
    let batman_sets = keys("batman_sets");
    assert!(batman_sets.contains(&"board".to_owned()), "{answer}");
    assert!(batman_sets.contains(&"system".to_owned()), "{answer}");
    assert!(!batman_sets.contains(&"batman".to_owned()), "{answer}");
    assert_eq!(keys("batman_errors"), ["batman"], "{answer}");
    assert!(
        answer["batman_msg"]
            .as_str()
            .is_some_and(|m| m.contains("budget")),
        "{answer}"
    );
    let board_sets = keys("board_sets");
    assert!(board_sets.contains(&"system".to_owned()), "{answer}");
    assert!(!board_sets.contains(&"board".to_owned()), "{answer}");
    assert_eq!(keys("board_errors"), ["board"], "{answer}");
    assert!(
        answer["board_msg"]
            .as_str()
            .is_some_and(|m| m.contains("budget")),
        "{answer}"
    );
}

/// The DSA check reads DEVTYPE=dsa from each device's uevent, not a nonexistent `dsa` attribute.
#[tokio::test]
#[ignore = "needs an OpenWrt container booted with procd: just test-agent"]
async fn capabilities_read_dsa_from_uevent() {
    let (session, _) = adopt().await;
    Bundle::get().ensure(&session).await.unwrap();
    let sys = remote_test_path("sys");
    let a_dir = format!("{sys}/a");
    let b_dir = format!("{sys}/b");
    run(&session, &["mkdir", "-p", a_dir.as_str(), b_dir.as_str()]).await;
    let write = r#"printf 'INTERFACE=a\nDEVTYPE=dsa\n' >"$1/a/uevent" && printf 'INTERFACE=b\n' >"$1/b/uevent""#;
    run(&session, &["sh", "-c", write, "sh", sys.as_str()]).await;
    let script = r#"import { dsa } from "/var/run/uniwrt/agent/collect/capabilities.uc";
print(sprintf("%J\n", { dsa: dsa("__SYS__"), other: dsa("__SYS__/b") }));"#
        .replace("__SYS__", &sys);
    let out = session
        .exec(&uniwrt_node::ExecRequest::new([
            "ucode",
            "-e",
            script.as_str(),
        ]))
        .await
        .unwrap();
    run(&session, &["rm", "-rf", sys.as_str()]).await;
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let answer: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(answer, serde_json::json!({ "dsa": true, "other": false }));
}
