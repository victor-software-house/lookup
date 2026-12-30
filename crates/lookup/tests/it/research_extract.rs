//! CLI integration tests for `lookup extract` (Firecrawl `/extract`) and
//! `lookup research` (Exa `/agent/runs`, Perplexity `/v1/async/sonar`,
//! Parallel `/v1/tasks/runs`, and Parallel `/v1/responses`).

use std::{collections::BTreeMap, process::Command};

use ctl_core::{document::Block, prelude::Present as _};
use indoc::formatdoc;
use lookup::{
    firecrawl_batch::FirecrawlExtractResult,
    output::{CommandOutput, ExtractOutput, ResearchOutput},
    research::{ResearchCitation, ResearchMode, ResearchProvider, ResearchResult},
};
use rstest::rstest;
use serde_json::{Value, json};

use super::common;

#[rstest]
#[case::invalid_schema(
    &["extract", "https://docs.example.test/pricing", "--schema", r#"["not-an-object"]"#, "--json"],
    "extract schema must be a JSON object"
)]
#[case::invalid_json_schema(
    &["extract", "https://docs.example.test/pricing", "--schema", "{broken", "--json"],
    "invalid JSON schema"
)]
#[case::no_paid_extract(
    &["extract", "https://docs.example.test/pricing", "--prompt", "Extract tiers", "--no-paid"],
    "requires paid access"
)]
#[case::mode_on_exa(
    &["research", "topic", "--provider", "exa", "--mode", "task"],
    "`--mode` is only supported for `parallel`"
)]
#[case::effort_on_perplexity(
    &["research", "topic", "--provider", "perplexity", "--effort", "high"],
    "`--effort` is only supported for `exa`"
)]
#[case::processor_on_response(
    &["research", "topic", "--provider", "parallel", "--mode", "response", "--processor", "pro"],
    "`--processor` is only supported for `parallel` task or findall mode"
)]
#[case::model_on_task(
    &["research", "topic", "--provider", "parallel", "--mode", "task", "--model", "speed"],
    "`--model` is only supported for `perplexity` or `parallel` response mode"
)]
#[case::entity_type_on_exa(
    &["research", "topic", "--provider", "exa", "--entity-type", "company"],
    "`--entity-type`, `--match-condition`, and `--match-limit` are only supported for `parallel` findall mode"
)]
#[case::model_on_findall(
    &["research", "topic", "--provider", "parallel", "--mode", "findall", "--model", "speed"],
    "`--model` is only supported for `perplexity` or `parallel` response mode"
)]
#[case::no_paid_blocks_research(
    &["research", "topic", "--provider", "exa", "--no-paid"],
    "requires paid access"
)]
fn cli_extract_and_research_validation_errors(#[case] args: &[&str], #[case] expected_err: &str) {
    let dir = common::temp_dir();
    let cfg = common::write_file(
        dir.path(),
        "config.toml",
        &formatdoc! {r#"
            [http]
            timeout = "5s"
        "#},
    );
    let out = Command::new(env!("CARGO_BIN_EXE_lookup"))
        .args(["--config"])
        .arg(&cfg)
        .args(args)
        .env("HOME", dir.path())
        .env("XDG_CONFIG_HOME", dir.path())
        .env("XDG_CACHE_HOME", dir.path())
        .output()
        .unwrap();
    assert!(!out.status.success());
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert!(
        stderr.contains(expected_err),
        "expected `{expected_err}` in stderr: {stderr}"
    );
}

#[test]
fn cli_describe_registers_extract_and_research_commands() {
    let describe = Command::new(env!("CARGO_BIN_EXE_lookup"))
        .args(["describe", "--json"])
        .output()
        .unwrap();
    assert!(describe.status.success());
    let parsed: Value = serde_json::from_slice(&describe.stdout).unwrap();
    let mut found: Vec<&str> = parsed["commands"]
        .as_array()
        .expect("describe.commands array")
        .iter()
        .filter_map(|cmd| cmd["path"].as_array()?.first()?.as_str())
        .filter(|name| matches!(*name, "extract" | "research"))
        .collect();
    found.sort_unstable();
    assert_eq!(found, vec!["extract", "research"]);
}

#[test]
fn extract_output_presents_fields_and_markdown_body() {
    let extract = CommandOutput::Extract(ExtractOutput::from(FirecrawlExtractResult {
        job_id: "ext-100".to_owned(),
        extracted: BTreeMap::from([("tier".to_owned(), json!("pro"))]),
        tokens_used: Some(420),
        notes: vec!["firecrawl keyless fallback used".to_owned()],
    }));
    let extract_doc = extract.present();
    assert!(matches!(
        extract_doc.blocks().first(),
        Some(Block::Fields(_))
    ));
    let body = extract_doc
        .blocks()
        .iter()
        .find_map(
            |block| {
                if let Block::Verbatim(text) = block { Some(text.as_str()) } else { None }
            },
        )
        .expect("verbatim JSON body");
    assert!(body.contains(r#""tier": "pro""#));
    assert_eq!(serde_json::to_value(&extract).unwrap()["job_id"], "ext-100");
}

#[test]
fn research_output_presents_fields_and_markdown_body() {
    let research = CommandOutput::Research(ResearchOutput::from(ResearchResult {
        provider: ResearchProvider::Exa,
        mode: ResearchMode::Agent,
        id: "run-99".to_owned(),
        status: "completed".to_owned(),
        content: "Concise synthesis.".to_owned(),
        model: Some("exa-agent".to_owned()),
        structured: Some(json!({"winner": "crate-a"})),
        citations: vec![ResearchCitation {
            title: Some("Benchmark".to_owned()),
            url: "https://docs.example.test/bench".to_owned(),
        }],
        cost_usd: Some(0.0425),
    }));
    let research_doc = research.present();
    assert!(matches!(
        research_doc.blocks().first(),
        Some(Block::Fields(_))
    ));
    let body = research_doc
        .blocks()
        .iter()
        .find_map(
            |block| {
                if let Block::Verbatim(text) = block { Some(text.as_str()) } else { None }
            },
        )
        .expect("verbatim markdown body");
    assert!(body.contains("Concise synthesis."));
    assert_eq!(serde_json::to_value(&research).unwrap()["id"], "run-99");
}
