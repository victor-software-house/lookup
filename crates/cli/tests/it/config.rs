//! Integration tests for `LKP-010`: TOML configuration loading, compiled
//! defaults, full opt-in customization (disk/memory cache, TTLs, HTTP, crawl,
//! daemon, secrets, MCP), validation errors, and ordered provider walking.

use std::time::Duration;

use indoc::indoc;
use lookup_cli::cache::{PaidMode, open_cache_with_limits};
use lookup_cli::config::{
    AnswerProvider, Config, ConfigError, ExaSearchMode, PaidFetchProvider, ParallelSearchMode,
    PerplexityEffort, PerplexitySearchType, PerplexityTarget, SearchProvider, load_config,
    parse_config, walk_providers,
};
use tempfile::TempDir;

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
    assert_eq!(defaults.exa.search, ExaSearchMode::Lite);
    assert_eq!(
        defaults.perplexity.target,
        PerplexityTarget::Effort(PerplexityEffort::Fast)
    );
    assert_eq!(defaults.perplexity.search, PerplexitySearchType::Fast);
    assert_eq!(defaults.http.connect_timeout, Duration::from_secs(3));
    assert_eq!(defaults.http.ttfb_timeout, Duration::from_secs(5));
    assert_eq!(defaults.http.probe_timeout, Duration::from_millis(1_500));
    assert_eq!(defaults.http.timeout, Duration::from_secs(20));
    assert_eq!(defaults.cache.disk.hard_bytes, 256 * 1024 * 1024);
    assert_eq!(defaults.cache.memory.max_bytes, 64 * 1024 * 1024);
    assert_eq!(defaults.cache.memory.max_entries, 1_000);
    assert_eq!(defaults.crawl.max_pages, 10);
    assert_eq!(defaults.crawl.max_depth, 2);

    let dir = TempDir::new().unwrap();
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
    assert_eq!(config.exa.search, ExaSearchMode::Auto);
    assert_eq!(
        config.perplexity.target,
        PerplexityTarget::Effort(PerplexityEffort::Low)
    );
    assert_eq!(config.perplexity.search, PerplexitySearchType::Web);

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
    let dir = TempDir::new().unwrap();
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

#[test]
fn unknown_keys_bad_durations_wrong_providers_and_conflicts_fail_at_load() {
    let unknown = parse_config("mystery = 1\n").unwrap_err();
    assert!(unknown.to_string().contains("mystery"));

    let bad_duration = parse_config(indoc! {r#"
        [http]
        timeout = "soon"
    "#})
    .unwrap_err();
    assert!(bad_duration.to_string().contains("soon"));

    let bad_disk_key = parse_config(indoc! {"
        [cache.disk]
        no_such_limit = 5
    "})
    .unwrap_err();
    assert!(bad_disk_key.to_string().contains("no_such_limit"));

    let wrong_cmd = parse_config(indoc! {r#"
        [answer]
        order = ["duckduckgo"]
    "#})
    .unwrap_err();
    assert!(wrong_cmd.to_string().contains("answer.order"));

    let duplicate = parse_config(indoc! {r#"
        [fetch]
        paid = ["exa", "exa"]
    "#})
    .unwrap_err();
    assert!(duplicate.to_string().contains("fetch.paid"));

    let conflict = parse_config(indoc! {r#"
        [perplexity]
        effort = "fast"
        profile = "p1"
    "#})
    .unwrap_err();
    assert!(conflict.to_string().contains("perplexity.profile"));

    let bad_mcp_tool = parse_config(indoc! {r#"
        [mcp]
        tools = ["shell"]
    "#})
    .unwrap_err();
    assert!(bad_mcp_tool.to_string().contains("mcp.tools"));

    let zero_timeout = parse_config(indoc! {r#"
        [http]
        timeout = "0s"
    "#})
    .unwrap_err();
    assert!(zero_timeout.to_string().contains("http.timeout"));

    let empty_search = parse_config(indoc! {"
        [search]
        order = []
    "})
    .unwrap_err();
    assert!(empty_search.to_string().contains("search.order"));

    let zero_rpc = parse_config(indoc! {"
        [daemon]
        max_concurrent_rpc = 0
    "})
    .unwrap_err();
    assert!(zero_rpc.to_string().contains("daemon"));

    let zero_mcp_pages = parse_config(indoc! {"
        [mcp]
        max_session_pages = 0
    "})
    .unwrap_err();
    assert!(zero_mcp_pages.to_string().contains("mcp"));

    // Empty `fetch.paid = []` is valid (disables paid fetch fallback).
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
                SearchProvider::Exa | SearchProvider::Parallel => Err("should have been skipped"),
            }
        },
    )
    .await
    .unwrap();
    assert_eq!(ok.provider, SearchProvider::DuckDuckGo);
    assert_eq!(ok.value, "ddg-results");
    assert_eq!(ok.notes.len(), 2);
    assert!(ok.notes[0].contains("EXA_API_KEY"));
    assert!(ok.notes[1].contains("HTTP 503"));

    let err = walk_providers(
        &order,
        Some(SearchProvider::Exa),
        PaidMode::Disabled,
        |_| true,
        |_| async { Ok::<_, &str>("never") },
    )
    .await
    .unwrap_err();
    assert!(err.message.contains("--no-paid"));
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
