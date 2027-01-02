//! The transaction tool's shell script on a temporary root, run with the host's `sh`: rollback
//! restore-only retries, checked/atomic journal writes and the bounce/reload paths, without a
//! container. Absolute paths are rewritten into a temporary directory and commands are stubbed.

use std::{
    fs,
    os::unix::fs::PermissionsExt as _,
    path::PathBuf,
    process::{Command as Process, Output},
};

const SCRIPT: &str = include_str!("../../../../node-agent/txn/txn");

struct Root {
    dir: tempfile::TempDir,
    log: PathBuf,
}

impl Root {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let log = root.join("log");
        for sub in [
            "etc/config",
            "etc/uniwrt/journal",
            "var/run",
            "etc/init.d",
            "lib/upgrade/keep.d",
            "etc/hotplug.d/iface",
            "sys/class/net",
            "proc",
            "bin",
        ] {
            fs::create_dir_all(root.join(sub)).unwrap();
        }
        fs::write(root.join("proc/uptime"), "100.00 100.00\n").unwrap();
        Self { dir, log }
    }

    fn run(&self, args: &[&str]) -> Output {
        self.run_with_env(args, &[])
    }

    fn run_with_env(&self, args: &[&str], env: &[(&str, &str)]) -> Output {
        self.command(args, env).output().unwrap()
    }

    fn run_input(&self, args: &[&str], input: &[u8]) -> Output {
        use std::io::Write as _;
        use std::process::Stdio;
        let mut child = self
            .command(args, &[])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(input).unwrap();
        child.wait_with_output().unwrap()
    }

    fn command(&self, args: &[&str], env: &[(&str, &str)]) -> Process {
        let root = self.dir.path();
        let text = SCRIPT
            .replace("/etc/uniwrt", &format!("{}/etc/uniwrt", root.display()))
            .replace("/etc/config", &format!("{}/etc/config", root.display()))
            .replace(
                "/var/run/uniwrt",
                &format!("{}/var/run/uniwrt", root.display()),
            )
            .replace(
                "/var/run/config.md5",
                &format!("{}/var/run/config.md5", root.display()),
            )
            .replace(
                "/var/run/config.check/",
                &format!("{}/var/run/config.check/", root.display()),
            )
            .replace(
                "/etc/rc.common",
                &format!("{}/etc/rc.common", root.display()),
            )
            .replace("/etc/init.d", &format!("{}/etc/init.d", root.display()))
            .replace(
                "/lib/upgrade/keep.d",
                &format!("{}/lib/upgrade/keep.d", root.display()),
            )
            .replace(
                "/etc/hotplug.d/iface",
                &format!("{}/etc/hotplug.d/iface", root.display()),
            )
            .replace(
                "/sys/class/net",
                &format!("{}/sys/class/net", root.display()),
            )
            .replace("/proc/uptime", &format!("{}/proc/uptime", root.display()));
        let path = root.join("txn");
        fs::write(&path, text).unwrap();
        let bin = root.join("bin");
        let stubs: [(&str, &str); 8] = [
            ("logger", ""),
            ("reload_config", "echo reload >>\"$LOG\""),
            ("wifi", "echo wifi \"$*\" >>\"$LOG\""),
            ("ip", "echo ip \"$*\" >>\"$LOG\""),
            ("uci", "echo uci \"$*\" >>\"$LOG\""),
            ("sleep", ""),
            ("sync", ""),
            ("flock", ""),
        ];
        for (name, body) in stubs {
            let stub = bin.join(name);
            if !stub.exists() {
                fs::write(&stub, format!("#!/bin/sh\n{body}\n")).unwrap();
                fs::set_permissions(&stub, fs::Permissions::from_mode(0o755)).unwrap();
            }
        }
        let mut command = Process::new("sh");
        command
            .arg(&path)
            .args(args)
            .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
            .env("LOG", &self.log);
        for (key, value) in env {
            command.env(key, value);
        }
        command
    }

    fn path(&self, relative: &str) -> PathBuf {
        self.dir.path().join(relative)
    }

    fn write(&self, relative: &str, text: &str) {
        let path = self.path(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn read(&self, relative: &str) -> String {
        fs::read_to_string(self.path(relative)).unwrap()
    }

    fn log(&self) -> String {
        fs::read_to_string(&self.log).unwrap_or_default()
    }

    fn service(&self, name: &str) {
        let path = self.path(&format!("etc/init.d/{name}"));
        fs::write(
            &path,
            format!("#!/bin/sh\necho \"service {name} $1\" >>\"$LOG\"\n"),
        )
        .unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }
}

fn assert_failed(output: &Output) {
    assert!(
        !output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("\"err\""),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
}

#[test]
fn a_rollback_that_cannot_restore_retries_the_restore_alone() {
    let root = Root::new();
    root.service("dnsmasq");
    root.service("uniwrt-guard");
    root.write("etc/config/system", "applied\n");
    root.write("etc/uniwrt/journal/j1/config/system", "snapshot\n");
    root.write("etc/uniwrt/journal/j1/state", "applied\n");
    root.write("etc/uniwrt/journal/j1/before", "dnsmasq on\n");
    root.write("etc/uniwrt/journal/j1/services", "dnsmasq off\n");
    root.write("etc/uniwrt/journal/current", "j1\n");
    // A directory where the restore writes fails it, as full flash would.
    root.write("etc/config/system.uniwrt/x", "block\n");
    let first = root.run(&["rollback", "j1"]);
    assert_failed(&first);
    assert_eq!(root.read("etc/config/system"), "applied\n");
    assert_eq!(root.read("etc/uniwrt/journal/j1/state"), "rolling_back\n");
    assert_eq!(root.read("etc/uniwrt/journal/j1/reason"), "requested\n");
    assert_eq!(root.read("etc/uniwrt/journal/j1/deadline"), "0\n");
    assert_eq!(root.read("etc/uniwrt/journal/current"), "j1\n");
    assert!(root.path("etc/uniwrt/journal/j1/config/system").is_file());
    let log = root.log();
    for unwanted in ["reload", "service dnsmasq", "ip ", "wifi "] {
        assert!(!log.contains(unwanted), "{unwanted} in {log}");
    }

    fs::remove_dir_all(root.path("etc/config/system.uniwrt")).unwrap();
    let retry = root.run(&["rollback", "j1"]);
    assert!(
        retry.status.success(),
        "{}{}",
        String::from_utf8_lossy(&retry.stdout),
        String::from_utf8_lossy(&retry.stderr)
    );
    assert_eq!(root.read("etc/config/system"), "snapshot\n");
    assert!(!root.path("etc/uniwrt/journal/j1").exists());
    assert!(!root.path("etc/uniwrt/journal/current").exists());
    assert!(
        root.read("etc/uniwrt/journal/last")
            .contains("\"outcome\":\"rolled_back\"")
    );
    let log = root.log();
    assert_eq!(log.matches("reload\n").count(), 1, "{log}");
    assert!(log.contains("service dnsmasq enable"), "{log}");
    assert!(log.contains("service dnsmasq start"), "{log}");
}

#[test]
fn a_bounce_that_cannot_write_its_journal_does_not_touch_the_ports() {
    let root = Root::new();
    root.write("etc/uniwrt/journal/j2/state", "applied\n");
    root.write("etc/uniwrt/journal/current", "j2\n");
    fs::create_dir_all(root.path("sys/class/net/uwa")).unwrap();
    // A directory at the atomic write's temp path fails it, leaving the journal as it was.
    fs::create_dir_all(root.path("etc/uniwrt/journal/j2/bounce.tmp")).unwrap();
    let failed = root.run(&["bounce", "1", "uwa"]);
    assert_failed(&failed);
    assert!(!root.path("etc/uniwrt/journal/j2/bounce").exists());
    assert!(!root.log().contains("ip "));

    fs::remove_dir_all(root.path("etc/uniwrt/journal/j2/bounce.tmp")).unwrap();
    let ok = root.run(&["bounce", "1", "uwa"]);
    assert!(
        ok.status.success(),
        "{}",
        String::from_utf8_lossy(&ok.stdout)
    );
    assert_eq!(root.read("etc/uniwrt/journal/j2/bounce"), "1\nuwa\n");
    for _ in 0..50 {
        let log = root.log();
        if log.contains("ip link set uwa down") && log.contains("ip link set uwa up") {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let log = root.log();
    assert!(log.contains("ip link set uwa down"), "{log}");
    assert!(log.contains("ip link set uwa up"), "{log}");
}

#[test]
fn an_oversized_put_leaves_no_partial_package() {
    let root = Root::new();
    root.write("var/run/uniwrt/txn/t1/config/keep", "x");
    fs::remove_file(root.path("var/run/uniwrt/txn/t1/config/keep")).unwrap();
    let big = vec![b'x'; 1024 * 1024 + 10];
    let failed = root.run_input(&["put", "t1", "system"], &big);
    assert_failed(&failed);
    assert!(
        String::from_utf8_lossy(&failed.stdout).contains("too_large"),
        "{}",
        String::from_utf8_lossy(&failed.stdout)
    );
    assert!(!root.path("var/run/uniwrt/txn/t1/config/system").exists());
    assert_eq!(
        fs::read_dir(root.path("var/run/uniwrt/txn/t1/config"))
            .unwrap()
            .count(),
        0,
        "no partial or temporary file stays"
    );
    let ok = root.run_input(&["put", "t1", "system"], b"config system\n");
    assert!(
        ok.status.success(),
        "{}{}",
        String::from_utf8_lossy(&ok.stdout),
        String::from_utf8_lossy(&ok.stderr)
    );
    assert_eq!(
        root.read("var/run/uniwrt/txn/t1/config/system"),
        "config system\n"
    );
    // A declared length that the stdin didn't meet leaves the previous package untouched.
    let short = root.run_input(&["put", "t1", "system", "100"], b"config system\n");
    assert_failed(&short);
    assert!(
        String::from_utf8_lossy(&short.stdout).contains("arrived truncated"),
        "{}",
        String::from_utf8_lossy(&short.stdout)
    );
    assert_eq!(
        root.read("var/run/uniwrt/txn/t1/config/system"),
        "config system\n"
    );
}

#[test]
fn the_footprint_keep_list_is_separate_from_the_packages() {
    let root = Root::new();
    root.write("etc/rc.common", "# stub\n");
    root.write("lib/upgrade/keep.d/uniwrt", "/usr/bin/uniwrt\n");
    let footprint = root.path("footprint");
    fs::create_dir_all(&footprint).unwrap();
    fs::write(footprint.join("txn"), "#!/bin/sh\n").unwrap();
    fs::write(footprint.join("uniwrt-guard"), "#!/bin/sh\nexit 0\n").unwrap();
    fs::write(footprint.join("uniwrt-hotplug"), "# hook\n").unwrap();
    fs::write(footprint.join("VERSION"), "v1\n").unwrap();
    fs::set_permissions(
        footprint.join("uniwrt-guard"),
        fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    let installed = root.run(&["install", footprint.to_str().unwrap()]);
    assert!(
        installed.status.success(),
        "{}{}",
        String::from_utf8_lossy(&installed.stdout),
        String::from_utf8_lossy(&installed.stderr)
    );
    assert_eq!(root.read("lib/upgrade/keep.d/uniwrt"), "/usr/bin/uniwrt\n");
    let keep = root.read("lib/upgrade/keep.d/uniwrt-txn");
    assert!(keep.contains("/etc/uniwrt/"), "{keep}");
    assert!(keep.contains("/etc/init.d/uniwrt-guard"), "{keep}");
    assert!(keep.contains("/etc/hotplug.d/iface/90-uniwrt"), "{keep}");
    assert!(keep.contains("/lib/upgrade/keep.d/uniwrt-txn"), "{keep}");

    let removed = root.run(&["uninstall"]);
    assert!(
        removed.status.success(),
        "{}{}",
        String::from_utf8_lossy(&removed.stdout),
        String::from_utf8_lossy(&removed.stderr)
    );
    assert_eq!(root.read("lib/upgrade/keep.d/uniwrt"), "/usr/bin/uniwrt\n");
    assert!(!root.path("lib/upgrade/keep.d/uniwrt-txn").exists());
    assert!(!root.path("etc/uniwrt").exists());
}

#[test]
fn a_confirmed_journal_left_behind_does_not_block_a_new_operation() {
    let root = Root::new();
    root.write("etc/uniwrt/journal/j8/state", "confirmed\n");
    root.write("etc/uniwrt/journal/j8/config/system", "snapshot\n");
    root.write("etc/uniwrt/journal/current", "j8\n");
    let staged = root.run(&["stage", "j9"]);
    assert!(
        staged.status.success(),
        "{}{}",
        String::from_utf8_lossy(&staged.stdout),
        String::from_utf8_lossy(&staged.stderr)
    );
    assert!(!root.path("etc/uniwrt/journal/current").exists());
    assert!(!root.path("etc/uniwrt/journal/j8").exists());
    assert!(
        root.read("etc/uniwrt/journal/last")
            .contains("\"id\":\"j8\",\"outcome\":\"confirmed\"")
    );

    let root = Root::new();
    root.write("etc/rc.common", "# stub\n");
    let footprint = root.path("footprint");
    fs::create_dir_all(&footprint).unwrap();
    fs::write(footprint.join("txn"), "#!/bin/sh\n").unwrap();
    fs::write(footprint.join("uniwrt-guard"), "#!/bin/sh\nexit 0\n").unwrap();
    fs::write(footprint.join("uniwrt-hotplug"), "# hook\n").unwrap();
    fs::write(footprint.join("VERSION"), "v1\n").unwrap();
    fs::set_permissions(
        footprint.join("uniwrt-guard"),
        fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    root.write("etc/uniwrt/journal/j8/state", "confirmed\n");
    root.write("etc/uniwrt/journal/current", "j8\n");
    let installed = root.run(&["install", footprint.to_str().unwrap()]);
    assert!(
        installed.status.success(),
        "{}{}",
        String::from_utf8_lossy(&installed.stdout),
        String::from_utf8_lossy(&installed.stderr)
    );
    assert!(!root.path("etc/uniwrt/journal/current").exists());
    assert!(!root.path("etc/uniwrt/journal/j8").exists());
    assert!(
        root.read("etc/uniwrt/journal/last")
            .contains("\"id\":\"j8\",\"outcome\":\"confirmed\"")
    );
}

#[test]
fn a_confirm_that_cannot_write_its_outcome_still_succeeds_and_keeps_the_transaction_for_boot() {
    let root = Root::new();
    root.write("etc/uniwrt/journal/j5/state", "applied\n");
    root.write("etc/uniwrt/journal/current", "j5\n");
    // A directory where the outcome is written fails it, as full flash would.
    fs::create_dir_all(root.path("etc/uniwrt/journal/last.tmp")).unwrap();
    let confirm = root.run(&["confirm", "j5"]);
    // Confirmed is terminal: the confirm succeeds, so the controller never tries to roll it
    // back; the journal stays for boot (or the timer) to finish when the flash works again.
    assert!(
        confirm.status.success(),
        "{}{}",
        String::from_utf8_lossy(&confirm.stdout),
        String::from_utf8_lossy(&confirm.stderr)
    );
    assert!(String::from_utf8_lossy(&confirm.stdout).contains("\"ok\""));
    assert_eq!(root.read("etc/uniwrt/journal/j5/state"), "confirmed\n");
    assert_eq!(root.read("etc/uniwrt/journal/current"), "j5\n");
    assert!(!root.path("etc/uniwrt/journal/last").exists());

    // At boot the confirmed transaction is finished once the flash works again.
    fs::remove_dir_all(root.path("etc/uniwrt/journal/last.tmp")).unwrap();
    let boot = root.run(&["boot"]);
    assert!(
        boot.status.success(),
        "{}",
        String::from_utf8_lossy(&boot.stderr)
    );
    assert!(!root.path("etc/uniwrt/journal/current").exists());
    assert!(
        root.read("etc/uniwrt/journal/last")
            .contains("\"outcome\":\"confirmed\"")
    );
    assert!(!root.path("etc/uniwrt/journal/j5").exists());
}

#[test]
fn a_confirmed_transaction_is_never_rolled_back_by_its_timer_or_a_rollback_request() {
    let root = Root::new();
    root.service("dnsmasq");
    root.service("uniwrt-guard");
    root.write("etc/config/system", "applied\n");
    root.write("etc/uniwrt/journal/j6/config/system", "snapshot\n");
    root.write("etc/uniwrt/journal/j6/state", "applied\n");
    root.write("etc/uniwrt/journal/j6/deadline", "0\n");
    root.write("etc/uniwrt/journal/j6/before", "dnsmasq on\n");
    root.write("etc/uniwrt/journal/j6/services", "dnsmasq off\n");
    root.write("etc/uniwrt/journal/current", "j6\n");
    fs::create_dir_all(root.path("etc/uniwrt/journal/last.tmp")).unwrap();
    let confirmed = root.run(&["confirm", "j6"]);
    assert!(
        confirmed.status.success(),
        "{}{}",
        String::from_utf8_lossy(&confirmed.stdout),
        String::from_utf8_lossy(&confirmed.stderr)
    );
    assert_eq!(root.read("etc/uniwrt/journal/j6/state"), "confirmed\n");
    assert_eq!(root.read("etc/uniwrt/journal/current"), "j6\n");

    // Nor may an explicit rollback undo it: it is refused with its own code.
    let rollback = root.run(&["rollback", "j6"]);
    assert!(
        !rollback.status.success(),
        "{}{}",
        String::from_utf8_lossy(&rollback.stdout),
        String::from_utf8_lossy(&rollback.stderr)
    );
    assert!(
        String::from_utf8_lossy(&rollback.stdout).contains("\"code\":\"confirmed\""),
        "{}",
        String::from_utf8_lossy(&rollback.stdout)
    );
    assert_eq!(root.read("etc/config/system"), "applied\n");
    assert_eq!(root.read("etc/uniwrt/journal/j6/state"), "confirmed\n");
    assert_eq!(root.read("etc/uniwrt/journal/current"), "j6\n");
    let log = root.log();
    assert!(!log.contains("reload\n"), "{log}");
    assert!(!log.contains("service dnsmasq"), "{log}");

    // The confirmed timer keeps retrying on its backoff; once the flash works again it finishes
    // and cleans the confirmed journal without restoring the snapshot or reloading anything.
    let blocker = root.path("etc/uniwrt/journal/last.tmp");
    let sleeps = root.path("sleeps");
    let sleep = root.path("bin/sleep");
    fs::write(
        &sleep,
        format!(
            "#!/bin/sh\necho x >>{sleeps}\nn=$(wc -l <{sleeps})\n[ $n -lt 3 ] || rm -rf {blocker}\n",
            sleeps = sleeps.display(),
            blocker = blocker.display(),
        ),
    )
    .unwrap();
    fs::set_permissions(&sleep, fs::Permissions::from_mode(0o755)).unwrap();
    let timer = root.run(&["wait", "j6"]);
    assert!(
        timer.status.success(),
        "{}{}",
        String::from_utf8_lossy(&timer.stdout),
        String::from_utf8_lossy(&timer.stderr)
    );
    assert!(
        fs::read_to_string(&sleeps).unwrap().lines().count() >= 3,
        "the timer retried"
    );
    assert_eq!(root.read("etc/config/system"), "applied\n");
    assert!(!root.path("etc/uniwrt/journal/current").exists());
    assert!(!root.path("etc/uniwrt/journal/j6").exists());
    assert!(
        root.read("etc/uniwrt/journal/last")
            .contains("\"outcome\":\"confirmed\"")
    );
    let log = root.log();
    assert!(!log.contains("reload\n"), "{log}");
    assert!(!log.contains("service dnsmasq"), "{log}");
}

#[test]
fn a_reload_that_cannot_mark_it_applied_stays_reloading() {
    let root = Root::new();
    root.service("dnsmasq");
    root.write("etc/uniwrt/journal/j3/state", "reloading\n");
    root.write("etc/uniwrt/journal/j3/before", "dnsmasq off\n");
    root.write("etc/uniwrt/journal/j3/services", "dnsmasq off\n");
    root.write("etc/uniwrt/journal/current", "j3\n");
    fs::create_dir_all(root.path("etc/uniwrt/journal/j3/state.tmp")).unwrap();
    let failed = root.run(&["reload", "j3"]);
    assert!(!failed.status.success());
    assert_eq!(root.read("etc/uniwrt/journal/j3/state"), "reloading\n");
    assert!(root.log().contains("reload\n"));

    fs::remove_dir_all(root.path("etc/uniwrt/journal/j3/state.tmp")).unwrap();
    let ok = root.run(&["reload", "j3"]);
    assert!(
        ok.status.success(),
        "{}",
        String::from_utf8_lossy(&ok.stdout)
    );
    assert_eq!(root.read("etc/uniwrt/journal/j3/state"), "applied\n");
}

#[test]
fn the_timer_retries_a_failed_restore_with_exponential_backoff() {
    let root = Root::new();
    root.service("dnsmasq");
    root.service("uniwrt-guard");
    root.write("etc/config/system", "applied\n");
    root.write("etc/uniwrt/journal/j4/config/system", "snapshot\n");
    root.write("etc/uniwrt/journal/j4/state", "applied\n");
    root.write("etc/uniwrt/journal/j4/before", "dnsmasq on\n");
    root.write("etc/uniwrt/journal/j4/services", "dnsmasq off\n");
    root.write("etc/uniwrt/journal/j4/deadline", "0\n");
    root.write("etc/uniwrt/journal/current", "j4\n");
    root.write("etc/config/system.uniwrt/x", "block\n");
    let blocker = root.path("etc/config/system.uniwrt");
    let sleeps = root.path("sleeps");
    let sleep = root.path("bin/sleep");
    let stub = [
        "#!/bin/sh",
        "echo \"sleep $1\" >>\"$LOG\"",
        &format!("n=$(cat {} 2>/dev/null || echo 0)", sleeps.display()),
        &format!("n=$((n + 1)); echo $n >{}", sleeps.display()),
        &format!("[ $n -lt 3 ] || rm -rf {}", blocker.display()),
    ]
    .join("\n")
        + "\n";
    fs::write(&sleep, stub).unwrap();
    fs::set_permissions(&sleep, fs::Permissions::from_mode(0o755)).unwrap();
    let output = root.run(&["wait", "j4"]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(root.read("etc/config/system"), "snapshot\n");
    let log = root.log();
    let sleeps: Vec<&str> = log
        .lines()
        .filter(|line| line.starts_with("sleep "))
        .collect();
    assert_eq!(
        sleeps,
        ["sleep 10", "sleep 20", "sleep 40", "sleep 2"],
        "{log}"
    );
    assert_eq!(log.matches("reload\n").count(), 1, "{log}");
    assert!(
        root.read("etc/uniwrt/journal/last")
            .contains("\"reason\":\"timeout\"")
    );
    assert!(!root.path("etc/uniwrt/journal/current").exists());
}
