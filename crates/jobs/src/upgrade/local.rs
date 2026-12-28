//! Upgrading the firmware of the router this controller runs on (features/lifecycle.md,
//! Firmware; D-166). The check makes sure sysupgrade keeps the controller (`sysupgrade -l` lists
//! its own files, [`JobsConfig::own_files`](crate::JobsConfig::own_files), and the package's) and
//! that `/tmp` holds the image and the backup of what it keeps. The flash keeps a resume record
//! (the kernel's boot id and what the steps after the reboot need), then starts a detached script
//! that stops the controller cleanly and runs sysupgrade: sysupgrade takes its backup before procd
//! stops the services, so the database must be closed first. Its log and the package reinstall's
//! status live in the root-owned private `/var/run/uniwrt`, never in world-writable `/tmp`. A
//! refusal deletes the image and starts the controller again. Once the router and the controller
//! are back, [`resume`] logs in over loopback: another boot id proves the flash, and the job goes
//! on with install, verify, soak and record. The install step puts the `uniwrt` package back from
//! its feed when the image lacks it ([`reinstall`]; ASU and official images never hold it),
//! detached too: a newer package restarts the controller, which resumes the job again.

use std::{collections::BTreeSet, sync::Arc, time::Duration};

use tokio::time::Instant;
use tracing::{info, warn};
use uniwrt_core::NodeId;
use uniwrt_model::{
    facts::{NodeFacts, PackageManager},
    firmware::FirmwareImage,
    job::{JobError, JobErrorCode, JobResume, StepName, StepState},
    node::Node,
};
use uniwrt_node::{ExecRequest, pkg};
use uniwrt_store::{JobRepo as _, NodeRepo as _};

use super::{After, STAGED, UpgradeTiming, flashed};
use crate::{
    Error, Remote,
    apply::survey,
    errors::{internal, last_line, node_error},
    manage,
    progress::Progress,
    reboot::boot_id,
    runner::Shared,
};

/// The controller's package: never in OpenWrt's feeds, so never in an ASU or official image.
pub const PACKAGE: &str = "uniwrt";
/// The package's files sysupgrade must keep besides the controller's own: its launcher and its
/// init script.
pub(super) const PACKAGE_FILES: [&str; 2] = ["/usr/bin/uniwrt", "/etc/init.d/uniwrt"];
/// sysupgrade's output when it refuses the image, in RAM: gone once it flashed. The directory is
/// the root-owned private `/var/run/uniwrt` (D-150), never world-writable `/tmp`.
pub(super) const FLASH_LOG: &str = "/var/run/uniwrt/sysupgrade.log";
/// The package's reinstall: its `log` and its exit code in `status`, in RAM.
pub(super) const REINSTALL: &str = "/var/run/uniwrt/reinstall";
/// Room left in `/tmp` beside the image and the backup, as for any node.
const TMP_MARGIN: u64 = 16 << 20;
/// Answers that come at once.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(30);
/// How long the package's reinstall may take, its feeds' indexes read first.
const REINSTALL_TIMEOUT: Duration = Duration::from_secs(300);

/// Each file sysupgrade keeps, with its size in KiB: `du -k`'s lines.
pub(super) const KEPT: &str = r#"sysupgrade -l | while IFS= read -r f; do du -k "$f" 2>/dev/null || printf '0\t%s\n' "$f"; done"#;

/// Starts the flash detached from the login (its own session where `setsid` exists, hangups
/// ignored), since the controller it stops is the login's client: `$1` the image, `$2` the log.
/// The log goes into the private, root-owned `/var/run/uniwrt` (never a pre-existing path or a
/// symlink in world-writable `/tmp`).
pub(super) const FLASH: &str = r#"umask 077
trap '' HUP PIPE
cd / || exit 1
base=/var/run/uniwrt
[ -L "$base" ] && exit 1
mkdir -p "$base" || exit 1
chown 0:0 "$base" || exit 1
chmod 700 "$base" || exit 1
log=$2
case "$log" in "$base"/*) ;; *) exit 1 ;; esac
[ -L "$log" ] && exit 1
rm -f "$log" || exit 1
s='sleep 2
/etc/init.d/uniwrt stop
sysupgrade "$1" && exit 0
rm -f "$1"
/etc/init.d/uniwrt start'
if command -v setsid >/dev/null 2>&1; then
	setsid sh -c "$s" sh "$1" </dev/null >"$log" 2>&1 &
else
	sh -c "$s" sh "$1" </dev/null >"$log" 2>&1 &
fi
echo started"#;

/// Runs a command (after `$1`, the directory) detached, as [`FLASH`]: its output to `$1/log`, its
/// exit code to `$1/status` once it ends. The directory is created fresh under the private
/// root-owned `/var/run/uniwrt`, never following a pre-existing path or symlink.
pub(super) const DETACHED: &str = r#"umask 077
d=$1
shift
cd / || exit 1
base=/var/run/uniwrt
[ -L "$base" ] && exit 1
mkdir -p "$base" || exit 1
chown 0:0 "$base" || exit 1
chmod 700 "$base" || exit 1
case "$d" in "$base"/*) ;; *) exit 1 ;; esac
[ -L "$d" ] && exit 1
rm -rf "$d" && mkdir -p "$d" && chmod 700 "$d" || exit 1
trap '' HUP PIPE
s='d=$1; shift; "$@"; r=$?; echo "$r" >"$d/status.part" && mv "$d/status.part" "$d/status"'
if command -v setsid >/dev/null 2>&1; then
	setsid sh -c "$s" sh "$d" "$@" </dev/null >"$d/log" 2>&1 &
else
	sh -c "$s" sh "$d" "$@" </dev/null >"$d/log" 2>&1 &
fi
echo started"#;

fn refused(message: impl Into<String>) -> JobError {
    JobError {
        code: JobErrorCode::Refused,
        message: message.into(),
    }
}

fn failed(message: impl Into<String>) -> JobError {
    JobError {
        code: JobErrorCode::NodeFailed,
        message: message.into(),
    }
}

/// Refuses upgrading `node`'s firmware when this controller runs on it but not from the `uniwrt`
/// package (no [`own_files`](crate::JobsConfig::own_files)): nothing would stop it for the flash
/// or start it after.
pub(crate) fn packaged(shared: &Shared, node: &Node) -> crate::Result<()> {
    if node.is_local() && shared.own_files.is_empty() {
        return Err(Error::Refused(format!(
            "{} runs this controller, but not from the uniwrt package, so the controller can't \
             stop for the flash and start again after it: upgrade it from its own console",
            node.name
        )));
    }
    Ok(())
}

/// Checks that sysupgrade keeps the controller's files and the package's, and that `/tmp` holds
/// `image` and the backup of what sysupgrade keeps (a gzip tarball, taken as half their size).
/// Returns what it found, for the step's detail.
pub(crate) async fn keeps(
    shared: &Shared,
    remote: &dyn Remote,
    facts: &NodeFacts,
    image: &FirmwareImage,
) -> Result<String, JobError> {
    let output = remote
        .exec(ExecRequest::new(["sh", "-c", KEPT]).timeout(COMMAND_TIMEOUT))
        .await
        .and_then(|output| output.check("sysupgrade -l"))
        .map_err(|err| node_error(&err, "Cannot read what sysupgrade keeps"))?;
    let kept = parse_kept(&String::from_utf8_lossy(&output.stdout));
    let required: Vec<String> = shared
        .own_files
        .iter()
        .map(|path| path.display().to_string())
        .chain(PACKAGE_FILES.map(str::to_owned))
        .collect();
    let missing = missing(&required, &kept);
    if !missing.is_empty() {
        return Err(refused(format!(
            "sysupgrade wouldn't keep {}: add {} to /etc/sysupgrade.conf (one path a line), or \
             reinstall the uniwrt package, whose keep list names its default files",
            missing.join(", "),
            if missing.len() == 1 { "it" } else { "them" }
        )));
    }
    let kept_bytes: u64 = kept.iter().map(|(kib, _)| kib << 10).sum();
    let backup = kept_bytes / 2;
    if let (Some(size), Some(tmp)) = (image.size_bytes, facts.system.tmp.as_ref()) {
        let needed = size + backup + TMP_MARGIN;
        if tmp.available_bytes < needed {
            return Err(refused(format!(
                "/tmp has {} MiB free; the image ({} MiB) and the backup of what sysupgrade keeps \
                 (about {} MiB) need {} MiB with 16 MiB to spare",
                tmp.available_bytes >> 20,
                size.div_ceil(1 << 20),
                backup.div_ceil(1 << 20),
                needed.div_ceil(1 << 20)
            )));
        }
    }
    Ok(format!(
        "sysupgrade keeps this controller ({} MiB in {} files)",
        kept_bytes.div_ceil(1 << 20),
        kept.len()
    ))
}

/// `du -k`'s lines: each file's size in KiB and its path.
fn parse_kept(text: &str) -> Vec<(u64, String)> {
    text.lines()
        .filter_map(|line| {
            let (size, path) = line.split_once(char::is_whitespace)?;
            let path = path.trim();
            (!path.is_empty()).then(|| (size.trim().parse().unwrap_or(0), path.to_owned()))
        })
        .collect()
}

/// The paths of `required` that `kept` lacks.
fn missing(required: &[String], kept: &[(u64, String)]) -> Vec<String> {
    let kept: BTreeSet<&str> = kept.iter().map(|(_, path)| path.as_str()).collect();
    required
        .iter()
        .filter(|path| !kept.contains(path.as_str()))
        .cloned()
        .collect()
}

/// Keeps the resume record and starts the flash, which stops this controller; returns a login
/// once the router is back on a new boot (when the controller outlived the flash, as in tests).
pub(crate) async fn flash(
    shared: &Shared,
    node: &Node,
    after: &After,
    remote: &dyn Remote,
    progress: &mut Progress,
) -> Result<Box<dyn Remote>, JobError> {
    progress.start(StepName::Flash).await;
    let before = boot_id(remote).await?;
    let record =
        serde_json::to_value(after).map_err(|err| internal("keeping the upgrade", &err))?;
    let resume = JobResume::Upgrade {
        node: node.id,
        boot_id: before.clone(),
        after: record,
    };
    shared
        .store
        .set_job_resume(progress.job_id(), Some(resume))
        .await
        .map_err(|err| internal("keeping the job's resume record", &err))?;
    let start = Instant::now();
    let started = remote
        .exec(
            ExecRequest::new(["sh", "-c", FLASH, "sh", STAGED, FLASH_LOG]).timeout(COMMAND_TIMEOUT),
        )
        .await
        .and_then(|output| output.check("the flash"));
    if let Err(err) = started {
        let _ = remote.exec(ExecRequest::new(["rm", "-f", STAGED])).await;
        return Err(node_error(&err, "Cannot start the flash"));
    }
    progress
        .done(Some(
            "This controller stops, then sysupgrade writes the image, keeping the configuration \
             and the controller"
                .to_owned(),
        ))
        .await;
    progress.start(StepName::Reboot).await;
    progress
        .note("This controller stops with it and goes on once it is back")
        .await;
    let timing = &shared.timing.upgrade;
    // Normally stopped by now; still running, the login tells what happened.
    tokio::time::sleep(timing.down).await;
    let remote = back(
        shared,
        node,
        &before,
        timing.back.saturating_sub(start.elapsed()),
    )
    .await?;
    progress
        .done(Some(format!(
            "Back after {} s",
            start.elapsed().as_secs().max(1)
        )))
        .await;
    Ok(remote)
}

/// Goes on with an upgrade of `node`, the router this controller runs on, after the controller
/// came back: a login over loopback with another boot id than `boot_id` proves the flash, then
/// the steps after the reboot run with `after`.
pub(crate) async fn resume(
    shared: Arc<Shared>,
    node: NodeId,
    boot_id: String,
    after: serde_json::Value,
    mut progress: Progress,
) {
    let result = resumed(&shared, node, &boot_id, after, &mut progress).await;
    match &result {
        Ok(()) => info!(%node, "the router this controller runs on upgraded its firmware"),
        Err(err) => warn!(%node, code = ?err.code, "{}", err.message),
    }
    progress.finish(result.err()).await;
}

async fn resumed(
    shared: &Shared,
    id: NodeId,
    boot_id: &str,
    after: serde_json::Value,
    progress: &mut Progress,
) -> Result<(), JobError> {
    let node = shared
        .store
        .node(id)
        .await
        .map_err(|err| internal("reading the node", &err))?
        .ok_or_else(|| failed("The router this controller runs on is no longer adopted"))?;
    let after: After = serde_json::from_value(after).map_err(|err| {
        flashed(
            &node,
            failed(format!(
                "This version of the controller can't read the upgrade's record ({err}): check \
                 the router's release and health by hand."
            )),
        )
    })?;
    let remote = back(shared, &node, boot_id, shared.timing.upgrade.back).await?;
    // Finish whatever step the controller's stop left running (Reboot normally, or Flash if
    // it stopped in the window before Flash ended), then record Reboot done if it was still
    // pending when the controller stopped between the flash and its reboot step.
    if let Some(running) = progress.running() {
        let detail = match running {
            StepName::Reboot => Some("Back on the new firmware, with this controller".to_owned()),
            StepName::Flash => {
                Some("This controller stopped, then sysupgrade wrote the image".to_owned())
            }
            _ => None,
        };
        progress.done(detail).await;
    }
    if progress.state(StepName::Reboot) == Some(StepState::Pending) {
        progress.start(StepName::Reboot).await;
        progress
            .done(Some(
                "Back on the new firmware, with this controller".to_owned(),
            ))
            .await;
    }
    super::after::after(shared, &node, &after, remote, progress)
        .await
        .map_err(|err| flashed(&node, err))
}

/// Waits up to `within` for a login to `node` on another boot than `before`. The same boot means
/// sysupgrade didn't flash: its log says why.
async fn back(
    shared: &Shared,
    node: &Node,
    before: &str,
    within: Duration,
) -> Result<Box<dyn Remote>, JobError> {
    let timing: &UpgradeTiming = &shared.timing.upgrade;
    let deadline = Instant::now() + within;
    loop {
        match manage::login(shared, node).await {
            Ok(remote) => {
                let now = match boot_id(remote.as_ref()).await {
                    Ok(now) => now,
                    Err(err) => {
                        remote.close().await;
                        return Err(err);
                    }
                };
                if now != before {
                    return Ok(remote);
                }
                let said = remote
                    .exec(ExecRequest::new(["cat", FLASH_LOG]))
                    .await
                    .ok()
                    .filter(|output| output.status.success())
                    .map(|output| last_line(&output.stdout))
                    .filter(|line| !line.is_empty());
                let _ = remote.exec(ExecRequest::new(["rm", "-f", STAGED])).await;
                remote.close().await;
                return Err(failed(match said {
                    Some(said) => format!(
                        "sysupgrade didn't flash {}: {said}. It runs its firmware of before, and \
                         this controller again",
                        node.name
                    ),
                    None => format!(
                        "{} didn't restart: it runs its firmware of before, and this controller \
                         again",
                        node.name
                    ),
                }));
            }
            Err(err) if err.code == JobErrorCode::HostKeyMismatch => {
                return Err(JobError {
                    code: JobErrorCode::HostKeyMismatch,
                    message: format!(
                        "{} came back with another host key: the upgrade didn't keep its SSH keys",
                        node.name
                    ),
                });
            }
            Err(_) if Instant::now() >= deadline => {
                return Err(JobError {
                    code: JobErrorCode::NotBack,
                    message: format!(
                        "{} doesn't take this controller's login over loopback {} min after the \
                         flash",
                        node.name,
                        within.as_secs().div_ceil(60)
                    ),
                });
            }
            Err(_) => tokio::time::sleep(timing.poll).await,
        }
    }
}

/// How the package's reinstall went.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Reinstall {
    /// The image kept it, or it was reinstalled before the controller's restart.
    Installed,
    /// Reinstalled from its feed now, or just before the restart it caused.
    Reinstalled,
    /// Not reinstalled: why, and the command that would.
    Failed(String),
}

/// Puts the `uniwrt` package back from its feed unless `installed` (what the new firmware has)
/// holds it. The package manager runs detached: a package newer than the running controller
/// restarts it (procd sees its binary change), and the job resumes here, finding the reinstall's
/// outcome. Not through the controller's feed mirror, which doesn't carry uniwrt's feed.
pub(crate) async fn reinstall(
    shared: &Shared,
    remote: &dyn Remote,
    manager: PackageManager,
    installed: &BTreeSet<String>,
    read: &NodeFacts,
) -> Reinstall {
    let timing = &shared.timing.upgrade;
    let earlier = outcome(remote).await;
    let installed = match earlier {
        // One started before the controller's restart is still under way.
        Some(None) => match wait(remote, timing).await {
            Some(_) => survey::installed(remote, read)
                .await
                .unwrap_or_else(|_| installed.clone()),
            None => installed.clone(),
        },
        _ => installed.clone(),
    };
    if installed.contains(PACKAGE) {
        return match outcome(remote).await {
            Some(Some(0)) => Reinstall::Reinstalled,
            _ => Reinstall::Installed,
        };
    }
    let command = command(manager);
    let retry =
        |why: String| Reinstall::Failed(format!("{why}; run `{}` on it", command.join(" ")));
    let update = remote
        .exec(ExecRequest::new(pkg::retried(pkg::update(manager))).timeout(REINSTALL_TIMEOUT))
        .await;
    match update {
        Ok(output) if output.status.success() => {}
        Ok(output) => {
            let said = last_line(&[output.stderr, output.stdout].concat());
            return retry(format!("its feeds can't be read ({said})"));
        }
        Err(err) => return retry(format!("its feeds can't be read ({err})")),
    }
    let argv: Vec<String> = ["sh", "-c", DETACHED, "sh", REINSTALL]
        .into_iter()
        .map(str::to_owned)
        .chain(command.iter().cloned())
        .collect();
    let launched = remote
        .exec(ExecRequest::new(argv).timeout(COMMAND_TIMEOUT))
        .await
        .and_then(|output| output.check("the reinstall"));
    if let Err(err) = launched {
        return retry(format!("it didn't start ({err})"));
    }
    match wait(remote, timing).await {
        Some(0) => Reinstall::Reinstalled,
        Some(_) => {
            let log = remote
                .exec(ExecRequest::new(["cat", &format!("{REINSTALL}/log")]))
                .await
                .map_or_default(|output| last_line(&output.stdout));
            retry(log)
        }
        None => retry(format!(
            "it didn't end within {} min",
            REINSTALL_TIMEOUT.as_secs() / 60
        )),
    }
}

/// The command that reinstalls the package. opkg refuses to write over files no package owns
/// (the ones sysupgrade kept) unless forced; apk writes over them.
fn command(manager: PackageManager) -> Vec<String> {
    let argv: &[&str] = match manager {
        PackageManager::Apk => &["apk", "add", PACKAGE],
        PackageManager::Opkg => &["opkg", "install", "--force-overwrite", PACKAGE],
    };
    argv.iter().map(|arg| (*arg).to_owned()).collect()
}

/// An earlier reinstall's outcome: `None` without one, `Some(None)` while it runs, else its exit
/// code.
async fn outcome(remote: &dyn Remote) -> Option<Option<i32>> {
    if let Some(code) = status(remote).await {
        return Some(Some(code));
    }
    let log = format!("{REINSTALL}/log");
    let started = remote
        .exec(ExecRequest::new(["test", "-e", &log]))
        .await
        .is_ok_and(|output| output.status.success());
    started.then_some(None)
}

/// The reinstall's exit code, once it ended.
async fn status(remote: &dyn Remote) -> Option<i32> {
    remote
        .exec(ExecRequest::new(["cat", &format!("{REINSTALL}/status")]))
        .await
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| String::from_utf8_lossy(&output.stdout).trim().parse().ok())
}

/// Waits up to [`REINSTALL_TIMEOUT`] for the reinstall's exit code.
async fn wait(remote: &dyn Remote, timing: &UpgradeTiming) -> Option<i32> {
    let deadline = Instant::now() + REINSTALL_TIMEOUT;
    loop {
        let status = status(remote).await;
        if status.is_some() || Instant::now() >= deadline {
            return status;
        }
        tokio::time::sleep(timing.poll).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn du_lines_give_each_kept_file_and_its_size() {
        let kept = parse_kept(
            "40960\t/opt/uniwrt/uniwrt.db\n4\t/opt/uniwrt/master.key\n0\t/etc/odd name\n\n",
        );
        assert_eq!(
            kept,
            vec![
                (40960, "/opt/uniwrt/uniwrt.db".to_owned()),
                (4, "/opt/uniwrt/master.key".to_owned()),
                (0, "/etc/odd name".to_owned()),
            ]
        );
        let required = [
            "/opt/uniwrt/uniwrt.db".to_owned(),
            "/usr/bin/uniwrt".to_owned(),
        ];
        assert_eq!(
            missing(&required, &kept),
            vec!["/usr/bin/uniwrt".to_owned()]
        );
    }

    #[test]
    fn opkg_is_forced_over_the_kept_files() {
        assert_eq!(command(PackageManager::Apk).join(" "), "apk add uniwrt");
        assert_eq!(
            command(PackageManager::Opkg).join(" "),
            "opkg install --force-overwrite uniwrt"
        );
    }

    #[test]
    fn scratch_files_are_private_under_var_run_not_tmp() {
        for path in [FLASH_LOG, REINSTALL] {
            assert!(
                path.starts_with("/var/run/uniwrt/"),
                "{path} is under /var/run/uniwrt"
            );
            assert!(!path.starts_with("/tmp"), "{path} is not in /tmp");
        }
        for script in [FLASH, DETACHED] {
            assert!(script.contains("umask 077"), "{script}");
            assert!(script.contains("chmod 700 \"$base\""), "{script}");
            assert!(script.contains("[ -L \"$base\" ]"), "{script}");
            assert!(script.contains("base=/var/run/uniwrt"), "{script}");
        }
        assert!(FLASH.contains("[ -L \"$log\" ]"));
        assert!(DETACHED.contains("[ -L \"$d\" ]"));
    }
}
