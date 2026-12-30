//! Integration tests for `LKP-010`: TOML configuration loading, compiled
//! defaults, full opt-in customization (disk/memory cache, TTLs, HTTP, crawl,
//! daemon, secrets, MCP), validation errors, and ordered provider walking.

use std::time::Duration;

use indoc::indoc;
use lookup::{
    cache::{PaidMode, open_cache_with_limits},
    config::{
        AnswerProvider, Config, ConfigError, ExaSearchMode, PaidFetchProvider, ParallelSearchMode,
        PerplexityEffort, PerplexitySearchMode, PerplexityTarget, SearchProvider, load_config,
        parse_config, walk_providers,
    },
};
use rstest::rstest;

use super::common;

#[test]
fn missing_default_file_and_empty_toml_yield_compiled_defaults() {
    let parsed = parse_config(indoc! {"
           
        # comment only
    "})
    .unwrap();
    let defaults = Config::default();
    assert_eq!(parsed, defaults);
    assert_eq!(
        defaults.fetch.paid,
        vec![PaidFetchProvider::Exa, PaidFetchProvider::Perplexity]
    );
    assert_eq!(
        defaults.search.order,
        vec![
            SearchProvider::Exa,
            SearchProvider::Perplexity,
            SearchProvider::DuckDuckGo,
        ]
    );
    assert_eq!(
        defaults.answer.order,
        vec![AnswerProvider::Perplexity, AnswerProvider::Exa]
    );
    assert_eq!(defaults.answer.retry_429_max_retries, 2);
    assert_eq!(defaults.answer.retry_429_max_wait, Duration::from_secs(5));
    assert_eq!(defaults.exa.search, ExaSearchMode::Lite);
    assert_eq!(
        defaults.perplexity.target,
        PerplexityTarget::Effort(PerplexityEffort::Fast)
    );
    assert_eq!(defaults.perplexity.search, PerplexitySearchMode::Fast);
    assert_eq!(defaults.http.connect_timeout, Duration::from_secs(3));
    assert_eq!(defaults.http.ttfb_timeout, Duration::from_secs(5));
    assert_eq!(defaults.http.probe_timeout, Duration::from_millis(1_500));
    assert_eq!(defaults.http.timeout, Duration::from_secs(20));
    assert_eq!(defaults.cache.disk.hard_bytes, 256 * 1024 * 1024);
    assert_eq!(defaults.cache.memory.max_bytes, 64 * 1024 * 1024);
    assert_eq!(defaults.cache.memory.max_entries, 1_000);
    assert_eq!(defaults.crawl.max_pages, 10);
    assert_eq!(defaults.crawl.max_depth, 2);

    let dir = common::temp_dir();
    let missing = dir.path().join("does-not-exist.toml");
    let err = load_config(Some(&missing)).unwrap_err();
    assert!(matches!(err, ConfigError::Io { path: _, source: _ }));
}

#[test]
fn custom_toml_overrides_providers_caches_http_crawl_daemon_secrets_and_mcp() {
    let config = parse_config(include_str!("fixtures/config-custom.toml")).unwrap();
    assert_eq!(
        config.fetch.paid,
        vec![PaidFetchProvider::Perplexity, PaidFetchProvider::Firecrawl]
    );
    assert_eq!(
        config.search.order,
        vec![SearchProvider::Perplexity, SearchProvider::DuckDuckGo]
    );
    assert_eq!(config.answer.order, vec![AnswerProvider::Exa]);
    assert_eq!(config.answer.retry_429_max_retries, 4);
    assert_eq!(config.answer.retry_429_max_wait, Duration::from_secs(12));
    assert_eq!(config.exa.search, ExaSearchMode::Auto);
    assert_eq!(
        config.perplexity.target,
        PerplexityTarget::Effort(PerplexityEffort::Low)
    );
    assert_eq!(config.perplexity.search, PerplexitySearchMode::Web);

    assert_eq!(config.http.connect_timeout, Duration::from_secs(2));
    assert_eq!(config.http.ttfb_timeout, Duration::from_secs(4));
    assert_eq!(config.http.probe_timeout, Duration::from_secs(1));
    assert_eq!(config.http.timeout, Duration::from_secs(15));
    assert_eq!(config.http.max_body_bytes, 10 * 1024 * 1024);
    assert_eq!(config.http.max_redirects, 5);
    assert_eq!(config.http.retry_429_max_wait, Duration::from_secs(1));
    assert_eq!(config.http.host_cache_ttl, Duration::from_mins(5));
    assert!(config.http.allow_private_hosts);
    assert_eq!(config.http.user_agent.as_deref(), Some("custom-lookup/1.0"));

    assert_eq!(config.cache.disk.max_entry_bytes, 4 * 1024 * 1024);
    assert_eq!(config.cache.disk.hard_entries, 2_000);
    assert_eq!(config.cache.disk.hard_bytes, 64 * 1024 * 1024);
    assert_eq!(config.cache.disk.unused_after, Duration::from_hours(7 * 24));
    assert_eq!(config.cache.memory.max_bytes, 16 * 1024 * 1024);
    assert_eq!(config.cache.memory.max_entries, 250);
    assert_eq!(config.cache.ttl.fetch.fresh, Duration::from_hours(6));
    assert_eq!(config.cache.ttl.search.fresh, Duration::from_mins(15));
    assert_eq!(config.cache.ttl.answer.stale, Duration::from_hours(72));

    assert_eq!(config.crawl.max_pages, 25);
    assert_eq!(config.crawl.max_depth, 3);
    assert_eq!(config.crawl.concurrency, 4);
    assert!(!config.crawl.child_prefix_only);
    assert!(!config.crawl.ignore_query_params);

    assert_eq!(
        config.daemon.lifecycle().idle_timeout,
        Duration::from_mins(30)
    );
    assert_eq!(config.daemon.limits().max_concurrent_rpc, 32);
    assert_eq!(config.secrets.limits().idle, Duration::from_mins(5));
    assert_eq!(config.secrets.limits().max_age, Duration::from_hours(1));
    assert_eq!(
        config.secrets.command.as_deref(),
        Some(["secret-helper".to_owned(), "get".to_owned()].as_slice())
    );
    assert_eq!(config.mcp.tools, vec!["fetch", "search"]);
    assert_eq!(config.mcp.default_read_chars, 10_000);
    assert_eq!(config.mcp.max_read_chars, 30_000);
    assert_eq!(config.mcp.max_session_pages, 32);
    assert_eq!(config.mcp.max_session_bytes, 16 * 1024 * 1024);

    // Custom disk limits open a real unixd-cache store cleanly.
    let dir = common::temp_dir();
    let cache = open_cache_with_limits(dir.path(), config.cache.disk).unwrap();
    assert_eq!(cache.usage().unwrap().entries, 0);

    // `perplexity.profile` works cleanly when effort/preset is omitted.
    let profile_toml = indoc! {r#"
        [perplexity]
        profile = "org-prof-42"
    "#};
    let profile_cfg = parse_config(profile_toml).unwrap();
    assert_eq!(
        profile_cfg.perplexity.target,
        PerplexityTarget::Profile("org-prof-42".to_owned())
    );
}

#[rstest]
#[case::unknown_key(
    "mystery = 1\n",
    indoc! {"
        invalid config: TOML parse error at line 1, column 1
          |
        1 | mystery = 1
          | ^^^^^^^
        unknown field `mystery`, expected one of `fetch`, `search`, `answer`, `decide`, `exa`, `firecrawl`, `parallel`, `perplexity`, `http`, `cache`, `crawl`, `daemon`, `secrets`, `mcp`, `github`, `code`, `pkg`, `docs`
    "},
)]
#[case::bad_duration(
    indoc! {r#"
        [http]
        timeout = "soon"
    "#},
    indoc! {r#"
        invalid config: TOML parse error at line 2, column 11
          |
        2 | timeout = "soon"
          |           ^^^^^^
        expected a non-negative integer in duration
    "#},
)]
#[case::bad_disk_key(
    indoc! {"
        [cache.disk]
        no_such_limit = 5
    "},
    indoc! {"
        invalid config: TOML parse error at line 2, column 1
          |
        2 | no_such_limit = 5
          | ^^^^^^^^^^^^^
        unknown field `no_such_limit`, expected one of `max_entry_bytes`, `hard_entries`, `hard_bytes`, `target_entries`, `target_bytes`, `unused_after`, `sweep_every`, `touch_after`
    "},
)]
#[case::wrong_answer_provider(
    indoc! {r#"
        [answer]
        order = ["duckduckgo"]
    "#},
    "invalid config key `answer.order`: unknown answer provider `duckduckgo` (expected one of: perplexity, exa, parallel)",
)]
#[case::duplicate_paid_fetch(
    indoc! {r#"
        [fetch]
        paid = ["exa", "exa"]
    "#},
    "invalid config key `fetch.paid`: duplicate provider `exa`",
)]
#[case::perplexity_conflict(
    indoc! {r#"
        [perplexity]
        effort = "fast"
        profile = "p1"
    "#},
    "invalid config key `perplexity.profile`: cannot set both `perplexity.profile` and `perplexity.effort`/`perplexity.preset`",
)]
#[case::bad_mcp_tool(
    indoc! {r#"
        [mcp]
        tools = ["shell"]
    "#},
    "invalid config key `mcp.tools`: unknown MCP tool `shell`; expected fetch, search, synthesize, answer, decide, map, crawl, code, pkg, docs, extract, or research",
)]
#[case::zero_timeout(
    indoc! {r#"
        [http]
        timeout = "0s"
    "#},
    "invalid config key `http.timeout`: timeout must be greater than zero",
)]
#[case::empty_search_order(
    indoc! {"
        [search]
        order = []
    "},
    "invalid config key `search.order`: provider list must not be empty",
)]
#[case::zero_max_concurrent_rpc(
    indoc! {"
        [daemon]
        max_concurrent_rpc = 0
    "},
    "invalid config key `daemon`: `daemon.max_concurrent_rpc` and `daemon.max_frame_bytes` must be at least 1",
)]
#[case::zero_mcp_pages(
    indoc! {"
        [mcp]
        max_session_pages = 0
    "},
    "invalid config key `mcp`: `mcp.max_session_pages` and `mcp.max_session_bytes` must be at least 1",
)]
fn unknown_keys_bad_durations_wrong_providers_and_conflicts_fail_at_load(
    #[case] toml: &str,
    #[case] expected: &str,
) {
    assert_eq!(parse_config(toml).unwrap_err().to_string(), expected);
}

#[test]
fn empty_fetch_paid_disables_paid_fallback() {
    let no_paid_cfg = parse_config(indoc! {"
        [fetch]
        paid = []
    "})
    .unwrap();
    assert_eq!(no_paid_cfg.fetch.paid, Vec::new());
}

#[tokio::test]
async fn walk_skips_missing_keys_and_failures_and_honors_provider_and_no_paid() {
    let order = vec![
        SearchProvider::Exa,
        SearchProvider::Perplexity,
        SearchProvider::DuckDuckGo,
    ];

    let ok = walk_providers(
        &order,
        None,
        PaidMode::Allowed,
        |var| var == "PERPLEXITY_API_KEY",
        |provider| async move {
            match provider {
                SearchProvider::Perplexity => Err("HTTP 503"),
                SearchProvider::DuckDuckGo => Ok("ddg-results"),
                SearchProvider::Exa | SearchProvider::Parallel | SearchProvider::Firecrawl => {
                    Err("should have been skipped")
                }
            }
        },
    )
    .await
    .unwrap();
    assert_eq!(ok.provider, SearchProvider::DuckDuckGo);
    assert_eq!(ok.output, "ddg-results");
    insta::assert_json_snapshot!("config_walk_notes", ok.notes);

    let err = walk_providers(
        &order,
        Some(SearchProvider::Exa),
        PaidMode::Disabled,
        |_| true,
        |_| async { Ok::<_, &str>("never") },
    )
    .await
    .unwrap_err();
    insta::assert_snapshot!("config_walk_no_paid_error", err.message);
}

#[test]
fn parallel_config_parses_providers_mode_and_validates_max_age_seconds() {
    let cfg = parse_config(indoc! {"
        [fetch]
        paid = ['exa', 'parallel']

        [search]
        order = ['parallel', 'exa']

        [parallel]
        search = 'advanced'
        max_age_seconds = 600
    "})
    .unwrap();
    assert_eq!(
        cfg.fetch.paid,
        vec![PaidFetchProvider::Exa, PaidFetchProvider::Parallel]
    );
    assert_eq!(
        cfg.search.order,
        vec![SearchProvider::Parallel, SearchProvider::Exa]
    );
    assert_eq!(cfg.parallel.search, ParallelSearchMode::Advanced);
    assert_eq!(cfg.parallel.max_age_seconds, Some(600));

    let too_low = parse_config(indoc! {"
        [parallel]
        max_age_seconds = 300
    "})
    .unwrap_err();
    assert!(matches!(
        too_low,
        ConfigError::Invalid {
            key: "parallel.max_age_seconds",
            message: _,
        }
    ));
}
