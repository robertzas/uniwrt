//! The package managers (D-100): opkg on OpenWrt 24.10 and before, apk from 25.12. Jobs get
//! every command on a node's packages from here, so none spells either tool: refreshing the
//! index ([`update`]), installing ([`install`]), and the installed packages read from the
//! database without running the manager ([`inventory`], parsed by [`parse`]): opkg's status
//! file, or apk's installed database plus its world file (the packages wanted on purpose). Only
//! the fields needed are sent, through `grep`. [`retried`] tries a command up to three times. The package manager UI (D-139) adds
//! [`upgrade`], [`uninstall`], what the feeds offer ([`catalog`]) and dry runs ([`dry_run`]). Detection is the agent's (`capabilities.uc`:
//! the facts' `package_manager`). The wpad swap's offline commands stay in [`crate::wpad`]. The
//! callers send every package manager command through [`via`] (D-147): the controller's feed
//! mirror where it serves.

pub mod catalog;
pub mod dry_run;
pub mod feeds;
pub mod via;

use std::collections::BTreeSet;

use uniwrt_model::{facts::PackageManager, inventory::Package};

/// The manager's command.
pub fn tool(manager: PackageManager) -> &'static str {
    match manager {
        PackageManager::Opkg => "opkg",
        PackageManager::Apk => "apk",
    }
}

/// Refreshes the index from the feeds.
pub fn update(manager: PackageManager) -> Vec<String> {
    vec![tool(manager).to_owned(), "update".to_owned()]
}

/// Runs a command (`$@`) up to three times, 5 and then 10 s apart, until it succeeds: for an
/// index update before anything changes, since OpenWrt's download server cuts off downloads now
/// and then (seen for hours on 2026-12-08).
pub const RETRY: &str =
    r#"for wait in 5 10 0; do "$@" && exit 0; [ "$wait" = 0 ] && exit 1; sleep "$wait"; done"#;

/// `argv` run by [`RETRY`].
pub fn retried(argv: Vec<String>) -> Vec<String> {
    ["sh", "-c", RETRY, "sh"]
        .into_iter()
        .map(str::to_owned)
        .chain(argv)
        .collect()
}

/// The command a [`retried`] one runs; `None` for another command.
pub fn unretried(argv: &[String]) -> Option<&[String]> {
    match argv {
        [sh, c, script, name, command @ ..]
            if sh == "sh" && c == "-c" && script == RETRY && name == "sh" =>
        {
            Some(command)
        }
        _ => None,
    }
}

/// Installs `packages` from the feeds (refreshed first by [`update`]).
pub fn install<S: AsRef<str>>(manager: PackageManager, packages: &[S]) -> Vec<String> {
    let add = match manager {
        PackageManager::Opkg => "install",
        PackageManager::Apk => "add",
    };
    [tool(manager), add]
        .into_iter()
        .chain(packages.iter().map(AsRef::as_ref))
        .map(str::to_owned)
        .collect()
}

/// Removes `packages` (an official image's defaults the node had removed, D-124).
pub fn remove<S: AsRef<str>>(manager: PackageManager, packages: &[S]) -> Vec<String> {
    let del = match manager {
        PackageManager::Opkg => "remove",
        PackageManager::Apk => "del",
    };
    [tool(manager), del]
        .into_iter()
        .chain(packages.iter().map(AsRef::as_ref))
        .map(str::to_owned)
        .collect()
}

/// Removes `packages` with the dependencies only they needed (apk's `del` does so by itself);
/// either refuses one that another package depends on.
pub fn uninstall<S: AsRef<str>>(manager: PackageManager, packages: &[S]) -> Vec<String> {
    let mut argv = remove(manager, packages);
    if manager == PackageManager::Opkg {
        argv.insert(2, "--autoremove".to_owned());
    }
    argv
}

/// Upgrades `packages` to the feeds' versions (refreshed first by [`update`]).
pub fn upgrade<S: AsRef<str>>(manager: PackageManager, packages: &[S]) -> Vec<String> {
    [tool(manager), "upgrade"]
        .into_iter()
        .chain(packages.iter().map(AsRef::as_ref))
        .map(str::to_owned)
        .collect()
}

/// The commands whose outputs [`parse`] reads, in order.
pub fn inventory(manager: PackageManager) -> Vec<Vec<&'static str>> {
    match manager {
        PackageManager::Opkg => vec![vec![
            "grep",
            "-E",
            "^(Package|Version|Status):",
            "/usr/lib/opkg/status",
        ]],
        PackageManager::Apk => vec![
            vec!["grep", "-E", "^[PV]:", "/lib/apk/db/installed"],
            vec!["cat", "/etc/apk/world"],
        ],
    }
}

/// The packages in the outputs of [`inventory`], sorted by name.
pub fn parse(manager: PackageManager, outputs: &[String]) -> Vec<Package> {
    let mut packages = match manager {
        PackageManager::Opkg => opkg(outputs.first().map_or("", String::as_str)),
        PackageManager::Apk => apk(
            outputs.first().map_or("", String::as_str),
            outputs.get(1).map_or("", String::as_str),
        ),
    };
    packages.sort_by(|a, b| a.name.cmp(&b.name));
    packages
}

/// opkg's status: a `Package:` line starts each package; `Status: install user installed` marks
/// one installed on purpose, `install ok installed` a dependency.
fn opkg(status: &str) -> Vec<Package> {
    let mut packages = Vec::new();
    let mut current: Option<(Package, bool)> = None;
    let mut finish = |current: Option<(Package, bool)>| {
        if let Some((package, true)) = current {
            packages.push(package);
        }
    };
    for line in status.lines() {
        let Some((field, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        match field {
            "Package" => {
                finish(current.take());
                current = Some((
                    Package {
                        name: value.to_owned(),
                        version: String::new(),
                        explicit: false,
                    },
                    false,
                ));
            }
            "Version" => {
                if let Some((package, _)) = &mut current {
                    value.clone_into(&mut package.version);
                }
            }
            "Status" => {
                if let Some((package, installed)) = &mut current {
                    let words: Vec<_> = value.split_whitespace().collect();
                    *installed = words.last() == Some(&"installed");
                    package.explicit = words.contains(&"user");
                }
            }
            _ => {}
        }
    }
    finish(current);
    packages
}

/// apk's installed database (`P:` name, `V:` version per package) and its world file: one
/// dependency per line, a name optionally followed by a version constraint.
fn apk(installed: &str, world: &str) -> Vec<Package> {
    let wanted: BTreeSet<&str> = world
        .split_whitespace()
        .filter(|entry| !entry.starts_with('!'))
        .map(|entry| entry.split(['=', '<', '>', '~']).next().unwrap_or(entry))
        .collect();
    let mut packages: Vec<Package> = Vec::new();
    for line in installed.lines() {
        if let Some(name) = line.strip_prefix("P:") {
            packages.push(Package {
                name: name.to_owned(),
                version: String::new(),
                explicit: wanted.contains(name),
            });
        } else if let (Some(version), Some(package)) =
            (line.strip_prefix("V:"), packages.last_mut())
        {
            version.clone_into(&mut package.version);
        }
    }
    packages
}

#[cfg(test)]
mod tests {
    use uniwrt_model::{facts::PackageManager, inventory::Package};

    use super::{install, parse, retried, uninstall, unretried, update, upgrade};

    fn package(name: &str, version: &str, explicit: bool) -> Package {
        Package {
            name: name.to_owned(),
            version: version.to_owned(),
            explicit,
        }
    }

    #[test]
    fn a_retried_command_runs_until_it_succeeds_three_times_at_most() {
        let argv = retried(update(PackageManager::Apk));
        assert_eq!(unretried(&argv), Some(&update(PackageManager::Apk)[..]));
        assert_eq!(unretried(&update(PackageManager::Apk)), None);
        let dir = std::env::temp_dir().join(format!("uniwrt-retry-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let count = dir.join("count");
        // Fails once, then succeeds: two runs, one wait of 5 s.
        let flaky = format!("echo x >>{0}; [ $(wc -l <{0}) -ge 2 ]", count.display());
        let ran = |script: &str| {
            let mut argv = retried(vec!["sh".to_owned(), "-c".to_owned(), script.to_owned()]);
            let program = argv.remove(0);
            std::process::Command::new(program)
                .args(argv)
                .status()
                .unwrap()
                .success()
        };
        assert!(ran(&flaky));
        assert_eq!(std::fs::read_to_string(&count).unwrap().lines().count(), 2);
        std::fs::remove_file(&count).unwrap();
        // Always fails: three runs, then the failure.
        let failing = format!("echo x >>{}; false", count.display());
        assert!(!ran(&failing));
        assert_eq!(std::fs::read_to_string(&count).unwrap().lines().count(), 3);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn each_manager_refreshes_and_installs_with_its_own_words() {
        assert_eq!(update(PackageManager::Apk), ["apk", "update"]);
        assert_eq!(update(PackageManager::Opkg), ["opkg", "update"]);
        assert_eq!(
            install(PackageManager::Apk, &["sqm-scripts", "kmod-sched-cake"]),
            ["apk", "add", "sqm-scripts", "kmod-sched-cake"]
        );
        assert_eq!(
            install(PackageManager::Opkg, &["mwan3".to_owned()]),
            ["opkg", "install", "mwan3"]
        );
        assert_eq!(
            uninstall(PackageManager::Apk, &["tcpdump"]),
            ["apk", "del", "tcpdump"]
        );
        assert_eq!(
            uninstall(PackageManager::Opkg, &["tcpdump"]),
            ["opkg", "remove", "--autoremove", "tcpdump"]
        );
        assert_eq!(
            upgrade(PackageManager::Opkg, &["dnsmasq"]),
            ["opkg", "upgrade", "dnsmasq"]
        );
    }

    #[test]
    fn opkg_status_marks_user_installed_packages_and_skips_removed_ones() {
        let status = "\
Package: dropbear
Version: 2024.86-r3
Status: install ok installed
Package: luci
Version: 25.012.12345~abcdef
Status: install user installed
Package: gone
Version: 1.0
Status: deinstall ok not-installed
Package: base-files
Version: 1674~443ec4032a
Status: install ok installed
";
        assert_eq!(
            parse(PackageManager::Opkg, &[status.to_owned()]),
            [
                package("base-files", "1674~443ec4032a", false),
                package("dropbear", "2024.86-r3", false),
                package("luci", "25.012.12345~abcdef", true),
            ]
        );
    }

    #[test]
    fn apk_marks_the_packages_in_world_whatever_their_constraint() {
        let installed =
            "P:dropbear\nV:2025.89-r3\nP:base-files\nV:1718~981c978eff\nP:libc\nV:1.2.5-r5\n";
        let world = "base-files=1718~981c978eff\ndropbear\n!ppp\n";
        assert_eq!(
            parse(
                PackageManager::Apk,
                &[installed.to_owned(), world.to_owned()]
            ),
            [
                package("base-files", "1718~981c978eff", true),
                package("dropbear", "2025.89-r3", true),
                package("libc", "1.2.5-r5", false),
            ]
        );
    }
}
