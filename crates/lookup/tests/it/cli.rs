//! Subprocess CLI tests for `lookup`: `--format text|json|markdown`,
//! `CLICOLOR_FORCE=1` plain-JSON guarantee, and flag validation.

use std::collections::BTreeMap;
use std::process::Command;

use ctl_core::prelude::Present as _;
use indoc::{formatdoc, indoc};
use lookup::answer::{AnswerResult, AnswerSource};
use lookup::cli;
use lookup::crawl::{CrawlResult, CrawledPage};
use lookup::credentials::{ProviderKey, ProviderStatus};
use lookup::decisions::{DecideResult, DecideRoute, DecisionAnswer, DecisionCalibration};
use lookup::fetch::FetchResult;
use lookup::map::{MapLink, MapResult};
use lookup::output::{
    AnswerOutput, AuthStatusOutput, CachePathOutput, CachePruneOutput, CommandOutput, CrawlOutput,
    DecideOutput, FetchOutput, MapOutput, SearchOutput, StatusOutput,
};
use lookup::search::{SearchHit, SearchResult};
use rstest::rstest;
use serde_json::Value;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::common;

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

    let tmp = common::temp_dir();
    let cache_dir = tmp.path().join("cache");
    let absent_sock = tmp.path().join("absent.sock");
    let cfg_path = common::write_private_hosts_config(tmp.path());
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
    let text_stdout = String::from_utf8(text_out.stdout)
        .unwrap()
        .replace(&server.uri(), "http://origin.test");
    insta::assert_snapshot!("cli_fetch_text", text_stdout);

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
    let spec = String::from_utf8(spec_out.stdout)
        .unwrap()
        .replace(env!("CARGO_PKG_VERSION"), "<VERSION>");
    insta::assert_snapshot!("cli_usage_spec", spec);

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
    insta::assert_snapshot!("cli_completion_zsh", script);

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

#[test]
fn command_output_present_covers_fetch_map_and_crawl_variants() {
    let cal = DecisionCalibration::default();
    let mut decisions = BTreeMap::new();
    decisions.insert("ok".to_owned(), DecisionAnswer::noul(0.95, cal));

    let rich_fetch = CommandOutput::Fetch(FetchOutput::from(FetchResult {
        url: "https://docs.example.test/page".to_owned(),
        final_url: "https://docs.example.test/page".to_owned(),
        content_type: "text/markdown".to_owned(),
        method: "direct-markdown".to_owned(),
        body: indoc! {"
            # Page

            Body text.
        "}
        .to_owned(),
        truncated: true,
        etag: None,
        last_modified: None,
        highlights: Some("Key passage excerpt.".to_owned()),
        decisions,
        notes: vec!["cached".to_owned()],
        telemetry: None,
    }));
    assert_ne!(rich_fetch.present().blocks().len(), 0);
    assert!(serde_json::to_value(&rich_fetch).unwrap().is_object());

    let plain_fetch = CommandOutput::Fetch(FetchOutput::from(FetchResult {
        url: "https://docs.example.test/plain".to_owned(),
        final_url: "https://docs.example.test/plain".to_owned(),
        content_type: "text/markdown".to_owned(),
        method: "direct-markdown".to_owned(),
        body: "Plain body.".to_owned(),
        truncated: false,
        etag: None,
        last_modified: None,
        highlights: None,
        decisions: BTreeMap::new(),
        notes: Vec::new(),
        telemetry: None,
    }));
    assert_ne!(plain_fetch.present().blocks().len(), 0);

    let map_out = CommandOutput::Map(MapOutput::from(MapResult {
        url: "https://docs.example.test/".to_owned(),
        method: "free-map".to_owned(),
        links: vec![
            MapLink {
                url: "https://docs.example.test/guide".to_owned(),
                title: Some("Guide".to_owned()),
                source: "llms-txt".to_owned(),
            },
            MapLink {
                url: "https://docs.example.test/ref".to_owned(),
                title: None,
                source: "sitemap".to_owned(),
            },
        ],
        notes: vec!["truncated".to_owned()],
        telemetry: None,
    }));
    assert_ne!(map_out.present().blocks().len(), 0);
    assert!(serde_json::to_value(&map_out).unwrap().is_object());

    let crawl_out = CommandOutput::Crawl(CrawlOutput::from(CrawlResult {
        seed_url: "https://docs.example.test/".to_owned(),
        pages: vec![
            CrawledPage {
                url: "https://docs.example.test/".to_owned(),
                final_url: "https://docs.example.test/".to_owned(),
                depth: 0,
                method: "direct-markdown".to_owned(),
                body: "# Seed".to_owned(),
                truncated: false,
                notes: Vec::new(),
            },
            CrawledPage {
                url: "https://docs.example.test/child".to_owned(),
                final_url: "https://docs.example.test/child".to_owned(),
                depth: 1,
                method: "direct-markdown".to_owned(),
                body: "# Child".to_owned(),
                truncated: false,
                notes: Vec::new(),
            },
        ],
        failed_pages: 1,
        notes: vec!["max_pages reached".to_owned()],
        telemetry: None,
    }));
    assert_ne!(crawl_out.present().blocks().len(), 0);
    assert!(serde_json::to_value(&crawl_out).unwrap().is_object());
}

#[test]
fn command_output_present_covers_search_answer_decide_auth_cache_and_status() {
    let search_out = CommandOutput::Search(SearchOutput::from(SearchResult {
        query: "rust sockets".to_owned(),
        method: "exa:lite".to_owned(),
        results: vec![SearchHit {
            title: "Socket Guide".to_owned(),
            url: "https://docs.example.test/sockets".to_owned(),
            snippet: "Unix domain sockets.".to_owned(),
            published_date: Some("2026-10-01".to_owned()),
        }],
        decisions: BTreeMap::new(),
        synthesis: None,
        notes: vec!["cache miss".to_owned()],
        telemetry: None,
    }));
    assert_ne!(search_out.present().blocks().len(), 0);
    assert!(serde_json::to_value(&search_out).unwrap().is_object());

    let answer_out = CommandOutput::Answer(AnswerOutput::from(AnswerResult {
        question: "What is unixd?".to_owned(),
        method: "perplexity:fast".to_owned(),
        answer: "A local Unix socket daemon library.".to_owned(),
        sources: vec![AnswerSource {
            title: "Docs".to_owned(),
            url: "https://docs.example.test/unixd".to_owned(),
        }],
        notes: vec!["cited".to_owned()],
        telemetry: None,
    }));
    assert_ne!(answer_out.present().blocks().len(), 0);
    assert!(serde_json::to_value(&answer_out).unwrap().is_object());

    let decide_out = CommandOutput::Decide(DecideOutput::from(DecideResult {
        provider: "typesafe".to_owned(),
        model: "jev-latest".to_owned(),
        route: DecideRoute::Short,
        state_bytes: 64,
        answers: BTreeMap::new(),
        usage: None,
        warnings: Vec::new(),
        notes: vec!["short route".to_owned()],
        telemetry: None,
    }));
    assert_ne!(decide_out.present().blocks().len(), 0);

    let auth_out = CommandOutput::AuthStatus(AuthStatusOutput {
        providers: vec![
            ProviderStatus {
                provider: ProviderKey::Exa,
                env_var: "EXA_API_KEY".to_owned(),
                configured: true,
                source: "env".to_owned(),
            },
            ProviderStatus {
                provider: ProviderKey::Perplexity,
                env_var: "PERPLEXITY_API_KEY".to_owned(),
                configured: false,
                source: "missing".to_owned(),
            },
        ],
    });
    assert_ne!(auth_out.present().blocks().len(), 0);
    assert!(serde_json::to_value(&auth_out).unwrap().is_object());

    let cache_path = CommandOutput::CachePath(CachePathOutput {
        path: "/tmp/lookup-cache".to_owned(),
        entries: 3,
        bytes: 4096,
    });
    assert_ne!(cache_path.present().blocks().len(), 0);

    let cache_prune = CommandOutput::CachePrune(CachePruneOutput {
        path: "/tmp/lookup-cache".to_owned(),
        before_entries: 3,
        after_entries: 1,
        before_bytes: 4096,
        after_bytes: 1024,
        expired_removed: 1,
        unused_removed: 1,
        capacity_removed: 0,
    });
    assert_ne!(cache_prune.present().blocks().len(), 0);

    let msg_with_path = CommandOutput::Message(StatusOutput {
        status: "installed".to_owned(),
        path: Some("/tmp/lookup.sock".to_owned()),
    });
    assert_ne!(msg_with_path.present().blocks().len(), 0);

    let msg_plain = CommandOutput::Message(StatusOutput {
        status: "cleared".to_owned(),
        path: None,
    });
    assert_ne!(msg_plain.present().blocks().len(), 0);

    assert_eq!(CommandOutput::Empty.present().blocks().len(), 0);
}

async fn mount_docs_server() -> MockServer {
    let server = MockServer::start().await;
    let uri = server.uri();
    let llms_txt = formatdoc! {"
        # Example Docs

        - [Guide]({uri}/docs/guide)
        - [Reference]({uri}/docs/ref)
    "};
    let seed_html = format!(
        r#"<html><body><h1>Docs</h1><p>Welcome to the documentation hub with detailed guides and examples.</p><a href="{uri}/docs/guide">Guide</a></body></html>"#
    );
    let guide_md = indoc! {"
        # Guide

        Complete getting started guide with enough Markdown prose to exceed minimum free extraction thresholds comfortably.
    "};
    Mock::given(method("GET"))
        .and(path("/llms.txt"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(llms_txt.into_bytes(), "text/markdown"),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/docs/"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(seed_html.into_bytes(), "text/html"))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/docs/guide"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(guide_md.as_bytes().to_vec(), "text/markdown"),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/missing"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;
    server
}

#[rstest]
#[case::text("text")]
#[case::json("json")]
#[case::markdown("markdown")]
#[tokio::test]
async fn cli_map_covers_formats(#[case] fmt: &str) {
    let server = mount_docs_server().await;
    let tmp = common::temp_dir();
    let cache_dir = tmp.path().join("cache");
    let absent_sock = tmp.path().join("absent.sock");
    let cfg_path = common::write_private_hosts_config(tmp.path());

    let map_url = format!("{}/", server.uri());
    let out = lookup_cmd()
        .env("LOOKUP_CONFIG", &cfg_path)
        .env("LOOKUP_CACHE_DIR", &cache_dir)
        .env("LOOKUP_SOCKET", &absent_sock)
        .args([
            "map",
            &map_url,
            "--limit",
            "5",
            "--no-paid",
            "--format",
            fmt,
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "map ({fmt}) stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[tokio::test]
async fn cli_crawl_covers_text_format() {
    let server = mount_docs_server().await;
    let tmp = common::temp_dir();
    let cache_dir = tmp.path().join("cache");
    let absent_sock = tmp.path().join("absent.sock");
    let cfg_path = common::write_private_hosts_config(tmp.path());

    let docs_url = format!("{}/docs/", server.uri());
    let crawl_out = lookup_cmd()
        .env("LOOKUP_CONFIG", &cfg_path)
        .env("LOOKUP_CACHE_DIR", &cache_dir)
        .env("LOOKUP_SOCKET", &absent_sock)
        .args([
            "crawl",
            &docs_url,
            "--max-pages",
            "2",
            "--max-depth",
            "1",
            "--no-paid",
            "--format",
            "text",
        ])
        .output()
        .unwrap();
    assert!(crawl_out.status.success());
}

#[tokio::test]
async fn cli_fetch_subpages_and_404_error() {
    let server = mount_docs_server().await;
    let tmp = common::temp_dir();
    let cache_dir = tmp.path().join("cache");
    let absent_sock = tmp.path().join("absent.sock");
    let cfg_path = common::write_private_hosts_config(tmp.path());

    let docs_url = format!("{}/docs/", server.uri());
    let subpages_out = lookup_cmd()
        .env("LOOKUP_CONFIG", &cfg_path)
        .env("LOOKUP_CACHE_DIR", &cache_dir)
        .env("LOOKUP_SOCKET", &absent_sock)
        .args([
            "fetch",
            &docs_url,
            "--subpages",
            "1",
            "--no-paid",
            "--format",
            "markdown",
        ])
        .output()
        .unwrap();
    assert!(subpages_out.status.success());

    let missing_out = lookup_cmd()
        .env("LOOKUP_CONFIG", &cfg_path)
        .env("LOOKUP_CACHE_DIR", &cache_dir)
        .env("LOOKUP_SOCKET", &absent_sock)
        .args([
            "fetch",
            &format!("{}/missing", server.uri()),
            "--no-paid",
            "--format",
            "json",
        ])
        .output()
        .unwrap();
    assert!(!missing_out.status.success());
}

#[test]
fn cli_subcommands_cover_offline_errors_and_text_auth_and_cache() {
    let tmp = common::temp_dir();
    let cache_dir = tmp.path().join("cache");
    let cfg_path = common::write_private_hosts_config(tmp.path());
    let bad_cfg = common::write_file(tmp.path(), "broken.toml", "not = [valid toml");

    let broken_cfg_out = lookup_cmd()
        .env("LOOKUP_CONFIG", &bad_cfg)
        .args(["auth", "status", "--format", "json"])
        .output()
        .unwrap();
    assert!(!broken_cfg_out.status.success());

    let search_err = lookup_cmd()
        .env("LOOKUP_CONFIG", &cfg_path)
        .env("LOOKUP_CACHE_DIR", &cache_dir)
        .env_remove("EXA_API_KEY")
        .args([
            "search",
            "unixd",
            "--provider",
            "exa",
            "--no-paid",
            "--format",
            "json",
        ])
        .output()
        .unwrap();
    assert!(!search_err.status.success());

    let synth_err = lookup_cmd()
        .env("LOOKUP_CONFIG", &cfg_path)
        .env("LOOKUP_CACHE_DIR", &cache_dir)
        .env_remove("EXA_API_KEY")
        .args([
            "synthesize",
            "unixd",
            "--type",
            "deep",
            "--no-paid",
            "--format",
            "json",
        ])
        .output()
        .unwrap();
    assert!(!synth_err.status.success());

    let answer_err = lookup_cmd()
        .env("LOOKUP_CONFIG", &cfg_path)
        .env("LOOKUP_CACHE_DIR", &cache_dir)
        .env_remove("PERPLEXITY_API_KEY")
        .env_remove("EXA_API_KEY")
        .args(["answer", "What is unixd?", "--no-paid", "--format", "json"])
        .output()
        .unwrap();
    assert!(!answer_err.status.success());
}

#[rstest]
#[case::auth_status(&["auth", "status", "--format", "text"])]
#[case::cache_path(&["cache", "path", "--format", "text"])]
#[case::cache_prune(&["cache", "prune", "--format", "text"])]
#[case::cache_clear(&["cache", "clear", "--format", "text"])]
fn cli_offline_text_subcommands_succeed(#[case] args: &[&str]) {
    let tmp = common::temp_dir();
    let cache_dir = tmp.path().join("cache");
    let out = lookup_cmd()
        .env("XDG_CONFIG_HOME", tmp.path().join("cfg"))
        .env("LOOKUP_CACHE_DIR", &cache_dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{args:?} stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn skill_contract_stub_topics_describe_and_agent_help_work() {
    let app = cli::app();
    app.verify_skill().expect("lookup SkillDoc passes contract");

    let stub_out = lookup_cmd().args(["skill", "--stub"]).output().unwrap();
    assert!(stub_out.status.success());
    let stub_text = String::from_utf8(stub_out.stdout).unwrap();
    app.verify_skill_stub(&stub_text)
        .expect("`lookup skill --stub` passes contract");

    let topic_out = lookup_cmd().args(["skill", "auth"]).output().unwrap();
    assert!(topic_out.status.success());
    let topic_text = String::from_utf8(topic_out.stdout).unwrap();
    assert!(
        topic_text
            .lines()
            .any(|line| line == "# lookup skill: auth")
    );

    let describe_out = lookup_cmd()
        .args(["describe", "fetch", "--json"])
        .output()
        .unwrap();
    assert!(describe_out.status.success());
    let describe_json: Value = serde_json::from_slice(&describe_out.stdout).unwrap();
    assert_eq!(describe_json["path"], serde_json::json!(["fetch"]));

    let help_out = lookup_cmd().arg("--help").output().unwrap();
    assert!(help_out.status.success());
    let help_text = String::from_utf8(help_out.stdout).unwrap();
    assert!(help_text.lines().any(|line| line == "Agent"));

    let auth_help = lookup_cmd()
        .args(["auth", "set", "--help"])
        .output()
        .unwrap();
    assert!(auth_help.status.success());
    let auth_text = String::from_utf8(auth_help.stdout).unwrap();
    assert!(
        auth_text.lines().any(|line| line.contains("parallel")),
        "lookup auth set --help must list parallel: {auth_text}"
    );
}
