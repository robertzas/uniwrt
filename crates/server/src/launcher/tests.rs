//! The launcher with shell scripts for binaries: real processes, exit codes and signals; the
//! health probe looks for a file the script touches.

use std::{
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use rustix::process::Signal;
use tokio::sync::mpsc;
use uniwrt_firmware::Version;

use super::{
    Bin, State, Supervisor,
    child::{LAUNCHER_PID, SUPERVISED, Timing},
};

const BUILTIN: Version = Version(0, 100, 0);
const NEWER: &str = "0.101.0";

struct Lab {
    dir: tempfile::TempDir,
}

impl Lab {
    fn new() -> Self {
        let lab = Self {
            dir: tempfile::tempdir().unwrap(),
        };
        std::fs::create_dir_all(lab.data().join("bin")).unwrap();
        lab
    }

    fn data(&self) -> PathBuf {
        self.dir.path().join("data")
    }

    fn bin(&self) -> Bin {
        Bin::new(&self.data())
    }

    fn script(path: &Path, body: &str) {
        std::fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// The image's own binary.
    fn own(&self, body: &str) {
        Self::script(&self.dir.path().join("own"), body);
    }

    /// A staged binary.
    fn staged(&self, version: &str, body: &str) {
        Self::script(
            &self.data().join("bin").join(format!("uniwrt-{version}")),
            body,
        );
    }

    fn healthy(&self) -> String {
        self.dir.path().join("healthy").display().to_string()
    }

    fn database(&self) -> PathBuf {
        self.data().join(crate::serve::DATABASE)
    }

    fn supervisor(&self) -> Supervisor {
        let healthy = PathBuf::from(self.healthy());
        Supervisor {
            bin: self.bin(),
            builtin: BUILTIN,
            own: self.dir.path().join("own"),
            args: vec!["serve".into()],
            probe: Arc::new(move || healthy.exists()),
            timing: Timing {
                trial: Duration::from_millis(600),
                soak: Duration::from_millis(100),
                probe_every: Duration::from_millis(20),
                stop_grace: Duration::from_secs(2),
            },
            trials: true,
        }
    }

    fn set(&self, state: &State) {
        self.bin().save(state).unwrap();
    }

    fn state(&self) -> State {
        self.bin().load()
    }

    fn files_in_bin(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(self.data().join("bin"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }
}

/// Signals that never come, and a sender to send one.
fn signals() -> (mpsc::Sender<Signal>, mpsc::Receiver<Signal>) {
    mpsc::channel(4)
}

#[test]
fn the_database_files_are_the_stores() {
    assert_eq!(super::state::DATABASE_FILES[0], crate::serve::DATABASE);
}

#[tokio::test]
async fn without_a_staged_binary_the_images_runs_and_its_exit_code_is_passed_on() {
    let lab = Lab::new();
    lab.own(
        "[ \"$1\" = serve ] && [ \"$UNIWRT_SUPERVISED\" = 1 ] && [ \"$UNIWRT_LAUNCHER_PID\" = $PPID ] \
         && exit 7; exit 1",
    );
    let (_tx, rx) = signals();
    assert_eq!(lab.supervisor().run(rx).await.unwrap(), 7);
}

#[tokio::test]
async fn a_trial_asked_for_is_started_confirmed_when_healthy_and_signals_are_forwarded() {
    let lab = Lab::new();
    std::fs::write(lab.database(), "before").unwrap();
    // The image's controller stages the trial, then asks to be started again.
    let state = lab.data().join("bin/state.json");
    let next = lab.dir.path().join("next");
    Lab::script(
        &next,
        &format!(
            "echo migrated > {}; touch {}; exec sleep 30",
            lab.database().display(),
            lab.healthy()
        ),
    );
    // As the controller does: stages the binary while it runs, names it, asks for a restart.
    lab.own(&format!(
        "cp -p {} {}/bin/uniwrt-{NEWER}; printf '{{\"trial\": \"{NEWER}\"}}' > {}; exit 75",
        next.display(),
        lab.data().display(),
        state.display()
    ));
    let (tx, rx) = signals();
    let supervisor = lab.supervisor();
    let run = tokio::spawn(async move { supervisor.run(rx).await });
    // Confirmed: the state names it current, the snapshot is gone.
    for _ in 0..100 {
        if lab.state().current.as_deref() == Some(NEWER) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(lab.state().current.as_deref(), Some(NEWER));
    assert_eq!(lab.state().trial, None);
    assert_eq!(lab.files_in_bin(), ["state.json", "uniwrt-0.101.0"]);
    tx.send(Signal::TERM).await.unwrap();
    assert_eq!(run.await.unwrap().unwrap(), 128 + 15);
    assert_eq!(
        std::fs::read_to_string(lab.database()).unwrap(),
        "migrated\n"
    );
}

#[tokio::test]
async fn a_restart_asked_for_while_stopping_is_a_stop() {
    let lab = Lab::new();
    // A controller that, told to stop, asks for a restart (an install was finishing).
    lab.own(&format!(
        "trap 'exit 75' TERM; touch {}; while :; do sleep 0.05; done",
        lab.healthy()
    ));
    let (tx, rx) = signals();
    let supervisor = lab.supervisor();
    let run = tokio::spawn(async move { supervisor.run(rx).await });
    for _ in 0..100 {
        if Path::new(&lab.healthy()).exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tx.send(Signal::TERM).await.unwrap();
    let code = tokio::time::timeout(Duration::from_secs(5), run).await;
    assert_eq!(code.unwrap().unwrap().unwrap(), 0);
}

#[tokio::test]
async fn a_trial_that_exits_is_rejected_and_the_database_put_back() {
    let lab = Lab::new();
    std::fs::write(lab.database(), "before").unwrap();
    lab.own("exit 0");
    lab.staged(
        NEWER,
        &format!(
            "echo migrated > {db}; echo wal > {db}-wal; exit 3",
            db = lab.database().display()
        ),
    );
    lab.set(&State {
        trial: Some(NEWER.to_owned()),
        ..State::default()
    });
    let (_tx, rx) = signals();
    assert_eq!(lab.supervisor().run(rx).await.unwrap(), 0);
    assert_eq!(std::fs::read_to_string(lab.database()).unwrap(), "before");
    assert!(!lab.data().join("uniwrt.db-wal").exists());
    let state = lab.state();
    assert_eq!(state.current, None);
    assert_eq!(state.rejected, [NEWER]);
    let failure = state.failure.unwrap();
    assert_eq!(failure.version, NEWER);
    assert!(
        failure.reason.contains("exited (status 3)"),
        "{}",
        failure.reason
    );
    assert_eq!(lab.files_in_bin(), ["state.json"]);
}

#[tokio::test]
async fn a_trial_never_healthy_is_stopped_and_rejected() {
    let lab = Lab::new();
    lab.own("exit 0");
    lab.staged(NEWER, "exec sleep 30");
    lab.set(&State {
        trial: Some(NEWER.to_owned()),
        ..State::default()
    });
    let (_tx, rx) = signals();
    assert_eq!(lab.supervisor().run(rx).await.unwrap(), 0);
    let failure = lab.state().failure.unwrap();
    assert!(
        failure.reason.contains("wasn't healthy"),
        "{}",
        failure.reason
    );
    // Never tried again, even when named again.
    lab.staged(NEWER, "exit 9");
    lab.set(&State {
        trial: Some(NEWER.to_owned()),
        ..lab.state()
    });
    let (_tx, rx) = signals();
    assert_eq!(lab.supervisor().run(rx).await.unwrap(), 0);
}

#[tokio::test]
async fn a_confirmed_binary_runs_until_an_image_as_new_replaces_it() {
    let lab = Lab::new();
    lab.own("exit 5");
    lab.staged(NEWER, "exit 6");
    lab.staged("0.100.5", "exit 8");
    lab.set(&State {
        current: Some(NEWER.to_owned()),
        ..State::default()
    });
    let (_tx, rx) = signals();
    assert_eq!(lab.supervisor().run(rx).await.unwrap(), 6);
    // Binaries the state doesn't name are removed.
    assert_eq!(lab.files_in_bin(), ["state.json", "uniwrt-0.101.0"]);

    // A package or image of the same release wins the tie, and the staged copy goes (M10.3c3).
    let mut as_new = lab.supervisor();
    as_new.builtin = Version(0, 101, 0);
    let (_tx, rx) = signals();
    assert_eq!(as_new.run(rx).await.unwrap(), 5);
    assert_eq!(lab.state().current, None);
    assert_eq!(lab.files_in_bin(), ["state.json"]);
}

#[tokio::test]
async fn a_staged_binary_that_cant_run_falls_back() {
    let lab = Lab::new();
    lab.own("exit 0");
    std::fs::write(lab.data().join("bin/uniwrt-0.101.0"), "not executable").unwrap();
    lab.set(&State {
        current: Some(NEWER.to_owned()),
        ..State::default()
    });
    let (_tx, rx) = signals();
    assert_eq!(lab.supervisor().run(rx).await.unwrap(), 0);
    let failure = lab.state().failure.unwrap();
    assert!(failure.reason.contains("can't run"), "{}", failure.reason);
}

#[tokio::test]
async fn self_upgrade_off_keeps_the_installed_binary_and_drops_a_pending_trial() {
    let lab = Lab::new();
    lab.own("exit 5");
    lab.staged(NEWER, "exit 6");
    lab.staged("0.102.0", "exit 7");
    lab.set(&State {
        current: Some(NEWER.to_owned()),
        trial: Some("0.102.0".to_owned()),
        ..State::default()
    });
    // The database may be too new for the image's binary: the installed one runs on.
    assert!(super::keeps_staged(&lab.data(), BUILTIN));
    let state = lab.state();
    assert_eq!(state.current.as_deref(), Some(NEWER));
    assert_eq!(state.trial, None);
    assert!(state.rejected.is_empty(), "dropped, not rejected");
    assert_eq!(lab.files_in_bin(), ["state.json", "uniwrt-0.101.0"]);
    let mut off = lab.supervisor();
    off.trials = false;
    let (_tx, rx) = signals();
    assert_eq!(off.run(rx).await.unwrap(), 6);

    // Once the image is as new, nothing is kept and `serve` runs directly.
    assert!(!super::keeps_staged(&lab.data(), Version(0, 101, 0)));
    assert_eq!(lab.state().current, None);
    assert_eq!(lab.files_in_bin(), ["state.json"]);
    let empty = Lab::new();
    assert!(!super::keeps_staged(&empty.data().join("missing"), BUILTIN));
}

#[tokio::test]
async fn a_pending_trial_without_its_database_snapshot_is_dropped() {
    let lab = Lab::new();
    std::fs::write(lab.database(), "before").unwrap();
    lab.own("exit 5");
    lab.staged(NEWER, "exit 6");
    lab.set(&State {
        trial: Some(NEWER.to_owned()),
        snapshot: Some(NEWER.to_owned()),
        ..State::default()
    });
    let (_tx, rx) = signals();
    assert_eq!(lab.supervisor().run(rx).await.unwrap(), 5);
    let state = lab.state();
    assert_eq!(state.current, None);
    assert_eq!(state.trial, None);
    assert_eq!(state.snapshot, None);
    assert!(state.rejected.is_empty(), "dropped, not rejected");
    assert_eq!(lab.files_in_bin(), ["state.json"]);
}

#[tokio::test]
async fn a_pending_trial_with_an_empty_or_partial_database_snapshot_is_dropped() {
    for partial in [false, true] {
        let lab = Lab::new();
        std::fs::write(lab.database(), "live").unwrap();
        let rollback = lab.data().join("bin/rollback");
        std::fs::create_dir_all(&rollback).unwrap();
        if partial {
            std::fs::write(rollback.join("uniwrt.db-wal"), "orphan wal").unwrap();
        }
        lab.own("exit 5");
        lab.staged(NEWER, "exit 6");
        lab.set(&State {
            trial: Some(NEWER.to_owned()),
            snapshot: Some(NEWER.to_owned()),
            ..State::default()
        });
        let (_tx, rx) = signals();
        assert_eq!(lab.supervisor().run(rx).await.unwrap(), 5);
        let state = lab.state();
        assert_eq!(state.current, None);
        assert_eq!(state.trial, None);
        assert_eq!(state.snapshot, None);
        assert!(state.rejected.is_empty(), "dropped, not rejected");
        assert_eq!(lab.files_in_bin(), ["state.json"]);
        assert_eq!(std::fs::read_to_string(lab.database()).unwrap(), "live");
    }
}

#[test]
fn restore_refuses_an_empty_or_partial_snapshot_without_touching_the_live_database() {
    for partial in [false, true] {
        let lab = Lab::new();
        std::fs::write(lab.database(), "live").unwrap();
        std::fs::write(lab.data().join("uniwrt.db-wal"), "live wal").unwrap();
        std::fs::write(lab.data().join("uniwrt.db-shm"), "live shm").unwrap();
        let rollback = lab.data().join("bin/rollback");
        std::fs::create_dir_all(&rollback).unwrap();
        if partial {
            std::fs::write(rollback.join("uniwrt.db-wal"), "orphan wal").unwrap();
        }
        let err = lab.bin().restore().unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::NotFound, "{err}");
        assert_eq!(std::fs::read_to_string(lab.database()).unwrap(), "live");
        assert_eq!(
            std::fs::read_to_string(lab.data().join("uniwrt.db-wal")).unwrap(),
            "live wal"
        );
        assert_eq!(
            std::fs::read_to_string(lab.data().join("uniwrt.db-shm")).unwrap(),
            "live shm"
        );
    }
}

#[tokio::test]
async fn a_pending_trial_with_its_database_snapshot_runs_and_restores_it() {
    let lab = Lab::new();
    std::fs::write(lab.database(), "migrated").unwrap();
    let rollback = lab.data().join("bin/rollback");
    std::fs::create_dir_all(&rollback).unwrap();
    std::fs::write(rollback.join(crate::serve::DATABASE), "before").unwrap();
    lab.own("exit 0");
    lab.staged(NEWER, "exit 3");
    lab.set(&State {
        trial: Some(NEWER.to_owned()),
        snapshot: Some(NEWER.to_owned()),
        ..State::default()
    });
    let (_tx, rx) = signals();
    assert_eq!(lab.supervisor().run(rx).await.unwrap(), 0);
    assert_eq!(std::fs::read_to_string(lab.database()).unwrap(), "before");
    assert_eq!(lab.state().rejected, [NEWER]);
    assert_eq!(lab.files_in_bin(), ["state.json"]);
}

#[tokio::test]
async fn a_trial_whose_database_cant_be_copied_is_rejected_unstarted() {
    let lab = Lab::new();
    std::fs::write(lab.database(), "before").unwrap();
    lab.own("exit 0");
    let started = lab.dir.path().join("started");
    lab.staged(NEWER, &format!("touch {}; exit 0", started.display()));
    // A file where the copy's directory goes: the copy fails.
    std::fs::write(lab.data().join("bin/rollback"), "in the way").unwrap();
    lab.set(&State {
        trial: Some(NEWER.to_owned()),
        ..State::default()
    });
    let (_tx, rx) = signals();
    assert_eq!(lab.supervisor().run(rx).await.unwrap(), 0);
    assert!(
        !started.exists(),
        "the trial ran without a copy of the database"
    );
    let state = lab.state();
    assert_eq!(state.rejected, [NEWER]);
    let reason = state.failure.unwrap().reason;
    assert!(
        reason.contains("couldn't be copied before its trial"),
        "{reason}"
    );
    assert_eq!(std::fs::read_to_string(lab.database()).unwrap(), "before");
}

/// Set when [`the_controller_stops_when_its_launcher_dies`] runs itself as the controller: the
/// file to write its pid to once it follows its launcher.
const AS_CHILD: &str = "UNIWRT_TEST_AS_CHILD";

/// Whether the process `pid` has ended (gone, or a zombie its new parent hasn't reaped).
fn ended(pid: &str) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat")).map_or(true, |stat| {
        stat.rsplit_once(") ")
            .is_some_and(|(_, rest)| rest.starts_with('Z'))
    })
}

#[test]
fn the_controller_stops_when_its_launcher_dies() {
    if let Some(ready) = std::env::var_os(AS_CHILD) {
        // The controller's side, as `serve` starts.
        if super::follow_launcher().is_err() {
            std::process::exit(3);
        }
        std::fs::write(ready, std::process::id().to_string()).unwrap();
        std::thread::sleep(Duration::from_secs(30));
        std::process::exit(4);
    }
    let name = concat!(
        module_path!(),
        "::the_controller_stops_when_its_launcher_dies"
    );
    let name = name.split_once("::").unwrap().1;
    let exe = std::env::current_exe().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let ready = dir.path().join("ready");
    // A launcher (a shell) that starts this test as its controller, then is killed outright.
    let mut launcher = std::process::Command::new("sh")
        .args([
            "-c",
            &format!(r#"{LAUNCHER_PID}=$$ "$0" --exact "$1" --nocapture >/dev/null 2>&1 & wait"#),
        ])
        .arg(&exe)
        .arg(name)
        .env(SUPERVISED, "1")
        .env(AS_CHILD, &ready)
        .spawn()
        .unwrap();
    let mut pid = String::new();
    for _ in 0..200 {
        pid = std::fs::read_to_string(&ready).unwrap_or_default();
        if !pid.is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        !pid.is_empty(),
        "the controller never followed its launcher"
    );
    launcher.kill().unwrap();
    launcher.wait().unwrap();
    let mut stopped = false;
    for _ in 0..100 {
        if ended(&pid) {
            stopped = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(stopped, "the controller outlived its launcher");

    // A launcher gone before its controller followed it: the controller doesn't start.
    let orphan = std::process::Command::new(&exe)
        .args(["--exact", name, "--nocapture"])
        .env(SUPERVISED, "1")
        .env(LAUNCHER_PID, "2147483647")
        .env(AS_CHILD, dir.path().join("orphan"))
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap();
    assert_eq!(orphan.code(), Some(3));
    assert!(!dir.path().join("orphan").exists());
}
