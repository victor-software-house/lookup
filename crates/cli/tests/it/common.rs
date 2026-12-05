//! Shared fixture and scratch-directory helpers for `lookup-cli` integration
//! tests.

use std::fs;
use std::path::{Path, PathBuf};

use indoc::indoc;
use tempfile::TempDir;

/// Allocates an isolated temporary directory for one test case.
pub(super) fn temp_dir() -> TempDir {
    TempDir::new().unwrap()
}

/// Writes `contents` to `dir/name` and returns the written path.
pub(super) fn write_file(dir: &Path, name: &str, contents: &str) -> PathBuf {
    let path = dir.join(name);
    fs::write(&path, contents).unwrap();
    path
}

/// Writes a minimal TOML config enabling `http.allow_private_hosts` for local
/// wiremock servers.
pub(super) fn write_private_hosts_config(dir: &Path) -> PathBuf {
    write_file(
        dir,
        "config.toml",
        indoc! {"
            [http]
            allow_private_hosts = true
        "},
    )
}
