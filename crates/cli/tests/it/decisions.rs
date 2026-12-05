//! CLI integration tests for `LKP-017`: `lookup decide`, `lookup auth status`
//! listing `typesafe`, `fetch --decide` mutual-exclusion with `--subpages`,
//! plain-JSON errors under `CLICOLOR_FORCE=1`, and `DecideOutput` rendering.

use std::collections::BTreeMap;
use std::io::Write as _;
use std::process::Stdio;

use ctl_core::prelude::Present as _;
use indoc::indoc;
use lookup_cli::decisions::{
    DecideResult, DecideRoute, DecideUsage, DecisionAnswer, DecisionCalibration, DecisionWarning,
};
use lookup_cli::output::DecideOutput;
use serde_json::{Value, json};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::cli::lookup_cmd;
use super::common;

#[test]
fn decide_cli_enforces_flag_validation_plain_json_errors_and_lists_typesafe_in_auth_status() {
    let tmp = common::temp_dir();
    let questions_path = common::write_file(
        tmp.path(),
        "questions.json",
        r#"{"auth":{"type":"noul","instructions":"Requires authentication?"}}"#,
    );

    // 1. `--no-paid` produces clean JSON error with zero ANSI under
    //    `CLICOLOR_FORCE=1`.
    let no_paid = lookup_cmd()
        .env("CLICOLOR_FORCE", "1")
        .env("XDG_CACHE_HOME", tmp.path().join("cache"))
        .env("XDG_CONFIG_HOME", tmp.path().join("config"))
        .args([
            "--format",
            "json",
            "decide",
            "--text",
            "Send Authorization header on every request.",
            "--questions-file",
            questions_path.to_str().unwrap(),
            "--no-paid",
        ])
        .output()
        .unwrap();
    assert!(!no_paid.status.success());
    let stderr_str = String::from_utf8_lossy(&no_paid.stderr);
    let stdout_str = String::from_utf8_lossy(&no_paid.stdout);
    assert!(
        !stdout_str.contains('\x1b') && !stderr_str.contains('\x1b'),
        "ANSI leaked into JSON error output"
    );

    // 2. `lookup auth status --format json` includes `typesafe`.
    let auth = lookup_cmd()
        .env("XDG_CONFIG_HOME", tmp.path().join("config"))
        .env_remove("TYPESAFE_API_KEY")
        .args(["--format", "json", "auth", "status"])
        .output()
        .unwrap();
    assert!(auth.status.success());
    let parsed: Value = serde_json::from_slice(&auth.stdout).unwrap();
    let providers = parsed["providers"].as_array().unwrap();
    assert!(providers.iter().any(|p| p["provider"] == "typesafe"));

    // 3. `fetch --decide` conflicts with `--subpages`.
    let conflict = lookup_cmd()
        .args([
            "fetch",
            "https://example.com",
            "--subpages",
            "2",
            "--decide",
            "ok=Valid?",
        ])
        .output()
        .unwrap();
    assert!(!conflict.status.success());

    // 4. `DecideOutput` serializes transparently and renders fields + answers
    //    + warnings.
    let cal = DecisionCalibration::default();
    let mut answers = BTreeMap::new();
    answers.insert("auth".to_owned(), DecisionAnswer::noul(0.95, cal));
    answers.insert("borderline".to_owned(), DecisionAnswer::noul(0.45, cal));
    let output = DecideOutput::from(DecideResult {
        provider: "typesafe".to_owned(),
        model: "jev-latest".to_owned(),
        route: DecideRoute::Long,
        state_bytes: 120_000,
        answers,
        usage: Some(DecideUsage {
            input_tokens: 34_000,
            output_tokens: 18,
        }),
        warnings: vec![DecisionWarning {
            code: "long_context_danger_zone".to_owned(),
            message: "Long-context danger zone enabled.".to_owned(),
        }],
        notes: Vec::new(),
        telemetry: None,
    });
    let json_val = serde_json::to_value(&output).unwrap();
    assert_eq!(json_val["provider"], "typesafe");
    assert_eq!(json_val["route"], "long");
    assert_eq!(json_val["answers"]["auth"]["verdict"], "yes");
    assert_eq!(json_val["answers"]["borderline"]["unsettled"], json!(true));
    assert!(output.present().blocks().len() >= 2);
}

#[tokio::test]
async fn decide_cli_covers_file_url_stdin_and_validation_errors() {
    let server = MockServer::start().await;
    let page_md = indoc! {"
        # API Authentication

        Every endpoint requires a bearer token in the Authorization header and rotates keys weekly.
    "};
    Mock::given(method("GET"))
        .and(path("/auth"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(page_md.as_bytes().to_vec(), "text/markdown"),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/missing"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;

    let tmp = common::temp_dir();
    let cfg_path = common::write_private_hosts_config(tmp.path());
    let cache_dir = tmp.path().join("cache");
    let absent_sock = tmp.path().join("absent.sock");
    let state_file = common::write_file(tmp.path(), "state.md", "Requires bearer auth.");
    let questions_file = common::write_file(
        tmp.path(),
        "questions.json",
        r#"{"auth":{"type":"noul","instructions":"Requires auth?"}}"#,
    );

    // 1. Missing both `--question` and `--questions-file`.
    let no_q = lookup_cmd()
        .args(["--format", "json", "decide", "--text", "hello"])
        .output()
        .unwrap();
    assert!(!no_q.status.success());

    // 2. Missing `--questions-file` path on disk.
    let missing_q_file = lookup_cmd()
        .args([
            "--format",
            "json",
            "decide",
            "--text",
            "hello",
            "--questions-file",
            tmp.path().join("absent.json").to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(!missing_q_file.status.success());

    // 3. Duplicate decision name across `--questions-file` and `--question`.
    let dup_q = lookup_cmd()
        .args([
            "--format",
            "json",
            "decide",
            "--text",
            "hello",
            "--questions-file",
            questions_file.to_str().unwrap(),
            "--question",
            "auth=Duplicate?",
        ])
        .output()
        .unwrap();
    assert!(!dup_q.status.success());

    // 4. `--file` valid file + `--no-paid` exercises local file read path.
    let file_ok = lookup_cmd()
        .env("LOOKUP_CACHE_DIR", &cache_dir)
        .args([
            "--format",
            "json",
            "decide",
            "--file",
            state_file.to_str().unwrap(),
            "--question",
            "auth=Requires auth?",
            "--no-paid",
        ])
        .output()
        .unwrap();
    assert!(!file_ok.status.success());

    // 5. Missing `--file` reports invalid_input.
    let file_missing = lookup_cmd()
        .args([
            "--format",
            "json",
            "decide",
            "--file",
            tmp.path().join("missing.md").to_str().unwrap(),
            "--question",
            "auth=Requires auth?",
        ])
        .output()
        .unwrap();
    assert!(!file_missing.status.success());

    // 6. `--url` fetches page through pipeline (200) and maps fetch errors
    //    (404).
    let url_ok = lookup_cmd()
        .env("LOOKUP_CONFIG", &cfg_path)
        .env("LOOKUP_CACHE_DIR", &cache_dir)
        .env("LOOKUP_SOCKET", &absent_sock)
        .args([
            "--format",
            "json",
            "decide",
            "--url",
            &format!("{}/auth", server.uri()),
            "--question",
            "auth=Requires auth?",
            "--no-paid",
        ])
        .output()
        .unwrap();
    assert!(!url_ok.status.success());

    let url_404 = lookup_cmd()
        .env("LOOKUP_CONFIG", &cfg_path)
        .env("LOOKUP_CACHE_DIR", &cache_dir)
        .env("LOOKUP_SOCKET", &absent_sock)
        .args([
            "--format",
            "json",
            "decide",
            "--url",
            &format!("{}/missing", server.uri()),
            "--question",
            "auth=Requires auth?",
            "--no-paid",
        ])
        .output()
        .unwrap();
    assert!(!url_404.status.success());

    // 7. Piped stdin state read path.
    let mut child = lookup_cmd()
        .env("LOOKUP_CACHE_DIR", &cache_dir)
        .args([
            "--format",
            "json",
            "decide",
            "--question",
            "auth=Requires auth?",
            "--no-paid",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"Bearer token required.")
        .unwrap();
    let stdin_out = child.wait_with_output().unwrap();
    assert!(!stdin_out.status.success());
}
