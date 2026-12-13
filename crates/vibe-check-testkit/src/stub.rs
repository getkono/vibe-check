//! Stub tools: executable scripts on a private `PATH`.
//!
//! The CLI's integration tests run the real binary against fixture
//! repositories, hermetically: instead of installing cargo-deny or typos,
//! they put a two-line script of that name on a `PATH` that contains nothing
//! else of interest, and run vibe-check with `--tools path`.

use camino::{Utf8Path, Utf8PathBuf};
use tempfile::TempDir;

/// A directory of stub executables.
#[derive(Debug)]
pub struct ToolStubs {
    dir: TempDir,
    root: Utf8PathBuf,
}

impl Default for ToolStubs {
    fn default() -> Self {
        Self::new()
    }
}

impl ToolStubs {
    /// An empty stub directory.
    #[must_use]
    pub fn new() -> Self {
        let dir = TempDir::new().expect("create stub directory");
        let root = Utf8Path::from_path(dir.path())
            .expect("stub directory is valid UTF-8")
            .to_owned();
        Self { dir, root }
    }

    /// The directory, for `PATH`.
    #[must_use]
    pub fn dir(&self) -> &Utf8Path {
        let _ = &self.dir;
        &self.root
    }

    /// Add `name` running `body` under `/bin/sh`. Arguments are in `$@`.
    #[cfg(unix)]
    pub fn add(&self, name: &str, body: &str) {
        use std::os::unix::fs::PermissionsExt;
        let path = self.root.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).expect("write stub");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
            .expect("make stub executable");
    }

    /// `PATH` with the stubs first, then `/usr/bin:/bin` for `sh` and `git`.
    #[must_use]
    pub fn path(&self) -> String {
        format!("{}:/usr/bin:/bin", self.root)
    }
}
