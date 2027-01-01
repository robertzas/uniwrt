//! The simulated tool answers the node crate's commands as the real one does.

use std::time::Duration;

use uniwrt_node::{
    Error,
    txn::{self, Footprint, Outcome, Reason, TxnId, code, current},
};

use super::{Confirmed, Faults, Now, Tool};
use crate::hand_edit::{AFTER_S, HandEdit};

const T0: Now = Now {
    uptime_s: 100,
    unix_s: 1_800_000_000,
    booted_ms: 1,
};

fn at(uptime_s: u64) -> Now {
    Now { uptime_s, ..T0 }
}

fn run<T: serde::de::DeserializeOwned>(
    tool: &mut Tool,
    command: &txn::Command<T>,
    now: Now,
) -> uniwrt_node::Result<T> {
    let request = &command.request;
    let output = tool
        .exec(&request.argv, request.stdin.as_deref(), now)
        .expect("a command of the tool");
    command.parse(output)
}

fn managed() -> Tool {
    let mut tool = Tool::stock();
    tool.files.insert("network".into(), "old network\n".into());
    run(&mut tool, &Footprint::get().install(), T0).unwrap();
    tool
}

fn applied(tool: &mut Tool, id: &TxnId) {
    run(tool, &txn::stage(id, [("dnsmasq", false)]).unwrap(), T0).unwrap();
    run(tool, &txn::put(id, "network", "new network\n").unwrap(), T0).unwrap();
    run(
        tool,
        &txn::put(id, "wireless", "new wireless\n").unwrap(),
        T0,
    )
    .unwrap();
    let checked = run(tool, &txn::check(id), T0).unwrap();
    assert_eq!(checked.packages, ["network", "wireless"]);
    let armed = run(tool, &txn::apply(id, Duration::from_secs(120)), T0).unwrap();
    assert_eq!(armed.timeout_s, 120);
}

fn code_of<T: std::fmt::Debug>(result: uniwrt_node::Result<T>) -> String {
    match result {
        Err(Error::Txn { code, .. }) => code,
        other => panic!("expected the tool's error, got {other:?}"),
    }
}

#[test]
fn a_confirmed_transaction_keeps_its_files_and_services() {
    let mut tool = managed();
    let id = TxnId::new("j1").unwrap();
    applied(&mut tool, &id);
    assert_eq!(tool.files["network"], "new network\n");
    assert!(!tool.services["dnsmasq"]);
    let status = run(&mut tool, &txn::status(), at(110)).unwrap().unwrap();
    let open = status.open.unwrap();
    assert_eq!((open.id.as_str(), open.remaining_s), ("j1", 110));
    run(&mut tool, &txn::confirm(&id), at(110)).unwrap();
    let status = run(&mut tool, &txn::status(), at(500)).unwrap().unwrap();
    assert_eq!(status.open, None);
    assert_eq!(status.last.unwrap().outcome, Outcome::Confirmed);
    assert_eq!(tool.files["wireless"], "new wireless\n");
    let confirmed = Confirmed {
        unix_s: T0.unix_s,
        packages: vec!["network".into(), "wireless".into()],
    };
    assert_eq!(tool.confirmed(), Some(&confirmed));
}

#[test]
fn the_hand_edit_comes_a_minute_after_the_first_confirmed_apply_once() {
    let mut tool = managed();
    let mut edit = HandEdit::default();
    assert_eq!(
        edit.step(&mut tool, T0.unix_s + 600),
        None,
        "nothing confirmed yet"
    );
    let id = TxnId::new("j1").unwrap();
    let system = "\nconfig system\n\toption hostname 'ap'\n\toption log_size '128'\n";
    run(&mut tool, &txn::stage(&id, []).unwrap(), T0).unwrap();
    run(&mut tool, &txn::put(&id, "system", system).unwrap(), T0).unwrap();
    run(&mut tool, &txn::check(&id), T0).unwrap();
    run(&mut tool, &txn::apply(&id, Duration::from_secs(120)), T0).unwrap();
    assert_eq!(edit.step(&mut tool, T0.unix_s + 600), None, "still open");
    run(&mut tool, &txn::confirm(&id), T0).unwrap();
    assert_eq!(edit.step(&mut tool, T0.unix_s + AFTER_S - 1), None);
    assert_eq!(
        edit.step(&mut tool, T0.unix_s + AFTER_S).as_deref(),
        Some("system")
    );
    assert!(tool.files["system"].contains("option hostname 'ap-1'"));
    let edited = tool.files["system"].clone();
    assert_eq!(edit.step(&mut tool, T0.unix_s + 3600), None, "once");
    assert_eq!(tool.files["system"], edited);
}

#[test]
fn a_rollback_restores_files_absent_files_and_services() {
    for (reason, now) in [
        (Reason::Requested, at(110)),
        (Reason::Timeout, at(220)),
        (
            Reason::Boot,
            Now {
                booted_ms: 2,
                ..at(5)
            },
        ),
    ] {
        let mut tool = managed();
        let id = TxnId::new("j1").unwrap();
        applied(&mut tool, &id);
        if reason == Reason::Requested {
            run(&mut tool, &txn::rollback(&id), now).unwrap();
        }
        let last = run(&mut tool, &txn::status(), now)
            .unwrap()
            .unwrap()
            .last
            .unwrap();
        assert_eq!(
            (last.outcome, last.reason),
            (Outcome::RolledBack, Some(reason))
        );
        assert_eq!(tool.files["network"], "old network\n");
        assert!(!tool.files.contains_key("wireless"));
        assert!(tool.services["dnsmasq"]);
        assert_eq!(
            code_of(run(&mut tool, &txn::confirm(&id), now)),
            code::EXPIRED
        );
    }
}

#[test]
fn extend_moves_the_deadline_and_refusals_carry_the_tools_codes() {
    let mut tool = managed();
    let id = TxnId::new("j1").unwrap();
    let other = TxnId::new("j2").unwrap();
    assert_eq!(
        code_of(run(&mut tool, &txn::check(&id), T0)),
        code::NOT_FOUND
    );
    run(
        &mut tool,
        &txn::stage(&id, [("nothere", true)]).unwrap(),
        T0,
    )
    .unwrap();
    assert_eq!(code_of(run(&mut tool, &txn::check(&id), T0)), code::INVALID);
    assert_eq!(
        code_of(run(
            &mut tool,
            &txn::apply(&id, Duration::from_secs(120)),
            T0
        )),
        code::BAD_REQUEST
    );
    applied(&mut tool, &id);
    assert_eq!(
        code_of(run(&mut tool, &txn::stage(&other, []).unwrap(), T0)),
        code::BUSY
    );
    assert_eq!(code_of(run(&mut tool, &txn::uninstall(), T0)), code::BUSY);
    run(
        &mut tool,
        &txn::extend(&id, Duration::from_secs(300)),
        at(200),
    )
    .unwrap();
    assert_eq!(tool.open(), Some("j1"));
    run(&mut tool, &txn::status(), at(499)).unwrap();
    assert_eq!(tool.open(), Some("j1"));
    run(&mut tool, &txn::status(), at(500)).unwrap();
    assert_eq!(tool.open(), None);
}

#[test]
fn reads_report_files_and_services() {
    let mut tool = managed();
    let read = current::packages(&["network", "dhcp"]).unwrap();
    let output = tool.exec(&read.request.argv, None, T0).unwrap();
    let files = read.parse(output).unwrap();
    assert_eq!(files["network"].as_deref(), Some("old network\n"));
    assert_eq!(files["dhcp"], None);
    let read = current::all();
    let output = tool.exec(&read.request.argv, None, T0).unwrap();
    let every = read.parse(output).unwrap();
    assert!(every.keys().eq(tool.files.keys()), "{every:?}");
    assert_eq!(every["network"].as_deref(), Ok("old network\n"));
    let read = current::services(&["firewall", "usteer"]).unwrap();
    let output = tool.exec(&read.request.argv, None, T0).unwrap();
    let services = read.parse(output).unwrap();
    assert_eq!(services["firewall"], current::ServiceState::On);
    assert_eq!(services["usteer"], current::ServiceState::Absent);
    let unmanaged = Tool::stock();
    assert!(
        run(&mut unmanaged.clone(), &txn::status(), T0)
            .unwrap()
            .is_none()
    );
    assert!(
        unmanaged
            .clone()
            .exec(
                &txn::check(&TxnId::new("j1").unwrap()).request.argv,
                None,
                T0
            )
            .is_none()
    );
}

fn open_state(tool: &mut Tool, now: Now) -> Option<(txn::OpenState, u64)> {
    let status = run(tool, &txn::status(), now).unwrap()?;
    status.open.map(|open| (open.state, open.remaining_s))
}

#[test]
fn an_apply_passes_through_applying_and_reloading_before_applied() {
    let mut tool = managed();
    tool.faults = Faults {
        applying_s: 2,
        reloading_s: 3,
        ..Faults::default()
    };
    let id = TxnId::new("j1").unwrap();
    applied(&mut tool, &id);
    assert_eq!(
        open_state(&mut tool, at(100)),
        Some((txn::OpenState::Applying, 120))
    );
    assert_eq!(
        code_of(run(&mut tool, &txn::confirm(&id), at(100))),
        code::BUSY
    );
    assert_eq!(
        code_of(run(
            &mut tool,
            &txn::bounce(["lan1"], Duration::from_secs(3)).unwrap(),
            at(100)
        )),
        code::BUSY
    );
    assert_eq!(
        open_state(&mut tool, at(101)),
        Some((txn::OpenState::Applying, 119))
    );
    // At 102 s the applying phase ends; reloading lasts its three seconds.
    assert_eq!(
        open_state(&mut tool, at(102)),
        Some((txn::OpenState::Reloading, 118))
    );
    assert_eq!(
        open_state(&mut tool, at(104)),
        Some((txn::OpenState::Reloading, 116))
    );
    assert_eq!(
        open_state(&mut tool, at(105)),
        Some((txn::OpenState::Applied, 115))
    );
    run(&mut tool, &txn::confirm(&id), at(105)).unwrap();
    assert_eq!(
        open_state(&mut tool, at(105)),
        None,
        "confirmed transactions leave no open one"
    );
}

#[test]
fn a_scheduled_apply_stays_reloading_until_its_countdown_ends() {
    let mut tool = managed();
    tool.faults.hold_wait = true;
    let id = TxnId::new("j1").unwrap();
    run(&mut tool, &txn::stage(&id, []).unwrap(), T0).unwrap();
    run(
        &mut tool,
        &txn::put(&id, "network", "new network\n").unwrap(),
        T0,
    )
    .unwrap();
    run(&mut tool, &txn::check(&id), T0).unwrap();
    let armed = run(
        &mut tool,
        &txn::apply_at(&id, Duration::from_secs(120), Duration::from_millis(2_500)),
        T0,
    )
    .unwrap();
    assert_eq!(armed.wait_ms, Some(2_500));
    assert_eq!(tool.waits, [2_500]);
    // The timer counts from the end of the 3 s countdown: 100 + 120 + 3.
    assert_eq!(
        open_state(&mut tool, at(100)),
        Some((txn::OpenState::Reloading, 123))
    );
    assert_eq!(
        code_of(run(&mut tool, &txn::confirm(&id), at(100))),
        code::BUSY
    );
    assert_eq!(
        open_state(&mut tool, at(102)),
        Some((txn::OpenState::Reloading, 121))
    );
    assert_eq!(
        open_state(&mut tool, at(103)),
        Some((txn::OpenState::Applied, 120))
    );
    run(&mut tool, &txn::confirm(&id), at(103)).unwrap();
    assert_eq!(tool.files["network"], "new network\n");
}

fn raw(tool: &mut Tool, argv: &[&str], now: Now) -> serde_json::Value {
    let argv: Vec<String> = argv.iter().map(|arg| (*arg).to_owned()).collect();
    let output = tool.exec(&argv, None, now).expect("a command of the tool");
    serde_json::from_slice(&output.stdout).expect("one JSON reply")
}

#[test]
fn scheduled_apply_refuses_radios_and_answers_the_remaining_countdown() {
    let mut tool = managed();
    let id = TxnId::new("j1").unwrap();
    run(&mut tool, &txn::stage(&id, []).unwrap(), T0).unwrap();
    run(
        &mut tool,
        &txn::put(&id, "network", "new network\n").unwrap(),
        T0,
    )
    .unwrap();
    run(&mut tool, &txn::check(&id), T0).unwrap();

    let scheduled = raw(
        &mut tool,
        &[
            uniwrt_node::txn::TOOL,
            "apply",
            "j1",
            "120",
            "+2500",
            "radio1",
        ],
        T0,
    );
    assert_eq!(scheduled["err"]["code"], code::BAD_REQUEST);
    assert_eq!(
        scheduled["err"]["msg"],
        "a scheduled apply moves no radio live"
    );
    let bad_wait = raw(
        &mut tool,
        &[uniwrt_node::txn::TOOL, "apply", "j1", "120", "+soon"],
        T0,
    );
    assert_eq!(bad_wait["err"]["msg"], "the countdown is +<milliseconds>");
    let too_long = raw(
        &mut tool,
        &[uniwrt_node::txn::TOOL, "apply", "j1", "120", "+600001"],
        T0,
    );
    assert_eq!(too_long["err"]["msg"], "the countdown is at most 600000 ms");
    let invalid_radio = raw(
        &mut tool,
        &[uniwrt_node::txn::TOOL, "apply", "j1", "120", "radio 1"],
        T0,
    );
    assert_eq!(invalid_radio["err"]["code"], code::BAD_REQUEST);
    assert_eq!(invalid_radio["err"]["msg"], "bad radio name: radio 1");
    assert_eq!(tool.open(), None);
    assert_eq!(tool.files["network"], "old network\n");

    let armed = run(
        &mut tool,
        &txn::apply_at(&id, Duration::from_secs(120), Duration::from_millis(2_505)),
        T0,
    )
    .unwrap();
    assert_eq!(armed.wait_ms, Some(2_500), "the remaining centiseconds");
    assert_eq!(tool.waits, [2_505]);
    run(&mut tool, &txn::confirm(&id), T0).unwrap();

    let second = TxnId::new("j2").unwrap();
    run(&mut tool, &txn::stage(&second, []).unwrap(), T0).unwrap();
    run(
        &mut tool,
        &txn::put(&second, "network", "newer network\n").unwrap(),
        T0,
    )
    .unwrap();
    run(&mut tool, &txn::check(&second), T0).unwrap();
    let elapsed = run(
        &mut tool,
        &txn::apply_at(&second, Duration::from_secs(120), Duration::from_millis(5)),
        T0,
    )
    .unwrap();
    assert_eq!(elapsed.wait_ms, Some(0), "a past due time is zero");

    // A slow install eats into the countdown reported back.
    let third = TxnId::new("j3").unwrap();
    run(&mut tool, &txn::confirm(&second), T0).unwrap();
    tool.faults.hold_wait = true;
    tool.faults.applying_s = 1;
    run(&mut tool, &txn::stage(&third, []).unwrap(), T0).unwrap();
    run(
        &mut tool,
        &txn::put(&third, "network", "third network\n").unwrap(),
        T0,
    )
    .unwrap();
    run(&mut tool, &txn::check(&third), T0).unwrap();
    let late = run(
        &mut tool,
        &txn::apply_at(
            &third,
            Duration::from_secs(120),
            Duration::from_millis(1_500),
        ),
        T0,
    )
    .unwrap();
    assert_eq!(late.wait_ms, Some(500));
}

#[test]
fn cancelling_a_waiting_apply_restores_and_deletes_files() {
    let mut tool = managed();
    tool.faults.hold_wait = true;
    let id = TxnId::new("j1").unwrap();
    run(
        &mut tool,
        &txn::stage(&id, [("dnsmasq", false)]).unwrap(),
        T0,
    )
    .unwrap();
    run(
        &mut tool,
        &txn::put(&id, "network", "new network\n").unwrap(),
        T0,
    )
    .unwrap();
    run(
        &mut tool,
        &txn::put(&id, "wireless", "new wireless\n").unwrap(),
        T0,
    )
    .unwrap();
    run(&mut tool, &txn::check(&id), T0).unwrap();
    run(
        &mut tool,
        &txn::apply_at(&id, Duration::from_secs(120), Duration::from_millis(5_000)),
        T0,
    )
    .unwrap();
    assert_eq!(
        open_state(&mut tool, at(101)),
        Some((txn::OpenState::Reloading, 124))
    );
    run(&mut tool, &txn::rollback(&id), at(102)).unwrap();
    let status = run(&mut tool, &txn::status(), at(102)).unwrap().unwrap();
    assert_eq!(status.open, None);
    assert_eq!(
        status.last.map(|last| (last.outcome, last.reason)),
        Some((
            uniwrt_node::txn::Outcome::RolledBack,
            Some(Reason::Requested)
        ))
    );
    assert_eq!(tool.files["network"], "old network\n");
    assert!(!tool.files.contains_key("wireless"));
    assert!(tool.services["dnsmasq"]);
    assert_eq!(
        code_of(run(&mut tool, &txn::confirm(&id), at(102))),
        code::EXPIRED
    );
}

#[test]
fn check_validates_refuses_and_a_put_after_check_needs_another_check() {
    let mut tool = managed();
    tool.faults.validate = true;
    let id = TxnId::new("j1").unwrap();
    run(&mut tool, &txn::stage(&id, []).unwrap(), T0).unwrap();
    run(
        &mut tool,
        &txn::put(&id, "network", "config interface 'lan\n").unwrap(),
        T0,
    )
    .unwrap();
    let Err(Error::Txn { code: c, msg, .. }) = run(&mut tool, &txn::check(&id), T0) else {
        panic!("invalid UCI is refused")
    };
    assert_eq!(c, code::INVALID);
    assert!(msg.contains("package network:"), "{msg}");
    assert_eq!(
        code_of(run(
            &mut tool,
            &txn::apply(&id, Duration::from_secs(120)),
            T0
        )),
        code::BAD_REQUEST
    );

    // Fixed, it checks; a package put after the check invalidates it again.
    run(
        &mut tool,
        &txn::put(
            &id,
            "network",
            "config interface 'lan'\n\toption proto 'static'\n",
        )
        .unwrap(),
        T0,
    )
    .unwrap();
    run(&mut tool, &txn::check(&id), T0).unwrap();
    run(
        &mut tool,
        &txn::put(&id, "wireless", "config wifi-iface 'default_radio0'\n").unwrap(),
        T0,
    )
    .unwrap();
    assert_eq!(
        code_of(run(
            &mut tool,
            &txn::apply(&id, Duration::from_secs(120)),
            T0
        )),
        code::BAD_REQUEST
    );
    run(&mut tool, &txn::check(&id), T0).unwrap();
    run(&mut tool, &txn::apply(&id, Duration::from_secs(120)), T0).unwrap();

    // An injectable refusal needs no UCI validation.
    let mut tool = managed();
    let id = TxnId::new("j1").unwrap();
    run(&mut tool, &txn::stage(&id, []).unwrap(), T0).unwrap();
    run(
        &mut tool,
        &txn::put(&id, "network", "new network\n").unwrap(),
        T0,
    )
    .unwrap();
    tool.faults.check = Some("uci: Parse error at line 1, byte 0".to_owned());
    let Err(Error::Txn { code: c, msg, .. }) = run(&mut tool, &txn::check(&id), T0) else {
        panic!("the injected refusal is returned")
    };
    assert_eq!(c, code::INVALID);
    assert!(msg.contains("Parse error"), "{msg}");
    tool.faults.check = None;
    run(&mut tool, &txn::check(&id), T0).unwrap();
}

#[test]
fn a_busy_tool_refuses_mutations_and_still_answers_status_and_reads() {
    let mut tool = managed();
    let id = TxnId::new("j1").unwrap();
    run(&mut tool, &txn::stage(&id, []).unwrap(), T0).unwrap();
    run(
        &mut tool,
        &txn::put(&id, "network", "new network\n").unwrap(),
        T0,
    )
    .unwrap();
    tool.faults.busy = Some("transaction j0 is open".to_owned());
    let Err(Error::Txn { code: c, msg, .. }) = run(&mut tool, &txn::check(&id), T0) else {
        panic!("the busy tool refuses")
    };
    assert_eq!(
        (c.as_str(), msg.as_str()),
        (code::BUSY, "transaction j0 is open")
    );
    assert_eq!(
        code_of(run(
            &mut tool,
            &txn::apply(&id, Duration::from_secs(120)),
            T0
        )),
        code::BUSY
    );
    assert_eq!(code_of(run(&mut tool, &txn::uninstall(), T0)), code::BUSY);
    assert!(run(&mut tool, &txn::status(), T0).unwrap().is_some());
    let read = current::packages(&["network"]).unwrap();
    let output = tool.exec(&read.request.argv, None, T0).unwrap();
    let files = read.parse(output).unwrap();
    assert_eq!(files["network"].as_deref(), Some("old network\n"));

    tool.faults.busy = None;
    run(&mut tool, &txn::check(&id), T0).unwrap();
    run(&mut tool, &txn::apply(&id, Duration::from_secs(120)), T0).unwrap();
    assert_eq!(tool.files["network"], "new network\n");
}

#[test]
fn a_failed_install_touches_nothing_and_keeps_the_stage() {
    let mut tool = managed();
    let id = TxnId::new("j1").unwrap();
    run(&mut tool, &txn::stage(&id, []).unwrap(), T0).unwrap();
    run(
        &mut tool,
        &txn::put(&id, "network", "new network\n").unwrap(),
        T0,
    )
    .unwrap();
    run(&mut tool, &txn::check(&id), T0).unwrap();
    tool.faults.install = Some("cannot install package network".to_owned());
    let Err(Error::Txn { code: c, msg, .. }) =
        run(&mut tool, &txn::apply(&id, Duration::from_secs(120)), T0)
    else {
        panic!("the failed install is refused")
    };
    assert_eq!(c, code::FAILED);
    assert!(msg.contains("cannot install package network"), "{msg}");
    assert_eq!(tool.files["network"], "old network\n");
    assert_eq!(tool.open(), None);
    let status = run(&mut tool, &txn::status(), T0).unwrap().unwrap();
    assert_eq!(
        status.last.map(|last| (last.outcome, last.reason)),
        Some((uniwrt_node::txn::Outcome::RolledBack, Some(Reason::Invalid)))
    );

    // The stage was not consumed: fixing the flash lets the same transaction apply.
    tool.faults.install = None;
    run(&mut tool, &txn::apply(&id, Duration::from_secs(120)), T0).unwrap();
    assert_eq!(tool.files["network"], "new network\n");
}

#[test]
fn a_failed_reload_rolls_back_with_invalid_reason() {
    // The immediate case answers `invalid` from `apply` itself.
    let mut tool = managed();
    tool.faults.reload = Some("reload_config failed".to_owned());
    let id = TxnId::new("j1").unwrap();
    run(
        &mut tool,
        &txn::stage(&id, [("dnsmasq", false)]).unwrap(),
        T0,
    )
    .unwrap();
    run(
        &mut tool,
        &txn::put(&id, "network", "new network\n").unwrap(),
        T0,
    )
    .unwrap();
    run(
        &mut tool,
        &txn::put(&id, "wireless", "new wireless\n").unwrap(),
        T0,
    )
    .unwrap();
    run(&mut tool, &txn::check(&id), T0).unwrap();
    let Err(Error::Txn { code: c, msg, .. }) =
        run(&mut tool, &txn::apply(&id, Duration::from_secs(120)), T0)
    else {
        panic!("the failed reload is refused")
    };
    assert_eq!(c, code::INVALID);
    assert!(msg.contains("reload_config failed"), "{msg}");
    assert_eq!(tool.files["network"], "old network\n");
    assert!(!tool.files.contains_key("wireless"));
    assert!(tool.services["dnsmasq"]);
    assert_eq!(tool.open(), None);
    let status = run(&mut tool, &txn::status(), T0).unwrap().unwrap();
    assert_eq!(
        status.last.map(|last| (last.outcome, last.reason)),
        Some((uniwrt_node::txn::Outcome::RolledBack, Some(Reason::Invalid)))
    );
    assert_eq!(
        code_of(run(&mut tool, &txn::confirm(&id), T0)),
        code::EXPIRED
    );

    // With a reload delay it is listed as reloading, then `tick` rolls it back.
    let mut tool = managed();
    tool.faults.reload = Some("reload_config failed".to_owned());
    tool.faults.reloading_s = 2;
    let id = TxnId::new("j1").unwrap();
    applied(&mut tool, &id);
    assert_eq!(
        open_state(&mut tool, at(101)),
        Some((txn::OpenState::Reloading, 119))
    );
    tool.tick(at(102));
    assert_eq!(tool.open(), None);
    let status = run(&mut tool, &txn::status(), at(102)).unwrap().unwrap();
    assert_eq!(
        status.last.map(|last| (last.outcome, last.reason)),
        Some((uniwrt_node::txn::Outcome::RolledBack, Some(Reason::Invalid)))
    );
    assert_eq!(tool.files["network"], "old network\n");
    assert!(!tool.files.contains_key("wireless"));
    assert!(tool.services["dnsmasq"]);
}

#[test]
fn a_timeout_rolls_back_an_applying_transaction() {
    let mut tool = managed();
    tool.faults.applying_s = 30;
    let id = TxnId::new("j1").unwrap();
    run(&mut tool, &txn::stage(&id, []).unwrap(), T0).unwrap();
    run(
        &mut tool,
        &txn::put(&id, "network", "new network\n").unwrap(),
        T0,
    )
    .unwrap();
    run(&mut tool, &txn::check(&id), T0).unwrap();
    run(&mut tool, &txn::apply(&id, Duration::from_secs(120)), T0).unwrap();
    assert_eq!(
        open_state(&mut tool, at(110)),
        Some((txn::OpenState::Applying, 110))
    );
    tool.tick(at(220));
    assert_eq!(tool.open(), None);
    let status = run(&mut tool, &txn::status(), at(220)).unwrap().unwrap();
    assert_eq!(
        status.last.map(|last| (last.outcome, last.reason)),
        Some((uniwrt_node::txn::Outcome::RolledBack, Some(Reason::Timeout)))
    );
    assert_eq!(tool.files["network"], "old network\n");
}

#[test]
fn a_new_stage_replaces_and_uninstall_clears_a_staged_transaction() {
    let mut tool = managed();
    let first = TxnId::new("j1").unwrap();
    let second = TxnId::new("j2").unwrap();
    run(&mut tool, &txn::stage(&first, []).unwrap(), T0).unwrap();
    run(
        &mut tool,
        &txn::put(&first, "network", "new network\n").unwrap(),
        T0,
    )
    .unwrap();
    run(&mut tool, &txn::stage(&second, []).unwrap(), T0).unwrap();
    assert_eq!(
        code_of(run(
            &mut tool,
            &txn::put(&first, "network", "x").unwrap(),
            T0
        )),
        code::NOT_FOUND
    );
    assert_eq!(
        code_of(run(&mut tool, &txn::check(&first), T0)),
        code::NOT_FOUND
    );
    run(
        &mut tool,
        &txn::put(&second, "network", "new network\n").unwrap(),
        T0,
    )
    .unwrap();
    run(&mut tool, &txn::check(&second), T0).unwrap();
    run(&mut tool, &txn::uninstall(), T0).unwrap();
    run(&mut tool, &Footprint::get().install(), T0).unwrap();
    assert_eq!(
        code_of(run(&mut tool, &txn::check(&second), T0)),
        code::NOT_FOUND
    );
}
