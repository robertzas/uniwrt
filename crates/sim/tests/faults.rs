//! The simulator's injectable faults and link fidelity: op and command timeouts, partial collect
//! errors (the other sets arrive), a hello listing every answered op, and reconnects backed off
//! with seeded jitter matching the real link's range.

#![allow(clippy::unwrap_used)]

use std::time::Duration;

use uniwrt_core::{ManualClock, Timestamp};
use uniwrt_model::facts::NodeFacts;
use uniwrt_node::{
    AgentState, Error, ExecRequest, LinkState, NodeLink as _, facts,
    proto::ops::{Collect, Exec, Ping, Set},
    txn::{self, Footprint, Outcome, Reason, TxnId},
};
use uniwrt_sim::{LinkFaults, SimConfig, SimFleet, SimLink, txn::Faults};

fn config() -> SimConfig {
    SimConfig {
        reboot_every: None,
        ..SimConfig::default()
    }
}

#[tokio::test(start_paused = true)]
async fn op_and_command_timeouts_fire_on_the_calls_deadline() {
    let fleet = SimFleet::spawn(&config(), &ManualClock::new(Timestamp::from_unix_secs(1)));
    let link = fleet.link(0).unwrap();
    // An op delay longer than the caller's timeout is a timeout, naming the op and deadline.
    link.delay_op("ping", Duration::from_secs(10));
    let err = link
        .request(&Ping {}, Duration::from_secs(1))
        .await
        .unwrap_err();
    match err {
        Error::Timeout { what, after } => {
            assert_eq!(what, "agent op ping");
            assert_eq!(after, Duration::from_secs(1));
        }
        other => panic!("expected a timeout, got {other:?}"),
    }
    // Under the timeout it answers, after the configured delay.
    link.delay_op("ping", Duration::from_secs(1));
    let before = tokio::time::Instant::now();
    link.request(&Ping {}, Duration::from_secs(20))
        .await
        .unwrap();
    assert!(before.elapsed() >= Duration::from_secs(1));
    link.clear_faults();

    // Commands use the request's timeout and name the command.
    link.delay_command(&["ping"], Duration::from_secs(60));
    let request = ExecRequest::new(["ping", "-c", "1", "1.1.1.1"]).timeout(Duration::from_secs(2));
    let err = link.exec(request).await.unwrap_err();
    match err {
        Error::Timeout { what, after } => {
            assert_eq!(what, "`ping`");
            assert_eq!(after, Duration::from_secs(2));
        }
        other => panic!("expected a command timeout, got {other:?}"),
    }
    link.clear_faults();
    assert!(link.faults().op_delays.is_empty());
}

#[tokio::test(start_paused = true)]
async fn the_exec_op_applies_command_delays_and_limits_each_stream() {
    let fleet = SimFleet::spawn(&config(), &ManualClock::new(Timestamp::from_unix_secs(1)));
    let link = fleet.link(0).unwrap();
    // A command delay applies to the agent's `exec` op too, with the command's name in the
    // timeout error when the caller's deadline is shorter.
    link.delay_command(&["cat"], Duration::from_secs(1));
    let before = tokio::time::Instant::now();
    let out = link
        .request(
            &Exec::new(["cat", "/etc/openwrt_release"]),
            Duration::from_secs(5),
        )
        .await
        .unwrap();
    assert!(before.elapsed() >= Duration::from_secs(1));
    assert!(out.stdout.contains("OpenWrt"), "{out:?}");
    link.clear_faults();
    link.delay_command(&["cat"], Duration::from_secs(60));
    let err = link
        .request(
            &Exec::new(["cat", "/etc/openwrt_release"]),
            Duration::from_secs(1),
        )
        .await
        .unwrap_err();
    match err {
        Error::Timeout { what, after } => {
            assert_eq!(what, "`cat`");
            assert_eq!(after, Duration::from_secs(1));
        }
        other => panic!("expected a timeout, got {other:?}"),
    }
    link.clear_faults();

    // `exec` checks stdout and stderr each against max_output.
    for argv in [vec!["cat", "/etc/openwrt_release"], vec!["no-such-command"]] {
        let mut request = Exec::new(argv.clone());
        request.max_output = 4;
        let err = link
            .request(&request, Duration::from_secs(5))
            .await
            .unwrap_err();
        assert!(
            matches!(&err, Error::Remote { code, .. } if code == "too_large"),
            "{argv:?}: {err:?}"
        );
    }
    let mut request = Exec::new(["cat", "/etc/openwrt_release"]);
    request.max_output = u64::MAX;
    let err = link
        .request(&request, Duration::from_secs(5))
        .await
        .unwrap_err();
    assert!(
        matches!(&err, Error::Remote { code, .. } if code == "bad_request"),
        "an over-limit max_output is refused: {err:?}"
    );
    let empty = Exec::new(Vec::<String>::new());
    let err = link
        .request(&empty, Duration::from_secs(5))
        .await
        .unwrap_err();
    assert!(
        matches!(&err, Error::Remote { code, .. } if code == "bad_request"),
        "an empty argv is refused: {err:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn the_agent_op_exec_answers_commands_like_the_exec_path() {
    let fleet = SimFleet::spawn(&config(), &ManualClock::new(Timestamp::from_unix_secs(1)));
    let link = fleet.link(0).unwrap();
    let out = link
        .request(
            &Exec::new(["cat", "/etc/openwrt_release"]),
            Duration::from_secs(5),
        )
        .await
        .unwrap();
    assert_eq!(out.code, Some(0));
    assert!(out.stdout.contains("OpenWrt"), "{out:?}");
    let missing = link
        .request(&Exec::new(["no-such-command"]), Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(missing.code, Some(127));
    assert!(missing.stderr.contains("not found"), "{missing:?}");
    let direct = link
        .exec(ExecRequest::new(["cat", "/etc/openwrt_release"]))
        .await
        .unwrap();
    assert_eq!(direct.status, uniwrt_node::ExitStatus::Code(0));
    assert_eq!(direct.stdout, out.stdout.as_bytes());
}

#[tokio::test(start_paused = true)]
async fn a_partial_collect_returns_the_other_sets_and_the_failed_sets_error() {
    let fleet = SimFleet::spawn(&config(), &ManualClock::new(Timestamp::from_unix_secs(1)));
    let link = fleet.link(0).unwrap();
    link.fail_collect(Set::Leases, "failed", "dnsmasq is not running");
    let collect = Collect {
        sets: vec![Set::Board, Set::Leases, Set::System],
    };
    let collected = link
        .request(&collect, Duration::from_secs(5))
        .await
        .unwrap();
    assert!(collected.sets.contains_key(&Set::Board));
    assert!(collected.sets.contains_key(&Set::System));
    assert!(!collected.sets.contains_key(&Set::Leases));
    let error = &collected.errors[&Set::Leases];
    assert_eq!(
        (error.code.as_str(), error.msg.as_str()),
        ("failed", "dnsmasq is not running")
    );
    assert_eq!(collected.errors.len(), 1);

    let mut facts = NodeFacts::default();
    let errors = facts::apply(&collected, &mut facts);
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert_eq!(errors[0].set, Set::Leases);
    assert_eq!(facts.board.hostname, "gateway");
    assert!(facts.system.uptime_s > 0);

    // A failed set that wasn't asked for is not reported.
    let board = link
        .request(
            &Collect {
                sets: vec![Set::Board],
            },
            Duration::from_secs(5),
        )
        .await
        .unwrap();
    assert!(board.errors.is_empty(), "{:?}", board.errors);

    // Replacing the faults clears them.
    link.set_faults(LinkFaults::default());
    let whole = link
        .request(&Collect::all(), Duration::from_secs(5))
        .await
        .unwrap();
    assert!(whole.errors.is_empty());
    assert_eq!(whole.sets.len(), Set::ALL.len());
}

async fn exec<T: serde::de::DeserializeOwned>(
    link: &SimLink,
    command: &txn::Command<T>,
) -> uniwrt_node::Result<T> {
    let output = link.exec(command.request.clone()).await?;
    command.parse(output)
}

#[tokio::test(start_paused = true)]
async fn transaction_faults_are_exposed_through_the_link() {
    let fleet = SimFleet::spawn(&config(), &ManualClock::new(Timestamp::from_unix_secs(1)));
    let link = fleet.link(0).unwrap();
    exec(&link, &Footprint::get().install()).await.unwrap();
    let before = link.with_tool(|tool| tool.files.get("network").cloned());
    let id = TxnId::new("j1").unwrap();

    // Busy: mutating commands refuse with the injected message, status still answers.
    link.set_txn_faults(Faults {
        busy: Some("transaction j0 is open".to_owned()),
        ..Faults::default()
    });
    assert_eq!(
        link.txn_faults().busy.as_deref(),
        Some("transaction j0 is open")
    );
    let err = exec(&link, &txn::stage(&id, []).unwrap())
        .await
        .unwrap_err();
    assert!(
        matches!(&err, Error::Txn { code, msg, .. } if code == "busy" && msg == "transaction j0 is open"),
        "{err:?}"
    );
    assert!(exec(&link, &txn::status()).await.unwrap().is_some());

    // A rejected check leaves nothing applied; the tool's files are reachable through
    // `with_tool` for a test's assertions.
    link.set_txn_faults(Faults {
        validate: true,
        ..Faults::default()
    });
    exec(&link, &txn::stage(&id, []).unwrap()).await.unwrap();
    exec(
        &link,
        &txn::put(&id, "network", "config interface 'lan\n").unwrap(),
    )
    .await
    .unwrap();
    let err = exec(&link, &txn::check(&id)).await.unwrap_err();
    assert!(
        matches!(&err, Error::Txn { code, msg, .. } if code == "invalid" && msg.contains("package network")),
        "{err:?}"
    );
    assert!(link.with_tool(|tool| tool.open().is_none()));

    // Reload failure rolls back an applied transaction and restores the node's files.
    link.set_txn_faults(Faults {
        reload: Some("reload_config failed".to_owned()),
        ..Faults::default()
    });
    exec(
        &link,
        &txn::put(
            &id,
            "network",
            "config interface 'lan'\n\toption proto 'static'\n",
        )
        .unwrap(),
    )
    .await
    .unwrap();
    exec(&link, &txn::check(&id)).await.unwrap();
    let err = exec(&link, &txn::apply(&id, Duration::from_secs(120)))
        .await
        .unwrap_err();
    assert!(
        matches!(&err, Error::Txn { code, msg, .. } if code == "invalid" && msg.contains("reload_config failed")),
        "{err:?}"
    );
    let status = exec(&link, &txn::status()).await.unwrap().unwrap();
    assert_eq!(status.open, None);
    assert_eq!(
        status.last.map(|last| (last.outcome, last.reason)),
        Some((Outcome::RolledBack, Some(Reason::Invalid)))
    );
    assert!(before.is_some());
    assert_eq!(
        link.with_tool(|tool| tool.files.get("network").cloned()),
        before
    );
}

fn retry_at(link: &SimLink) -> Timestamp {
    let state = link.state().borrow().clone();
    match state {
        LinkState::Down { retry_at, .. } => retry_at,
        other => panic!("expected the link down, got {other:?}"),
    }
}

fn up_running(link: &SimLink) -> bool {
    matches!(
        &*link.state().borrow(),
        LinkState::Up {
            agent: AgentState::Running(hello),
            ..
        } if hello.caps.ops.contains(&"tailscale".to_owned())
    )
}

async fn wait_state(link: &SimLink, ready: impl Fn(&LinkState) -> bool) -> LinkState {
    let mut state = link.state();
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let current = state.borrow_and_update().clone();
            if ready(&current) {
                return current;
            }
            state.changed().await.unwrap();
        }
    })
    .await
    .unwrap()
}

#[tokio::test(start_paused = true)]
async fn reconnect_backoff_is_seeded_with_jitter_in_the_links_upper_half() {
    let start = Timestamp::from_unix_secs(1_793_059_200);
    let clock = ManualClock::new(start);
    let config = config();
    let a = SimFleet::spawn(&config, &clock);
    let b = SimFleet::spawn(&config, &clock);
    let other = SimFleet::spawn(
        &SimConfig {
            seed: config.seed.wrapping_add(1),
            ..config.clone()
        },
        &clock,
    );
    assert!(a.reboot(2) && b.reboot(2) && other.reboot(2));
    let (first, again, different) = (
        retry_at(&a.link(2).unwrap()),
        retry_at(&b.link(2).unwrap()),
        retry_at(&other.link(2).unwrap()),
    );
    assert_eq!(first, again, "the same seed gives the same backoff");
    assert_ne!(first, different, "another seed spreads the fleet");
    let delay_ms = first.as_unix_ms() - start.as_unix_ms();
    // The real link's equal jitter: the first step is 1 s, its upper half [0.5 s, 1 s].
    assert!((500..=1000).contains(&delay_ms), "{delay_ms} ms");
}

#[tokio::test(start_paused = true)]
async fn a_rebooted_node_backs_off_and_comes_back_with_a_realistic_hello() {
    let start = Timestamp::from_unix_secs(1_793_059_200);
    let clock = ManualClock::new(start);
    let fleet = SimFleet::spawn(&config(), &clock);
    let link = fleet.link(2).unwrap();
    assert!(up_running(&link));
    assert!(fleet.reboot(2));
    let now = Timestamp::from_unix_secs(1_793_059_200);
    let first_delay = retry_at(&link).as_unix_ms() - now.as_unix_ms();
    assert!((500..=1000).contains(&first_delay), "{first_delay} ms");

    // The attempt is due at the next second tick; the node is still rebooting, so failing it
    // draws the second step from [1 s, 2 s].
    let connecting = wait_state(&link, |state| {
        matches!(state, LinkState::Connecting { attempt: 1 })
    })
    .await;
    assert!(matches!(connecting, LinkState::Connecting { attempt: 1 }));
    let second = wait_state(&link, |state| matches!(state, LinkState::Down { .. })).await;
    let LinkState::Down {
        retry_at: second, ..
    } = second
    else {
        unreachable!()
    };
    let step = Timestamp::from_unix_secs(1_793_059_202);
    let second_delay = second.as_unix_ms() - step.as_unix_ms();
    assert!((1000..=2000).contains(&second_delay), "{second_delay} ms");

    // The reboot ends after 80 s; retries keep backing off (to 60 s) and the link recovers.
    let mut recovered = false;
    for _ in 0..80 {
        tokio::time::sleep(Duration::from_secs(5)).await;
        if up_running(&link) {
            recovered = true;
            break;
        }
    }
    assert!(
        recovered,
        "the link comes back: {:?}",
        *link.state().borrow()
    );
}
