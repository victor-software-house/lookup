//! Shared fixture and scratch-directory helpers for `lookup-core` integration
//! tests.

use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use tempfile::TempDir;

/// Allocates an isolated temporary directory for one test case.
pub(super) fn temp_dir() -> TempDir {
    TempDir::new().unwrap()
}

/// Writes an executable `0o700` script inside `dir` and returns its path.
pub(super) fn write_executable_script(dir: &Path, name: &str, body: &str) -> PathBuf {
    let path = dir.join(name);
    fs::write(&path, body).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
    path
}

/// Creates a `$CREDENTIALS_DIRECTORY`-style directory with named secret files.
pub(super) fn populate_credentials_dir(root: &Path, entries: &[(&str, &str)]) -> PathBuf {
    let cred_dir = root.join("creds");
    fs::create_dir_all(&cred_dir).unwrap();
    for (name, content) in entries {
        fs::write(cred_dir.join(name), content).unwrap();
    }
    cred_dir
}
