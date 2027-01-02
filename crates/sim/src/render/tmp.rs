//! A node's `/tmp`, in RAM: what the controller uploads there (the DNS blocklist, D-133), gone
//! when the node boots again; and the commands that tend it, answered as OpenWrt's busybox and
//! procd would (`mkdir -p`, `rm -f`, `ubus call service signal`, `/etc/init.d/<service>
//! restart`).

use std::collections::{BTreeMap, BTreeSet};

use uniwrt_node::ExecOutput;

use super::commands::{failed, ok};

/// Mirror of the engine's pending-restart marker: set by the migration script, cleared by the
/// push after dnsmasq restarts; the services set reports no active list while it exists.
pub(crate) const RESTART_MARKER: &str = "/var/run/uniwrt-dnsmasq.d/.restarting";

/// The files and directories under `/tmp` since the node booted.
#[derive(Debug, Default)]
pub(crate) struct Tmp {
    booted_ms: i64,
    dirs: BTreeSet<String>,
    files: BTreeMap<String, Vec<u8>>,
}

impl Tmp {
    /// The file at `path`, if it was written since the node booted at `booted_ms`.
    pub(crate) fn file(&self, booted_ms: i64, path: &str) -> Option<&[u8]> {
        (self.booted_ms == booted_ms)
            .then(|| self.files.get(path).map(Vec::as_slice))
            .flatten()
    }

    /// Whether `path` exists since the node booted at `booted_ms`.
    pub(crate) fn exists(&self, booted_ms: i64, path: &str) -> bool {
        self.booted_ms == booted_ms && (self.files.contains_key(path) || self.dirs.contains(path))
    }

    /// Removes `path` as `rm -f` does; past boot, nothing stays anyway.
    pub(crate) fn remove(&mut self, booted_ms: i64, path: &str) {
        self.since(booted_ms);
        self.files.remove(path);
    }

    /// Creates `dir` and its parents under `/tmp` or `/var/run`, as `mkdir -p` does.
    pub(crate) fn mkdir_p(&mut self, booted_ms: i64, dir: &str) {
        self.since(booted_ms);
        let root = ["/tmp", "/var/run"]
            .into_iter()
            .find(|root| {
                dir.strip_prefix(root)
                    .is_some_and(|rest| rest.starts_with('/'))
            })
            .unwrap_or("/tmp");
        let mut at = String::from(root);
        for part in dir
            .strip_prefix(root)
            .unwrap_or(dir)
            .trim_start_matches('/')
            .split('/')
        {
            at.push('/');
            at.push_str(part);
            self.dirs.insert(at.clone());
        }
    }

    /// Writes `path` whole, as the agent's upload does; its directory must exist.
    pub(crate) fn write(
        &mut self,
        booted_ms: i64,
        path: &str,
        data: Vec<u8>,
    ) -> Result<(), String> {
        let parent = path.rsplit_once('/').map_or("", |(dir, _)| dir);
        self.since(booted_ms);
        if parent != "/tmp" && parent != "/var/run" && !self.dirs.contains(parent) {
            return Err(format!("{parent}: No such file or directory"));
        }
        self.files.insert(path.to_owned(), data);
        Ok(())
    }

    /// Forgets what was there before a boot.
    fn since(&mut self, booted_ms: i64) {
        if self.booted_ms != booted_ms {
            *self = Self {
                booted_ms,
                ..Self::default()
            };
        }
    }
}

/// Whether `path` lies under `/tmp` or `/var/run` (both in RAM on OpenWrt), without climbing
/// out of it.
pub(crate) fn under_tmp(path: &str) -> bool {
    ["/tmp/", "/var/run/"].iter().any(|root| {
        path.strip_prefix(root).is_some_and(|rest| {
            !rest.is_empty() && !rest.split('/').any(|p| p.is_empty() || p == "..")
        })
    })
}

/// Answers the commands that tend `/tmp` and restart services; `None` for any other.
pub(crate) fn exec(
    argv: &[&str],
    tmp: &mut Tmp,
    booted_ms: i64,
    services: &mut BTreeMap<String, bool>,
) -> Option<ExecOutput> {
    match argv {
        ["mkdir", "-p", dirs @ ..] if !dirs.is_empty() && dirs.iter().all(|d| under_tmp(d)) => {
            for dir in dirs {
                tmp.mkdir_p(booted_ms, dir);
            }
            Some(ok(Vec::new()))
        }
        ["chmod", mode, path, ..] if (*mode == "755" || *mode == "0755") && under_tmp(path) => {
            Some(ok(Vec::new()))
        }
        ["rm", "-f", paths @ ..] if paths.iter().all(|p| under_tmp(p)) => {
            tmp.since(booted_ms);
            for path in paths {
                tmp.remove(booted_ms, path);
            }
            Some(ok(Vec::new()))
        }
        // procd signals the service's running instances; one that doesn't run is no error.
        ["ubus", "call", "service", "signal", message] => {
            let message: serde_json::Value = serde_json::from_str(message).ok()?;
            let known = message["name"]
                .as_str()
                .is_some_and(|name| services.contains_key(name));
            Some(if known {
                ok(Vec::new())
            } else {
                failed(4, "Command failed: Not found\n".to_owned())
            })
        }
        [script, "restart"] => {
            let name = script.strip_prefix("/etc/init.d/")?;
            let running = services.get_mut(name)?;
            *running = true;
            Some(ok(Vec::new()))
        }
        _ => None,
    }
}
