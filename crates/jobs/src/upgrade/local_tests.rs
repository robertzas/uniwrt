//! Upgrading the firmware of the router this controller runs on (D-166), over the scripted node
//! of [`crate::testing`] adopted at loopback: the flash stops the controller (`Jobs::shutdown`),
//! and a new [`Jobs`] on the same store resumes the job once the router is back on a new boot.

use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use uniwrt_core::NodeId;
use uniwrt_model::job::{Job, JobErrorCode, JobState, StepName, StepState};
use uniwrt_node::{ExecOutput, ExitStatus, Target, pkg};
use uniwrt_store::JobRepo as _;

use super::{
    STAGED, UpgradeTiming,
    local::{DETACHED, FLASH, FLASH_LOG, KEPT, PACKAGE_FILES, REINSTALL},
    tests::{GOOD, IMAGE, finished, play, request},
};
use crate::{
    ApplyTiming, Dial, Error, Jobs, JobsConfig, Watch,
    testing::{COLLECTED, FakeDial, OPKG_STATUS, OWN_FILES, PASSWORD, Setup, setup_timed},
};

fn timing() -> ApplyTiming {
    ApplyTiming {
        upgrade: UpgradeTiming {
            poll: Duration::from_millis(5),
            down: Duration::from_secs(60),
            back: Duration::from_secs(5),
            settle: Duration::from_millis(20),
            soak: Duration::from_millis(20),
            soak_every: Duration::from_millis(10),
        },
        ..ApplyTiming::default()
    }
}

fn ok(stdout: &str) -> ExecOutput {
    ExecOutput {
        status: ExitStatus::Code(0),
        stdout: stdout.as_bytes().to_vec(),
        stderr: Vec::new(),
    }
}

fn missing() -> ExecOutput {
    ExecOutput {
        status: ExitStatus::Code(1),
        stdout: Vec::new(),
        stderr: b"No such file or directory".to_vec(),
    }
}

/// How the scripted router takes the flash.
#[derive(Clone, Copy)]
struct Router {
    /// sysupgrade refuses the image: the script starts the controller again on the same boot.
    refuses: bool,
    /// What `sysupgrade -l` leaves out.
    unkept: Option<&'static str>,
}

/// The scripted router's state, shared with the test.
#[derive(Default)]
struct State {
    boot: Mutex<String>,
    flashed: AtomicBool,
    reinstalled: AtomicBool,
}

/// The router adopted at loopback on port 22, managed, the upgrade's flash and the package's
/// reinstall scripted on top of [`play`]'s.
async fn local(setup: &Setup, router: Router) -> (NodeId, Arc<State>) {
    let mut adopt = setup.request(Some(PASSWORD));
    adopt.target = Target::new("127.0.0.1", 22);
    let (job, _) = setup.adopt(adopt).await;
    let id = job.node.unwrap();
    let job = setup.jobs.manage(id, true, None).await.unwrap();
    assert_eq!(finished(setup, job).await.state, JobState::Succeeded);
    play(&setup.node, GOOD);
    let mut inner = setup.node.script.lock().unwrap().take().unwrap();
    let state = Arc::new(State {
        boot: Mutex::new("boot-1".to_owned()),
        ..State::default()
    });
    let (node, shared) = (Arc::clone(&setup.node), Arc::clone(&state));
    let status = format!("{REINSTALL}/status");
    let log = format!("{REINSTALL}/log");
    let update = pkg::retried(pkg::update(uniwrt_model::facts::PackageManager::Opkg));
    *setup.node.script.lock().unwrap() = Some(Box::new(move |argv: &[&str]| {
        let reply = match argv {
            ["cat", "/proc/sys/kernel/random/boot_id"] => {
                ok(&format!("{}\n", shared.boot.lock().unwrap()))
            }
            ["sh", "-c", script] if *script == KEPT => {
                let lines: Vec<String> = OWN_FILES
                    .iter()
                    .chain(PACKAGE_FILES.iter())
                    .filter(|path| Some(**path) != router.unkept)
                    .map(|path| format!("1024\t{path}"))
                    .collect();
                ok(&lines.join("\n"))
            }
            ["sh", "-c", script, "sh", image, log] if *script == FLASH => {
                assert_eq!((*image, *log), (STAGED, FLASH_LOG));
                if !router.refuses {
                    shared.flashed.store(true, Ordering::SeqCst);
                    node.files.lock().unwrap().clear();
                    *node.collected.lock().unwrap() = Some(COLLECTED.replace("24.10.8", "25.12.6"));
                }
                ok("started\n")
            }
            ["cat", path] if *path == FLASH_LOG => ok("Image check failed.\n"),
            argv if argv.iter().copied().eq(update.iter().map(String::as_str)) => ok(""),
            ["sh", "-c", script, "sh", dir, command @ ..] if *script == DETACHED => {
                assert_eq!(*dir, REINSTALL);
                assert_eq!(command, ["opkg", "install", "--force-overwrite", "uniwrt"]);
                shared.reinstalled.store(true, Ordering::SeqCst);
                ok("started\n")
            }
            ["cat", path] if *path == status => {
                if shared.reinstalled.load(Ordering::SeqCst) {
                    ok("0\n")
                } else {
                    missing()
                }
            }
            ["test", "-e", path] if *path == log => {
                if shared.reinstalled.load(Ordering::SeqCst) {
                    ok("")
                } else {
                    missing()
                }
            }
            ["grep", _, _, "/usr/lib/opkg/status"] if shared.reinstalled.load(Ordering::SeqCst) => {
                ok(&format!(
                    "{OPKG_STATUS}Package: uniwrt\nVersion: 1.0.0\nStatus: install user installed\n"
                ))
            }
            _ => return inner(argv),
        };
        Some(Ok(reply))
    }));
    (id, state)
}

/// The controller as it starts again after the flash, on the same store and router.
async fn restarted(setup: &Setup, own_files: &[&str]) -> Jobs {
    Jobs::start_with(
        JobsConfig {
            store: setup.store.clone(),
            vault: setup.vault.clone(),
            clock: setup.clock.clone(),
            key: setup.key.clone(),
            dial: Some(Arc::new(FakeDial(Arc::clone(&setup.node))) as Arc<dyn Dial>),
            watch: Arc::clone(&setup.watched) as Arc<dyn Watch>,
            via: setup.via.clone(),
            own_files: own_files.iter().map(PathBuf::from).collect(),
        },
        timing(),
    )
    .await
    .unwrap()
}

async fn ended(setup: &Setup, id: uniwrt_core::JobId) -> Job {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let job = setup.store.job(id).await.unwrap().unwrap();
            if job.state != JobState::Running {
                return job;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the job ends")
}

/// Starts the upgrade and waits for the flash's script; the image file is `dir`'s.
async fn flash(setup: &Setup, id: NodeId, dir: &tempfile::TempDir) -> Job {
    let image = dir.path().join("image.img");
    std::fs::write(&image, IMAGE).unwrap();
    let started = setup
        .jobs
        .upgrade(request(id, Some(image), &["luci"]), None)
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while !ran(setup, |argv| {
            argv.get(2).is_some_and(|script| script == FLASH)
        }) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        // The script has started; wait until the job has recorded the reboot step it now
        // sits in, as the sleeping controller is stopped.
        loop {
            let job = setup.store.job(started.id).await.unwrap().unwrap();
            if job
                .steps
                .iter()
                .any(|step| step.name == StepName::Reboot && step.state == StepState::Running)
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("the flash didn't start: {:#?}", setup.node.commands()));
    started
}

/// Whether the router ran a command `matches` picks, by argv.
fn ran(setup: &Setup, matches: impl Fn(&[String]) -> bool) -> bool {
    setup
        .node
        .commands
        .lock()
        .unwrap()
        .iter()
        .any(|argv| matches(argv))
}

fn step(job: &Job, name: StepName) -> (StepState, String) {
    let step = job.steps.iter().find(|step| step.name == name).unwrap();
    (step.state, step.detail.clone().unwrap_or_default())
}

#[tokio::test]
async fn the_controller_stops_for_the_flash_and_finishes_the_upgrade_once_back() {
    let setup = setup_timed(true, timing()).await;
    let router = Router {
        refuses: false,
        unkept: None,
    };
    let (id, state) = local(&setup, router).await;
    let dir = tempfile::tempdir().unwrap();
    let started = flash(&setup, id, &dir).await;

    // The flash takes the controller down: the job stays running, its record kept.
    setup.jobs.shutdown().await;
    let job = setup.store.job(started.id).await.unwrap().unwrap();
    assert_eq!(job.state, JobState::Running, "{job:#?}");
    assert!(
        step(&job, StepName::Check)
            .1
            .contains("sysupgrade keeps this controller")
    );
    assert_eq!(step(&job, StepName::Flash).0, StepState::Done);
    assert_eq!(step(&job, StepName::Reboot).0, StepState::Running);
    assert!(state.flashed.load(Ordering::SeqCst));

    *state.boot.lock().unwrap() = "boot-2".to_owned();
    let _jobs = restarted(&setup, &OWN_FILES).await;
    let job = ended(&setup, started.id).await;
    assert_eq!(job.state, JobState::Succeeded, "{job:#?}");
    assert!(step(&job, StepName::Reboot).1.contains("new firmware"));
    let (install, detail) = step(&job, StepName::Install);
    assert_eq!(install, StepState::Done, "{detail}");
    assert!(
        detail.contains("uniwrt reinstalled from its feed"),
        "{detail}"
    );
    assert!(step(&job, StepName::Verify).1.starts_with("Runs 25.12.6"));
    assert_eq!(setup.store.resumable_jobs().await.unwrap(), Vec::new());
}

#[tokio::test]
async fn resuming_after_a_crash_before_reboot_was_started_finishes_both_steps() {
    for crash in [StepName::Flash, StepName::Reboot] {
        let setup = setup_timed(true, timing()).await;
        let router = Router {
            refuses: false,
            unkept: None,
        };
        let (id, state) = local(&setup, router).await;
        let dir = tempfile::tempdir().unwrap();
        let started = flash(&setup, id, &dir).await;
        setup.jobs.shutdown().await;

        // A crash point before Reboot was marked running: Flash still running (stopped before
        // Flash ended) or Flash done and Reboot pending (stopped between the two).
        let mut job = setup.store.job(started.id).await.unwrap().unwrap();
        assert_eq!(job.state, JobState::Running, "{job:#?}");
        for step in &mut job.steps {
            if crash == StepName::Flash && step.name == StepName::Flash {
                step.state = StepState::Running;
                step.finished_at = None;
                step.detail = None;
            }
            if step.name == StepName::Reboot {
                step.state = StepState::Pending;
                step.started_at = None;
                step.finished_at = None;
                step.detail = None;
            }
        }
        setup.store.update_job(&job).await.unwrap();

        *state.boot.lock().unwrap() = "boot-2".to_owned();
        let _jobs = restarted(&setup, &OWN_FILES).await;
        let job = ended(&setup, started.id).await;
        assert_eq!(job.state, JobState::Succeeded, "{crash:?}: {job:#?}");
        assert!(
            job.steps
                .iter()
                .all(|step| !matches!(step.state, StepState::Running | StepState::Failed)),
            "{crash:?}: {job:#?}"
        );
        for name in [StepName::Flash, StepName::Reboot, StepName::Install] {
            assert_eq!(
                step(&job, name).0,
                StepState::Done,
                "{crash:?} {name:?}: {job:#?}"
            );
        }
    }
}

#[tokio::test]
async fn a_package_that_restarts_the_controller_resumes_the_job_again() {
    // The reinstall's newer package restarts the controller: the next start finds it installed.
    let setup = setup_timed(true, timing()).await;
    let router = Router {
        refuses: false,
        unkept: None,
    };
    let (id, state) = local(&setup, router).await;
    let dir = tempfile::tempdir().unwrap();
    let started = flash(&setup, id, &dir).await;
    setup.jobs.shutdown().await;
    *state.boot.lock().unwrap() = "boot-2".to_owned();
    state.reinstalled.store(true, Ordering::SeqCst);
    let _jobs = restarted(&setup, &OWN_FILES).await;
    let job = ended(&setup, started.id).await;
    assert_eq!(job.state, JobState::Succeeded, "{job:#?}");
    let (_, detail) = step(&job, StepName::Install);
    assert!(detail.contains("uniwrt reinstalled"), "{detail}");
    assert!(
        !ran(&setup, |argv| argv
            .iter()
            .any(|arg| arg == "--force-overwrite")),
        "installed once"
    );
}

#[tokio::test]
async fn the_same_boot_after_the_flash_says_why_sysupgrade_refused() {
    let setup = setup_timed(true, timing()).await;
    let router = Router {
        refuses: true,
        unkept: None,
    };
    let (id, _state) = local(&setup, router).await;
    let dir = tempfile::tempdir().unwrap();
    let started = flash(&setup, id, &dir).await;
    setup.jobs.shutdown().await;
    let _jobs = restarted(&setup, &OWN_FILES).await;
    let job = ended(&setup, started.id).await;
    assert_eq!(job.state, JobState::Failed);
    let error = job.error.unwrap();
    assert_eq!(error.code, JobErrorCode::NodeFailed);
    assert!(
        error.message.contains("sysupgrade didn't flash")
            && error.message.contains("Image check failed"),
        "{}",
        error.message
    );
    assert!(ran(&setup, |argv| argv == ["rm", "-f", STAGED]));
    assert_eq!(setup.store.resumable_jobs().await.unwrap(), Vec::new());
}

#[tokio::test]
async fn nothing_is_flashed_unless_sysupgrade_keeps_the_controller() {
    let setup = setup_timed(true, timing()).await;
    let router = Router {
        refuses: false,
        unkept: Some("/opt/uniwrt/master.key"),
    };
    let (id, state) = local(&setup, router).await;
    let dir = tempfile::tempdir().unwrap();
    let image = dir.path().join("image.img");
    std::fs::write(&image, IMAGE).unwrap();
    let job = setup
        .jobs
        .upgrade(request(id, Some(image.clone()), &[]), None)
        .await
        .unwrap();
    let job = finished(&setup, job).await;
    assert_eq!(job.state, JobState::Failed);
    let error = job.error.unwrap();
    assert_eq!(error.code, JobErrorCode::Refused);
    assert!(
        error.message.contains("/opt/uniwrt/master.key")
            && error.message.contains("/etc/sysupgrade.conf"),
        "{}",
        error.message
    );
    assert!(!state.flashed.load(Ordering::SeqCst));

    // A controller that doesn't run from the package can't stop for the flash.
    let jobs = restarted(&setup, &[]).await;
    let refused = jobs.upgrade(request(id, Some(image), &[]), None).await;
    assert!(
        matches!(&refused, Err(Error::Refused(why)) if why.contains("not from the uniwrt package")),
        "{:?}",
        refused.err()
    );
}
