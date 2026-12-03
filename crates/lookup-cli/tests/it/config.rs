//! Integration tests for `LKP-009`: YAML configuration parsing, default
//! provider orders, validation errors, and ordered provider fallback walks.

use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering};

use lookup_cli::cache::PaidMode;
use lookup_cli::config::{
    AnswerProvider, Config, ConfigError, ExaSearchMode, PaidFetchProvider, PerplexityEffort,
    PerplexitySearchType, PerplexityTarget, SearchProvider, load_config, parse_config,
    walk_providers,
};

#[test]
fn missing_default_file_and_empty_yaml_yield_compiled_defaults() {
    let defaults = Config::default();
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
    assert_eq!(defaults.perplexity.search, PerplexitySearchType::Fast);
    assert_eq!(
        defaults.perplexity.target,
        PerplexityTarget::Effort(PerplexityEffort::Fast)
    );

    assert_eq!(parse_config("").unwrap(), defaults);
    assert_eq!(parse_config("# comment only").unwrap(), defaults);
}

#[test]
fn config_file_reorders_and_shortens_lists_and_sets_modes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.yaml");
    fs::write(&path, include_str!("fixtures/config-custom.yaml")).unwrap();

    let cfg = load_config(Some(&path)).unwrap();
    assert_eq!(
        cfg.fetch.paid,
        vec![PaidFetchProvider::Firecrawl, PaidFetchProvider::Exa]
    );
    assert_eq!(
        cfg.search.order,
        vec![SearchProvider::Perplexity, SearchProvider::Exa]
    );
    assert_eq!(cfg.answer.order, vec![AnswerProvider::Exa]);
    assert_eq!(cfg.exa.search, ExaSearchMode::Auto);
    assert_eq!(cfg.perplexity.search, PerplexitySearchType::Web);
    assert_eq!(
        cfg.perplexity.target,
        PerplexityTarget::Profile("prof_12345".to_owned())
    );
}

#[test]
fn unknown_keys_wrong_command_providers_and_conflicts_fail_at_load() {
    let unknown_top = parse_config("bogus_key: 1").unwrap_err();
    assert!(
        unknown_top.to_string().contains("bogus_key"),
        "expected offending key name in error, got: {unknown_top}"
    );

    let wrong_cmd = parse_config("{fetch: {paid: [duckduckgo]}}").unwrap_err();
    assert!(
        wrong_cmd.to_string().contains("duckduckgo"),
        "expected offending provider in error, got: {wrong_cmd}"
    );

    let wrong_answer = parse_config("{answer: {order: [firecrawl]}}").unwrap_err();
    assert!(
        wrong_answer.to_string().contains("firecrawl"),
        "expected offending provider in error, got: {wrong_answer}"
    );

    let duplicate = parse_config("{search: {order: [exa, exa]}}").unwrap_err();
    assert!(matches!(
        duplicate,
        ConfigError::DuplicateProvider {
            key: "search.order",
            provider: "exa"
        }
    ));

    let empty = parse_config("{fetch: {paid: []}}").unwrap_err();
    assert!(matches!(
        empty,
        ConfigError::EmptyOrder { key: "fetch.paid" }
    ));

    let conflict = parse_config("{perplexity: {effort: low, profile: p1}}").unwrap_err();
    assert!(matches!(conflict, ConfigError::ConflictingPerplexityTarget));

    let preset_alias = parse_config("{perplexity: {preset: medium}}").unwrap();
    assert_eq!(
        preset_alias.perplexity.target,
        PerplexityTarget::Effort(PerplexityEffort::Medium)
    );
}

#[tokio::test]
async fn walk_skips_missing_keys_and_failures_and_honors_provider_and_no_paid() {
    let order = [
        SearchProvider::Exa,
        SearchProvider::Perplexity,
        SearchProvider::DuckDuckGo,
    ];

    // Exa has no key; Perplexity fails; DuckDuckGo succeeds with both skips
    // recorded in `notes`.
    let calls = AtomicUsize::new(0);
    let ok = walk_providers(
        &order,
        None,
        PaidMode::Allowed,
        |var| var == "PERPLEXITY_API_KEY",
        |provider| {
            calls.fetch_add(1, Ordering::SeqCst);
            async move {
                match provider {
                    SearchProvider::Perplexity => Err("HTTP 503"),
                    SearchProvider::DuckDuckGo => Ok("ddg-results"),
                    SearchProvider::Exa => panic!("Exa should be skipped when key is missing"),
                }
            }
        },
    )
    .await
    .unwrap();
    assert_eq!(ok.provider, SearchProvider::DuckDuckGo);
    assert_eq!(ok.value, "ddg-results");
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert_eq!(ok.notes.len(), 2);
    assert!(ok.notes[0].contains("exa") && ok.notes[0].contains("EXA_API_KEY"));
    assert!(ok.notes[1].contains("perplexity") && ok.notes[1].contains("HTTP 503"));

    // `--provider` runs only the named provider with zero fallback.
    let only_calls = AtomicUsize::new(0);
    let only_err = walk_providers(
        &order,
        Some(SearchProvider::Perplexity),
        PaidMode::Allowed,
        |_| true,
        |_| {
            only_calls.fetch_add(1, Ordering::SeqCst);
            async { Err::<&str, &str>("rate limited") }
        },
    )
    .await
    .unwrap_err();
    assert_eq!(only_calls.load(Ordering::SeqCst), 1);
    assert!(only_err.message.contains("perplexity") && only_err.message.contains("rate limited"));

    // `--no-paid` on paid-only fetch order sends zero requests and names the
    // skipped steps.
    let paid_calls = AtomicUsize::new(0);
    let paid_err = walk_providers(
        &[PaidFetchProvider::Exa, PaidFetchProvider::Perplexity],
        None,
        PaidMode::Disabled,
        |_| true,
        |_| {
            paid_calls.fetch_add(1, Ordering::SeqCst);
            async { Ok::<&str, &str>("unreachable") }
        },
    )
    .await
    .unwrap_err();
    assert_eq!(paid_calls.load(Ordering::SeqCst), 0);
    assert_eq!(paid_err.notes.len(), 2);
    assert!(paid_err.notes[0].contains("exa") && paid_err.notes[0].contains("--no-paid"));
    assert!(paid_err.notes[1].contains("perplexity") && paid_err.notes[1].contains("--no-paid"));
}
