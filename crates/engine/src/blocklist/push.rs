//! What the gateway is sent ([`Action`], decided from what it reports) and the commands that
//! send it, as argv arrays of constants.
//!
//! Before the first push after an upgrade, a gateway whose main dnsmasq still names a legacy
//! [`CONF_DIR`](uniwrt_model::site::blocking::CONF_DIR) is migrated to the new root-owned
//! directory: the old `/tmp` location is world-writable, so it is never written through; only
//! its two controller-owned files are removed after checking the directory (after the new
//! files are loaded), and dnsmasq is restarted with the new option. If the node is in a transaction or has uncommitted `dhcp`
//! changes, the migration refuses and reports that the configuration must be applied, so the
//! controller never claims a synced list that dnsmasq is not reading. From the commit until
//! dnsmasq has been restarted and the files loaded, a pending-restart marker keeps the
//! collector from reporting the new files as active; if a push fails after the commit, the next
//! push sees the marker's effect (no active list) and retries the restart.

use std::time::Duration;

use bytes::Bytes;
use uniwrt_model::{
    facts::BlocklistFacts,
    site::blocking::{BLOCKLIST_CONF, BLOCKLIST_FILE, CONF_DIR, CONF_DIR_OPTION, LEGACY_CONF_DIRS},
};
use uniwrt_node::{ExecRequest, ExitStatus, NodeLink};

/// procd's `signal` for dnsmasq's instances: `SIGHUP`, which re-reads the servers-file (checked
/// on OpenWrt 24.10 and 25.12: the same process then answers for the new domains).
const SIGHUP: &str = r#"{"name":"dnsmasq","signal":1}"#;

/// Left in the root-owned [`CONF_DIR`](uniwrt_model::site::blocking::CONF_DIR) while a migrated
/// `confdir` has been committed but dnsmasq has not yet been restarted with it.
/// `node-agent/collect/services.uc` reports no active list while it exists, so a push that fails
/// after the commit cannot look synced; the push removes it only after a successful
/// restart/signal.
pub(super) const RESTART_MARKER: &str = "/var/run/uniwrt-dnsmasq.d/.restarting";

/// The migration shell script, filled with the constants by [`migration_script`]. It checks
/// the main dnsmasq's `confdir` (the first `dnsmasq` section, as render writes it), refuses
/// when a transaction journal is open or `dhcp` has staged changes, and otherwise marks the
/// pending restart, commits the new option and safely removes the legacy files.
const PREPARE_TEMPLATE: &str = r#"conf=$(uci -q get dhcp.@dnsmasq[0].confdir)
case $conf in
'__CONF_DIR_OPTION__')
	printf 'current\n'
	exit 0
	;;
__LEGACY_OPTIONS__)
	;;
*)
	printf 'the gateway uses dnsmasq confdir %s; apply the configuration to migrate it\n' "${conf:-none}" >&2
	exit 1
	;;
esac
if [ -e /etc/uniwrt/journal/current ]; then
	printf 'a node transaction is open; the blocklist directory will be migrated after it ends\n' >&2
	exit 1
fi
if [ -n "$(uci -q changes dhcp)" ]; then
	printf 'dhcp has uncommitted changes; apply the configuration to migrate the blocklist directory\n' >&2
	exit 1
fi
if ! mkdir -p '__CONF_DIR__' || ! chmod 0755 '__CONF_DIR__' ||
	! : > '__RESTART_MARKER__'; then
	printf 'cannot migrate the blocklist directory\n' >&2
	exit 1
fi
if ! uci -q set 'dhcp.@dnsmasq[0].confdir=__CONF_DIR_OPTION__' || ! uci -q commit dhcp; then
	uci -q revert dhcp 2>/dev/null
	rm -f '__RESTART_MARKER__'
	printf 'cannot migrate the blocklist directory\n' >&2
	exit 1
fi
printf 'migrated\n'
"#;

/// The safe legacy cleanup function: only removes the controller's two named files from a
/// real, root-owned directory (never a symlink, and never through world-writable `/tmp`
/// without the owner check), then removes the directory only if empty.
const CLEANUP_TEMPLATE: &str = r#"cleanup_legacy() {
	for dir in __LEGACY_DIRS__; do
		[ -d "$dir" ] && [ ! -L "$dir" ] || continue
		owner=$(ls -ld "$dir" 2>/dev/null | awk '{print $3}')
		[ "$owner" = root ] || continue
		rm -f "$dir/blocklist.conf" "$dir/blocklist.servers"
		rmdir "$dir" 2>/dev/null || true
	done
}"#;

fn cleanup_function() -> String {
    CLEANUP_TEMPLATE.replace("__LEGACY_DIRS__", &LEGACY_CONF_DIRS.join(" "))
}

fn cleanup_script() -> String {
    format!("{}\ncleanup_legacy\nexit 0\n", cleanup_function())
}

fn migration_script() -> String {
    let legacy = LEGACY_CONF_DIRS
        .iter()
        .flat_map(|dir| [format!("'{dir},*.conf'"), format!("'{dir}'")])
        .collect::<Vec<_>>()
        .join("|");
    PREPARE_TEMPLATE
        .replace("__CONF_DIR__", uniwrt_model::site::blocking::CONF_DIR)
        .replace("__CONF_DIR_OPTION__", CONF_DIR_OPTION)
        .replace("__LEGACY_OPTIONS__", &legacy)
        .replace("__RESTART_MARKER__", RESTART_MARKER)
}

/// What the gateway needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Action {
    /// The compiled list; `restart` when dnsmasq must be restarted to load it (the conf file is
    /// missing, or the list was: a dnsmasq told to read a missing file doesn't run).
    Push { restart: bool },
    /// The files gone (blocking is off).
    Remove,
}

/// What the gateway reporting `facts` needs: with blocking on, the file `sha256` (`None` while
/// it isn't compiled yet); with it off, none of the files.
pub(super) fn action(facts: &BlocklistFacts, on: bool, sha256: Option<&str>) -> Option<Action> {
    if !on {
        return (facts.sha256.is_some() || facts.conf).then_some(Action::Remove);
    }
    let sha256 = sha256?;
    let restart = !facts.conf || facts.sha256.is_none();
    (restart || facts.sha256.as_deref() != Some(sha256)).then_some(Action::Push { restart })
}

/// Sends the list `text`, and loads it.
pub(super) async fn push<L: NodeLink>(
    link: &L,
    text: Bytes,
    restart: bool,
    timeout: Duration,
) -> Result<(), String> {
    let migrated = prepare(link, timeout).await?;
    run(link, &["mkdir", "-p", CONF_DIR], timeout).await?;
    // dnsmasq drops privileges: it must be able to traverse the directory and read the files.
    run(link, &["chmod", "0755", CONF_DIR], timeout).await?;
    upload(link, BLOCKLIST_FILE, text, timeout).await?;
    let restart_dnsmasq = ["/etc/init.d/dnsmasq", "restart"];
    if restart || migrated {
        let conf = Bytes::from(format!("servers-file={BLOCKLIST_FILE}\n"));
        upload(link, BLOCKLIST_CONF, conf, timeout).await?;
        run(link, &restart_dnsmasq, timeout).await?;
    } else {
        let signal = ["ubus", "call", "service", "signal", SIGHUP];
        if run(link, &signal, timeout).await.is_err() {
            // procd answers "Not found" while dnsmasq doesn't run: a restart starts it.
            run(link, &restart_dnsmasq, timeout).await?;
        }
    }
    // dnsmasq has loaded the files (and was restarted after a migration): clear the pending
    // restart marker; until now the collector did not report the new files as active.
    run(link, &["rm", "-f", RESTART_MARKER], timeout).await?;
    // The new files are loaded now: remove the old directory's controller files safely. A
    // failure here leaves harmless unreferenced files in RAM, not a failed sync.
    let _ = cleanup_legacy(link, timeout).await;
    Ok(())
}

/// Makes the main dnsmasq read [`CONF_DIR`], migrating a legacy `confdir`; true when it
/// migrated (so dnsmasq must be restarted even if the files looked current).
async fn prepare<L: NodeLink>(link: &L, timeout: Duration) -> Result<bool, String> {
    let migration = migration_script();
    let out = script(
        link,
        &migration,
        "the blocklist directory migration",
        timeout,
    )
    .await?;
    Ok(out == "migrated")
}

/// Removes the files. dnsmasq no longer reads the directory: the apply that turned blocking
/// off restarted it without the `confdir`. The old conf directories' files are removed too,
/// safely (their path may be in world-writable `/tmp`).
pub(super) async fn remove<L: NodeLink>(link: &L, timeout: Duration) -> Result<(), String> {
    run(
        link,
        &["rm", "-f", BLOCKLIST_CONF, BLOCKLIST_FILE, RESTART_MARKER],
        timeout,
    )
    .await?;
    cleanup_legacy(link, timeout).await
}

/// Removes the legacy directories' two controller files safely (see [`CLEANUP_TEMPLATE`]).
async fn cleanup_legacy<L: NodeLink>(link: &L, timeout: Duration) -> Result<(), String> {
    let cleanup = cleanup_script();
    script(link, &cleanup, "the legacy blocklist cleanup", timeout)
        .await
        .map(drop)
}

async fn upload<L: NodeLink>(
    link: &L,
    path: &str,
    data: Bytes,
    timeout: Duration,
) -> Result<(), String> {
    match tokio::time::timeout(timeout, link.upload(path, data, 0o644)).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(err)) => Err(format!("cannot write {path}: {err}")),
        Err(_) => Err(format!("writing {path} took over {}s", timeout.as_secs())),
    }
}

async fn script<L: NodeLink>(
    link: &L,
    script: &str,
    what: &str,
    timeout: Duration,
) -> Result<String, String> {
    exec_capture(link, &["sh", "-c", script], what, timeout).await
}

async fn run<L: NodeLink>(link: &L, argv: &[&str], timeout: Duration) -> Result<(), String> {
    let what = argv.join(" ");
    exec_capture(link, argv, &what, timeout).await.map(drop)
}

async fn exec_capture<L: NodeLink>(
    link: &L,
    argv: &[&str],
    what: &str,
    timeout: Duration,
) -> Result<String, String> {
    let request = ExecRequest {
        argv: argv.iter().map(|&a| a.to_owned()).collect(),
        stdin: None,
        timeout,
        max_output: 4096,
    };
    let output = link
        .exec(request)
        .await
        .map_err(|err| format!("{what}: {err}"))?;
    match output.status {
        ExitStatus::Code(0) => Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned()),
        status => {
            let stderr = String::from_utf8_lossy(&output.stderr);
            Err(format!("{what} failed ({status:?}): {}", stderr.trim()))
        }
    }
}

#[cfg(test)]
mod tests {
    use uniwrt_model::facts::BlocklistFacts;

    use super::{Action, action, cleanup_script, migration_script};

    fn facts(sha256: Option<&str>, conf: bool) -> BlocklistFacts {
        BlocklistFacts {
            sha256: sha256.map(str::to_owned),
            domains: sha256.map(|_| 1),
            conf,
        }
    }

    #[test]
    fn the_gateway_gets_what_it_lacks() {
        let push = |restart| Some(Action::Push { restart });
        assert_eq!(action(&facts(None, false), true, Some("a")), push(true));
        assert_eq!(
            action(&facts(Some("b"), true), true, Some("a")),
            push(false)
        );
        assert_eq!(action(&facts(Some("a"), true), true, Some("a")), None);
        // The conf file without the list, or the list without it: dnsmasq restarts.
        assert_eq!(action(&facts(None, true), true, Some("a")), push(true));
        assert_eq!(
            action(&facts(Some("a"), false), true, Some("a")),
            push(true)
        );
        // A stale file at the new path while dnsmasq still uses a legacy confdir is reported as
        // conf without a hash, so it asks for a restarting push (not synced).
        assert_eq!(action(&facts(None, true), true, Some("a")), push(true));
        // Nothing compiled yet: nothing to send.
        assert_eq!(action(&facts(None, false), true, None), None);
        // Off: whatever is there goes, and nothing is asked when nothing is there.
        assert_eq!(
            action(&facts(Some("a"), true), false, Some("a")),
            Some(Action::Remove)
        );
        assert_eq!(
            action(&facts(None, true), false, None),
            Some(Action::Remove)
        );
        assert_eq!(action(&facts(None, false), false, None), None);
    }

    #[test]
    fn the_migration_and_cleanup_scripts_are_valid_posix_shell() {
        for script in [migration_script(), cleanup_script()] {
            let status = std::process::Command::new("sh")
                .args(["-n"])
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .and_then(|mut child| {
                    use std::io::Write as _;
                    child.stdin.take().unwrap().write_all(script.as_bytes())?;
                    child.wait()
                })
                .unwrap();
            assert!(status.success(), "{script}");
        }
    }
}
