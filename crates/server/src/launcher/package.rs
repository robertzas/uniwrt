//! The OpenWrt package the controller may run from (D-164, M10.3c3): when its package manager
//! installed it, upgrades without the self-upgrade come from that package manager, and the
//! settings live in `/etc/config/uniwrt`. Messages name what to do there.

use std::path::Path;

/// The package manager that installed this controller.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Package {
    /// OpenWrt 25.12 and later.
    Apk,
    /// OpenWrt 24.10.
    Opkg,
}

impl Package {
    /// The package manager whose records list the `uniwrt` package, if any.
    pub(crate) fn installed() -> Option<Self> {
        Self::installed_at(Path::new("/"))
    }

    fn installed_at(root: &Path) -> Option<Self> {
        if root.join("lib/apk/packages/uniwrt.list").is_file() {
            Some(Self::Apk)
        } else if root.join("usr/lib/opkg/info/uniwrt.control").is_file() {
            Some(Self::Opkg)
        } else {
            None
        }
    }

    /// The commands that upgrade the package from its feed.
    pub(crate) fn upgrade(self) -> &'static str {
        match self {
            Self::Apk => "apk update && apk upgrade uniwrt",
            Self::Opkg => "opkg update && opkg upgrade uniwrt",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_package_managers_records_name_it() {
        let root = tempfile::tempdir().unwrap();
        assert_eq!(Package::installed_at(root.path()), None);
        let opkg = root.path().join("usr/lib/opkg/info");
        std::fs::create_dir_all(&opkg).unwrap();
        std::fs::write(opkg.join("uniwrt.control"), "Package: uniwrt\n").unwrap();
        assert_eq!(Package::installed_at(root.path()), Some(Package::Opkg));
        let apk = root.path().join("lib/apk/packages");
        std::fs::create_dir_all(&apk).unwrap();
        std::fs::write(apk.join("uniwrt.list"), "/usr/bin/uniwrt\n").unwrap();
        assert_eq!(Package::installed_at(root.path()), Some(Package::Apk));
        assert!(Package::Apk.upgrade().contains("apk upgrade uniwrt"));
    }
}
