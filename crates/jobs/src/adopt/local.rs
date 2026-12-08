//! The gateway this controller runs on (features/adoption.md, Path F; D-166): installed as a
//! package on its OpenWrt gateway (D-164), the controller adopts that router over loopback in one
//! step. It runs as root there, so it reads what it needs from the router's own files rather
//! than asking the user: the release, whether root has a password, and the dropbear server that
//! answers on loopback. It installs its own key into dropbear's `authorized_keys`, and trusts the
//! host key that loopback presents, since only root may listen on a port below 1024 (a server on
//! a higher port isn't trusted, nor one bound to another network). A router whose root has no
//! password takes the usual path instead: the job logs in without one, installs the key and sets
//! a random password, which the vault keeps.

use std::{
    io::Write as _,
    os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _},
    path::{Path, PathBuf},
};

use uniwrt_node::Target;

use super::check;

/// Where the controller logs in to the router it runs on.
pub(crate) const LOOPBACK: &str = "127.0.0.1";

/// The router's file system, as the controller sees it: `/` on the router, a directory in tests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalHost {
    root: PathBuf,
}

/// The router this controller runs on, as its files describe it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalGateway {
    /// Root at loopback, on the port of the dropbear server that answers there.
    pub target: Target,
    /// Root has no password: the job sets a random one.
    pub blank: bool,
    pub model: Option<String>,
    pub hostname: Option<String>,
    /// `OpenWrt 24.10.8`.
    pub release: String,
    /// Why adoption refuses the release, if it does (D-145: it can be overridden).
    pub unsupported: Option<String>,
    /// Why the controller can't adopt it over loopback, if it can't, for people.
    pub unreachable: Option<String>,
}

impl LocalHost {
    /// The router's own file system.
    pub fn system() -> Self {
        Self::at("/")
    }

    /// Files under `root` stand in for the router's.
    pub fn at(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    fn path(&self, file: &str) -> PathBuf {
        self.root.join(file.trim_start_matches('/'))
    }

    async fn text(&self, file: &str) -> Option<String> {
        tokio::fs::read_to_string(self.path(file)).await.ok()
    }

    /// The router, when the controller runs on OpenWrt (`/etc/openwrt_release` is there).
    pub async fn read(&self) -> Option<LocalGateway> {
        let openwrt_release = self.text("/etc/openwrt_release").await?;
        let sources = check::ReleaseSources {
            openwrt_release: Some(openwrt_release),
            ..check::ReleaseSources::default()
        };
        let (release, unsupported) = match check::release(&sources) {
            Ok(release) => (release, None),
            Err(refused) => (refused.release, Some(refused.why)),
        };
        let line = |text: Option<String>| {
            text.map(|text| text.trim().to_owned())
                .filter(|text| !text.is_empty())
        };
        let shadow = self.text("/etc/shadow").await;
        let dropbear = self.text("/etc/config/dropbear").await;
        let (port, mut unreachable) = loopback_server(dropbear.as_deref());
        if shadow.is_none() && unreachable.is_none() {
            unreachable = Some(
                "The controller can't read /etc/shadow, so it doesn't run as root: it can't \
                 install its key"
                    .to_owned(),
            );
        }
        Some(LocalGateway {
            target: Target::new(LOOPBACK, port),
            blank: shadow.as_deref().is_some_and(root_without_password),
            model: line(self.text("/tmp/sysinfo/model").await),
            hostname: line(self.text("/proc/sys/kernel/hostname").await),
            release,
            unsupported,
            unreachable,
        })
    }

    /// Adds the controller's key (`line`) to dropbear's `authorized_keys` unless it is there,
    /// as the adopt job's script does over SSH: the file's last line kept whole, the file 0600
    /// and `/etc/dropbear` 0700, both root's. Whether it was added.
    pub(crate) async fn install_key(&self, line: &str) -> std::io::Result<bool> {
        let dir = self.path("/etc/dropbear");
        let line = line.to_owned();
        tokio::task::spawn_blocking(move || install_key(&dir, &line))
            .await
            .map_err(std::io::Error::other)?
    }
}

fn install_key(dir: &Path, line: &str) -> std::io::Result<bool> {
    let file = dir.join("authorized_keys");
    std::fs::create_dir_all(dir)?;
    let held = match std::fs::read_to_string(&file) {
        Ok(held) => held,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(err) => return Err(err),
    };
    let added = !held.lines().any(|held| held == line);
    if added {
        let mut out = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(&file)?;
        let gap = if held.is_empty() || held.ends_with('\n') {
            ""
        } else {
            "\n"
        };
        out.write_all(format!("{gap}{line}\n").as_bytes())?;
        out.sync_all()?;
    }
    // Dropbear refuses keys from a file or directory others can write (D-157).
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600))?;
    if rustix::process::geteuid().is_root() {
        std::os::unix::fs::chown(dir, Some(0), Some(0))?;
        std::os::unix::fs::chown(&file, Some(0), Some(0))?;
    }
    Ok(added)
}

/// Whether `/etc/shadow` gives root no password (factory defaults: `root:::0:99999:7:::`).
fn root_without_password(shadow: &str) -> bool {
    shadow
        .lines()
        .find_map(|line| line.strip_prefix("root:"))
        .is_some_and(|rest| rest.split(':').next() == Some(""))
}

/// The port of the dropbear server that answers on loopback: the first enabled one that
/// listens on every address of every device; else 22 and why none does.
fn loopback_server(dropbear: Option<&str>) -> (u16, Option<String>) {
    const DEFAULT: u16 = 22;
    let Some(package) = dropbear.and_then(|text| uniwrt_uci::parse("dropbear", text).ok()) else {
        return (
            DEFAULT,
            Some("The controller can't read /etc/config/dropbear".to_owned()),
        );
    };
    let enabled: Vec<_> = package
        .sections_of("dropbear")
        .filter(|section| section.option("enable") != Some("0"))
        .collect();
    let bound = |section: &uniwrt_uci::Section, option: &str| {
        section
            .option(option)
            .filter(|value| !value.is_empty())
            .map(ToOwned::to_owned)
    };
    let open = enabled.iter().find(|section| {
        bound(section, "Interface").is_none() && bound(section, "DirectInterface").is_none()
    });
    let Some(section) = open else {
        let why = match enabled.first() {
            None => "No dropbear server is enabled in /etc/config/dropbear".to_owned(),
            Some(section) => {
                let network = bound(section, "DirectInterface")
                    .or_else(|| bound(section, "Interface"))
                    .unwrap_or_default();
                format!(
                    "Dropbear answers only on the {network} network, not on loopback: remove its \
                     Interface and DirectInterface options (/etc/config/dropbear), restart it, \
                     and look again"
                )
            }
        };
        return (DEFAULT, Some(why));
    };
    let port = match section.option("Port") {
        None | Some("") => DEFAULT,
        Some(port) => match port.parse::<u16>() {
            Ok(port) if port > 0 => port,
            _ => {
                return (
                    DEFAULT,
                    Some(format!("Dropbear's port {port} isn't a port")),
                );
            }
        },
    };
    if port >= 1024 {
        return (
            port,
            Some(format!(
                "Dropbear listens on port {port}: from 1024 up any program may listen, so the \
                 controller can't trust what answers there. Adopt the router from Devices, with \
                 its address and host key, or move dropbear below 1024"
            )),
        );
    }
    (port, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DROPBEAR: &str = "config dropbear 'main'\n\toption enable '1'\n\toption PasswordAuth 'on'\n\toption Port '22'\n";

    #[test]
    fn root_without_a_password_is_an_empty_second_field() {
        assert!(root_without_password(
            "root:::0:99999:7:::\ndaemon:*:0:0:99999:7:::\n"
        ));
        assert!(!root_without_password(
            "root:$1$abc$def:20000:0:99999:7:::\n"
        ));
        assert!(!root_without_password("daemon:::0:0:99999:7:::\n"));
        assert!(!root_without_password(""));
    }

    #[test]
    fn the_server_on_loopback_is_the_first_unbound_one() {
        assert_eq!(loopback_server(Some(DROPBEAR)), (22, None));
        let two = "config dropbear\n\toption Interface 'lan'\n\toption Port '22'\n\
                   config dropbear\n\toption Port '222'\n";
        assert_eq!(loopback_server(Some(two)), (222, None));
        let off = "config dropbear\n\toption enable '0'\nconfig dropbear\n";
        assert_eq!(
            loopback_server(Some(off)),
            (22, None),
            "OpenWrt's default port"
        );
    }

    #[test]
    fn a_server_loopback_cant_trust_or_reach_says_why() {
        let (_, why) = loopback_server(Some("config dropbear\n\toption DirectInterface 'lan'\n"));
        assert!(why.unwrap().contains("only on the lan network"));
        let (port, why) = loopback_server(Some("config dropbear\n\toption Port '2222'\n"));
        assert_eq!(port, 2222);
        assert!(why.unwrap().contains("from 1024 up"));
        let (_, why) = loopback_server(Some("config dropbear\n\toption enable '0'\n"));
        assert!(why.unwrap().contains("No dropbear server"));
        assert!(loopback_server(None).1.unwrap().contains("can't read"));
    }

    #[tokio::test]
    async fn an_openwrt_root_is_read_from_its_files() {
        let dir = tempfile::tempdir().unwrap();
        let write = |file: &str, text: &str| {
            let path = dir.path().join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        let host = LocalHost::at(dir.path());
        assert_eq!(host.read().await, None, "not OpenWrt");

        write(
            "etc/openwrt_release",
            "DISTRIB_ID='OpenWrt'\nDISTRIB_RELEASE='24.10.8'\n",
        );
        write("etc/shadow", "root:::0:99999:7:::\n");
        write("etc/config/dropbear", DROPBEAR);
        write("tmp/sysinfo/model", "GL.iNet GL-MT6000\n");
        write("proc/sys/kernel/hostname", "gateway\n");
        let found = host.read().await.unwrap();
        assert_eq!(found.target, Target::new(LOOPBACK, 22));
        assert!(found.blank);
        assert_eq!(found.model.as_deref(), Some("GL.iNet GL-MT6000"));
        assert_eq!(found.hostname.as_deref(), Some("gateway"));
        assert_eq!(found.release, "OpenWrt 24.10.8");
        assert_eq!((found.unsupported, found.unreachable), (None, None));

        write(
            "etc/openwrt_release",
            "DISTRIB_ID='OpenWrt'\nDISTRIB_RELEASE='22.03.7'\n",
        );
        std::fs::remove_file(dir.path().join("etc/shadow")).unwrap();
        let found = host.read().await.unwrap();
        assert!(found.unsupported.is_some());
        assert!(!found.blank);
        assert!(found.unreachable.unwrap().contains("doesn't run as root"));
    }

    #[tokio::test]
    async fn the_key_is_added_once_after_a_whole_last_line() {
        let dir = tempfile::tempdir().unwrap();
        let host = LocalHost::at(dir.path());
        let keys = dir.path().join("etc/dropbear/authorized_keys");
        std::fs::create_dir_all(keys.parent().unwrap()).unwrap();
        std::fs::write(&keys, "ssh-ed25519 AAAA other").unwrap();
        std::fs::set_permissions(&keys, std::fs::Permissions::from_mode(0o666)).unwrap();

        assert!(host.install_key("ssh-ed25519 BBBB uniwrt").await.unwrap());
        assert!(!host.install_key("ssh-ed25519 BBBB uniwrt").await.unwrap());
        assert_eq!(
            std::fs::read_to_string(&keys).unwrap(),
            "ssh-ed25519 AAAA other\nssh-ed25519 BBBB uniwrt\n"
        );
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&keys), 0o600);
        assert_eq!(mode(keys.parent().unwrap()), 0o700);
    }
}
