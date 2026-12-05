//! Shared fixture and scratch-directory helpers for `lookup-core` integration
//! tests.

use std::fs;
use std::os::unix::fs::{PermissionsExt as _, symlink};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};

use tempfile::TempDir;

/// Allocates an isolated temporary directory for one test case.
pub(super) fn temp_dir() -> TempDir {
    TempDir::new().unwrap()
}

/// Allocates a short `/tmp/lkp-*` temporary directory so Unix socket paths stay
/// well below macOS's 104-byte `SUN_LEN` limit.
pub(super) fn short_temp_dir() -> TempDir {
    tempfile::Builder::new()
        .prefix("lkp-")
        .tempdir_in("/tmp")
        .unwrap()
}

/// Creates a symlink directory to verify private-directory guards reject
/// non-real directories as unsafe paths.
pub(super) fn create_symlink_dir(root: &Path, name: &str) -> PathBuf {
    let target = root.join(format!("{name}-target"));
    fs::create_dir_all(&target).unwrap();
    let link = root.join(name);
    symlink(&target, &link).unwrap();
    link
}

/// Creates a stale Unix domain socket file with no live listener.
pub(super) fn create_stale_socket(path: &Path) {
    let listener = UnixListener::bind(path).unwrap();
    drop(listener);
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
