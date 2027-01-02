//! A download's temporary file under `.partial/`, removed when dropped unless disarmed once
//! renamed into place. Aborting or dropping a future mid-download therefore leaves no temp file
//! behind (like the API's upload guard).

use std::path::{Path, PathBuf};

/// Removes a partial file on drop unless disarmed after a successful rename.
pub(crate) struct PartialFile {
    path: PathBuf,
    armed: bool,
}

impl PartialFile {
    pub(crate) fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// The file has been renamed into place; nothing to remove.
    pub(crate) fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for PartialFile {
    fn drop(&mut self) {
        if self.armed {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}
