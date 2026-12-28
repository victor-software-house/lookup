//! CLI integration tests for `lookup auth status` (GitHub section) and
//! `lookup auth logout github` with strict secret redaction.

use std::process::Command;

use indoc::indoc;
use serde_json::Value;

use super::common;

#[test]
fn auth_status_reports_github_source_without_leaking_token_bytes() {
    let dir = common::temp_dir();
    let config_path = common::write_file(
        dir.path(),
        "config.toml",
        indoc! {r#"
            [github]
            host = "github.com"
            gh_cli_fallback = false
        "#},
    );
    let sentinel = "ghp_synthetic_cli_status_secret_value";
    let output = Command::new(env!("CARGO_BIN_EXE_lookup"))
        .args(["--config"])
        .arg(&config_path)
        .args(["auth", "status", "--json"])
        .env("HOME", dir.path())
        .env("XDG_CONFIG_HOME", dir.path())
        .env("XDG_CACHE_HOME", dir.path())
        .env("LOOKUP_GITHUB_TOKEN", sentinel)
        .env_remove("GITHUB_TOKEN")
        .env_remove("GH_TOKEN")
        .env_remove("GH_CONFIG_DIR")
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert_eq!(stderr, "");

    let payload: Value = serde_json::from_str(&stdout).unwrap();
    let github = payload.get("github").unwrap();
    assert_eq!(github.get("host").unwrap(), "github.com");
    assert_eq!(github.get("api_base").unwrap(), "https://api.github.com");
    assert_eq!(github.get("configured").unwrap(), true);
    assert_eq!(github.get("source").unwrap(), "env:LOOKUP_GITHUB_TOKEN");
    assert!(!stdout.contains(sentinel));
    let providers = payload.get("providers").unwrap().as_array().unwrap();
    assert!(
        providers
            .iter()
            .any(|row| row.get("provider").and_then(Value::as_str) == Some("github")),
        "expected github in auth status providers list"
    );
}
