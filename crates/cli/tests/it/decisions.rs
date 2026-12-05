//! CLI integration tests for `LKP-017`: `lookup decide`, `lookup auth status`
//! listing `typesafe`, `fetch --decide` mutual-exclusion with `--subpages`,
//! plain-JSON errors under `CLICOLOR_FORCE=1`, and `DecideOutput` rendering.

use std::collections::BTreeMap;
use std::fs;

use ctl_core::prelude::Present as _;
use lookup_cli::decisions::{
    DecideResult, DecideRoute, DecideUsage, DecisionAnswer, DecisionCalibration, DecisionWarning,
};
use lookup_cli::output::DecideOutput;
use serde_json::{Value, json};

use super::cli::lookup_cmd;

#[test]
fn decide_cli_enforces_flag_validation_plain_json_errors_and_lists_typesafe_in_auth_status() {
    let tmp = tempfile::tempdir().unwrap();
    let questions_path = tmp.path().join("questions.json");
    fs::write(
        &questions_path,
        r#"{"auth":{"type":"noul","instructions":"Requires authentication?"}}"#,
    )
    .unwrap();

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
