//! Subprocess CLI tests for `lookup`: `--format text|json|markdown`,
//! `CLICOLOR_FORCE=1` plain-JSON guarantee, and flag validation.

use std::fs;
use std::process::Command;

use indoc::indoc;
use serde_json::Value;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// Starts the compiled `lookup` binary with terminal color variables stripped
/// so tests behave identically in interactive and agent shells.
pub(super) fn lookup_cmd() -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_lookup"));
    for var in [
        "CLICOLOR",
        "CLICOLOR_FORCE",
        "FORCE_COLOR",
        "NO_COLOR",
        "COLORTERM",
    ] {
        cmd.env_remove(var);
    }
    cmd
}

#[tokio::test]
async fn fetch_cli_renders_text_json_and_body_only_markdown_without_ansi_in_json() {
    let server = MockServer::start().await;
    let body = indoc! {"
        # Hello

        This markdown body is long enough to be clear and self-contained for text, JSON, and body-only markdown output verification.
    "};
    Mock::given(method("GET"))
        .and(path("/page"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(body.as_bytes().to_vec(), "text/markdown"),
        )
        .mount(&server)
        .await;

    let tmp = tempfile::tempdir().unwrap();
    let cache_dir = tmp.path().join("cache");
    let absent_sock = tmp.path().join("absent.sock");
    let cfg_path = tmp.path().join("config.toml");
    fs::write(
        &cfg_path,
        indoc! {"
            [http]
            allow_private_hosts = true
        "},
    )
    .unwrap();
    let target = format!("{}/page", server.uri());

    // 0. Default config blocks localhost SSRF.
    let blocked_out = lookup_cmd()
        .env("LOOKUP_CACHE_DIR", &cache_dir)
        .env("LOOKUP_SOCKET", &absent_sock)
        .args(["fetch", &target, "--format", "json"])
        .output()
        .unwrap();
    assert!(!blocked_out.status.success());

    // 1. Default / `--format text` includes header fields and body.
    let text_out = lookup_cmd()
        .env("LOOKUP_CONFIG", &cfg_path)
        .env("LOOKUP_CACHE_DIR", &cache_dir)
        .env("LOOKUP_SOCKET", &absent_sock)
        .args(["fetch", &target, "--format", "text"])
        .output()
        .unwrap();
    assert!(
        text_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&text_out.stderr)
    );
    let text_stdout = String::from_utf8(text_out.stdout).unwrap();
    assert!(text_stdout.contains("direct-markdown"));
    assert!(text_stdout.contains("# Hello"));

    // 2. `--format json` under `CLICOLOR_FORCE=1` emits valid JSON with zero
    //    ESC bytes.
    let json_out = lookup_cmd()
        .env("LOOKUP_CONFIG", &cfg_path)
        .env("LOOKUP_CACHE_DIR", &cache_dir)
        .env("LOOKUP_SOCKET", &absent_sock)
        .env("CLICOLOR_FORCE", "1")
        .env("FORCE_COLOR", "3")
        .args(["fetch", &target, "--format", "json"])
        .output()
        .unwrap();
    assert!(
        json_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&json_out.stderr)
    );
    assert!(
        !json_out.stdout.contains(&0x1b),
        "JSON stdout must never contain ANSI escapes"
    );
    let parsed: Value = serde_json::from_slice(&json_out.stdout).unwrap();
    assert_eq!(parsed["method"], "direct-markdown");
    assert_eq!(parsed["body"], body);

    // 3. `--format markdown` writes the body alone with no header fields.
    let md_out = lookup_cmd()
        .env("LOOKUP_CONFIG", &cfg_path)
        .env("LOOKUP_CACHE_DIR", &cache_dir)
        .env("LOOKUP_SOCKET", &absent_sock)
        .args(["fetch", &target, "--format", "markdown"])
        .output()
        .unwrap();
    assert!(
        md_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&md_out.stderr)
    );
    let md_stdout = String::from_utf8(md_out.stdout).unwrap();
    assert_eq!(md_stdout.trim(), body.trim());
    assert!(!md_stdout.contains("direct-markdown"));
}

#[test]
fn parse_error_with_clicolor_force_and_json_has_no_ansi_and_rejects_bad_timeout() {
    let out = lookup_cmd()
        .env("CLICOLOR_FORCE", "1")
        .env("FORCE_COLOR", "3")
        .args([
            "fetch",
            "https://example.com",
            "--timeout",
            "99",
            "--format",
            "json",
        ])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(
        !out.stdout.contains(&0x1b) && !out.stderr.contains(&0x1b),
        "JSON parse error must never contain ANSI escapes"
    );
}

#[test]
fn auth_status_json_has_no_ansi_and_never_leaks_secret_values() {
    let canary = "sk-canary-never-print-this-secret";
    let out = lookup_cmd()
        .env("CLICOLOR_FORCE", "1")
        .env("FORCE_COLOR", "3")
        .env("EXA_API_KEY", canary)
        .args(["auth", "status", "--format", "json"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        !out.stdout.contains(&0x1b),
        "JSON auth status must never contain ANSI escapes"
    );
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(
        !stdout.contains(canary),
        "auth status must never leak any secret material"
    );
    let parsed: Value = serde_json::from_str(&stdout).unwrap();
    let providers = parsed["providers"].as_array().unwrap();
    assert_eq!(providers.len(), 5);
    assert!(providers.iter().any(|row| row["provider"] == "typesafe"));
    assert!(providers.iter().any(|row| row["provider"] == "parallel"));
    let exa = providers
        .iter()
        .find(|row| row["provider"] == "exa")
        .unwrap();
    assert_eq!(exa["configured"], Value::Bool(true));
    assert_eq!(exa["source"], "env");
}

#[test]
fn fetch_rejects_highlights_flags_combined_with_subpages() {
    let with_query = lookup_cmd()
        .args([
            "fetch",
            "https://example.com",
            "--subpages",
            "2",
            "--highlights-query",
            "key details",
        ])
        .output()
        .unwrap();
    assert!(!with_query.status.success());

    let with_budget = lookup_cmd()
        .args([
            "fetch",
            "https://example.com",
            "--subpages",
            "2",
            "--highlights-max-tokens",
            "256",
        ])
        .output()
        .unwrap();
    assert!(!with_budget.status.success());
}

#[test]
fn usage_spec_and_shell_completions_render_cleanly() {
    let spec_out = lookup_cmd().arg("--usage-spec").output().unwrap();
    assert!(
        spec_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&spec_out.stderr)
    );
    let spec = String::from_utf8(spec_out.stdout).unwrap();
    assert!(spec.contains("bin lookup"), "spec:\n{spec}");
    assert!(spec.contains("cmd fetch "), "spec:\n{spec}");
    assert!(spec.contains("cmd mcp "), "spec:\n{spec}");

    let comp_out = lookup_cmd()
        .env("CLICOLOR_FORCE", "1")
        .env("LOOKUP_CONFIG", "/nonexistent/lookup-broken-config.toml")
        .args(["completion", "zsh"])
        .output()
        .unwrap();
    assert!(
        comp_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&comp_out.stderr)
    );
    assert!(
        !comp_out.stdout.contains(&0x1b),
        "completion script must never contain ANSI escapes"
    );
    let script = String::from_utf8(comp_out.stdout).unwrap();
    assert!(script.contains("_clap_dynamic_completer_lookup"));
    assert!(script.contains(r#"COMPLETE="zsh""#));

    let json_out = lookup_cmd()
        .env("CLICOLOR_FORCE", "1")
        .args(["completion", "zsh", "--format", "json"])
        .output()
        .unwrap();
    assert!(
        json_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&json_out.stderr)
    );
    assert!(
        !json_out.stdout.contains(&0x1b),
        "JSON completion output must never contain ANSI escapes"
    );
    let parsed: Value = serde_json::from_slice(&json_out.stdout).unwrap();
    assert!(parsed.is_object());
}
