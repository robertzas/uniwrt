//! The controller's own files that a firmware upgrade of the router it runs on must keep (D-166;
//! `JobsConfig::own_files`): its database, its master key's file, the binary it runs and the
//! launcher's state. Only when it runs from the OpenWrt package (its init script is there, and the
//! binary is the package's or a release the launcher staged in the data directory): otherwise
//! nothing would stop it for the flash or start it after, and the upgrade is refused.

use std::path::{Path, PathBuf};

use crate::serve::DATABASE;

/// The package's init script, which stops and starts the controller around the flash.
const INIT_SCRIPT: &str = "/etc/init.d/uniwrt";
/// The package's binary.
const PACKAGE_BINARY: &str = "/usr/bin/uniwrt";
/// Where the launcher stages releases in the data directory, and names them in `state.json`.
const STAGED: &str = "bin";

/// The files for this process, with `data_dir` and `key_file` as configured.
pub(crate) fn own_files(data_dir: &Path, key_file: &Path, demo: bool) -> Vec<PathBuf> {
    if demo {
        return Vec::new();
    }
    let exe = std::env::current_exe().ok();
    find(Path::new(INIT_SCRIPT), exe.as_deref(), data_dir, key_file)
}

fn find(init_script: &Path, exe: Option<&Path>, data_dir: &Path, key_file: &Path) -> Vec<PathBuf> {
    let staged = data_dir.join(STAGED);
    let Some(exe) = exe.filter(|_| init_script.exists()) else {
        return Vec::new();
    };
    // The data directory as configured, as sysupgrade's keep list names it: `exe` is resolved.
    let binary = if exe == Path::new(PACKAGE_BINARY) {
        exe.to_owned()
    } else {
        let canonical = std::fs::canonicalize(&staged).unwrap_or_else(|_| staged.clone());
        match (exe.parent(), exe.file_name()) {
            (Some(dir), Some(name)) if dir == canonical || dir == staged => staged.join(name),
            _ => return Vec::new(),
        }
    };
    let mut files = vec![data_dir.join(DATABASE)];
    if key_file.exists() {
        files.push(key_file.to_owned());
    }
    files.push(binary);
    let state = staged.join("state.json");
    if state.exists() {
        files.push(state);
    }
    files
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_package_s_files_or_none() {
        let dir = tempfile::tempdir().unwrap();
        let (init, data) = (dir.path().join("init"), dir.path().join("data"));
        let key = data.join("master.key");
        std::fs::create_dir_all(data.join("bin")).unwrap();
        std::fs::write(&key, "k").unwrap();
        let package = Path::new(PACKAGE_BINARY);
        // No init script: not the package's controller.
        assert_eq!(
            find(&init, Some(package), &data, &key),
            Vec::<PathBuf>::new()
        );

        std::fs::write(&init, "#!/bin/sh").unwrap();
        assert_eq!(
            find(&init, Some(package), &data, &key),
            vec![data.join("uniwrt.db"), key.clone(), package.to_owned()]
        );
        // A staged release, named as the data directory is configured, with the launcher's state.
        std::fs::write(data.join("bin/state.json"), "{}").unwrap();
        let staged = std::fs::canonicalize(data.join("bin"))
            .unwrap()
            .join("uniwrt-1.2.3");
        assert_eq!(
            find(&init, Some(&staged), &data, &key),
            vec![
                data.join("uniwrt.db"),
                key.clone(),
                data.join("bin/uniwrt-1.2.3"),
                data.join("bin/state.json")
            ]
        );
        // A binary elsewhere (a development build), or a key from the environment.
        let elsewhere = find(&init, Some(Path::new("/home/me/uniwrt")), &data, &key);
        assert_eq!(elsewhere, Vec::<PathBuf>::new());
        std::fs::remove_file(&key).unwrap();
        assert_eq!(
            find(&init, Some(package), &data, &key),
            vec![
                data.join("uniwrt.db"),
                package.to_owned(),
                data.join("bin/state.json")
            ]
        );
    }
}
