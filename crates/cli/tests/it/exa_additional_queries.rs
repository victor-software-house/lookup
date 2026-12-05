//! Integration tests for Exa `additionalQueries` serialization, validation,
//! cache-key isolation, and multi-claim Decisions `type=deep` routing.

use std::time::Duration;

use lookup_cli::cache::{CachePolicy, PaidMode, open_cache};
use lookup_cli::client::{LookupClient, SearchCallOptions, SynthesizeCallOptions};
use lookup_cli::config::{
    Config, ExaSearchMode, ParallelSearchMode, PerplexitySearchType, SearchProvider,
    default_search_order,
};
use lookup_cli::decisions::DecisionCalibration;
use lookup_cli::paid_fetch::PaidKeys;
use lookup_cli::search::{
    MAX_EXA_ADDITIONAL_QUERIES, SearchEndpoints, SearchError, SearchQuery, run_search,
    search_cache_key, search_cached,
};
use serde_json::{Value, json};
use tempfile::TempDir;
use wiremock::matchers::{body_partial_json, header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const EXA_SECRET: &str = "exa-additional-queries-secret-777";

fn base_query(query: &str) -> SearchQuery {
    SearchQuery {
        query: query.to_owned(),
        limit: 5,
        include_domains: Vec::new(),
        exclude_domains: Vec::new(),
        since: None,
        exa_mode: ExaSearchMode::Lite,
        explicit_exa_type: None,
        additional_queries: Vec::new(),
        perplexity_type: PerplexitySearchType::Fast,
        parallel_mode: ParallelSearchMode::Fast,
        parallel_max_age_seconds: None,
        decisions: Vec::new(),
        calibration: DecisionCalibration::default(),
        exa_dilution_limit: 5,
        synthesize: false,
        timeout: Duration::from_secs(10),
    }
}

fn exa_keys() -> PaidKeys {
    PaidKeys {
        exa: Some(EXA_SECRET.to_owned()),
        ..PaidKeys::default()
    }
}

fn exa_endpoints(uri: &str) -> SearchEndpoints {
    SearchEndpoints {
        exa: uri.to_owned(),
        perplexity: uri.to_owned(),
        parallel: uri.to_owned(),
        duckduckgo: uri.to_owned(),
    }
}

#[tokio::test]
async fn additional_queries_serialize_auto_route_to_deep_and_isolate_cache_keys() {
    let exa = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/search"))
        .and(header("x-api-key", EXA_SECRET))
        .and(body_partial_json(json!({
            "query": "rust async runtimes survey",
            "type": "deep",
            "numResults": 10,
            "additionalQueries": [
                "rust tokio smol comparison",
                "rust io_uring async runtime benchmarks"
            ]
        })))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw(include_str!("fixtures/exa-search.json"), "application/json"),
        )
        .expect(1)
        .mount(&exa)
        .await;

    let mut query = base_query("rust async runtimes survey");
    query.limit = 10;
    query.additional_queries = vec![
        "  rust tokio smol comparison  ".to_owned(),
        "rust io_uring async runtime benchmarks".to_owned(),
    ];

    let order = default_search_order();
    let dir = TempDir::new().unwrap();
    let cache = open_cache(dir.path()).unwrap();
    let keys = exa_keys();
    let endpoints = exa_endpoints(&exa.uri());

    let first = search_cached(
        &cache,
        &query,
        &order,
        None,
        PaidMode::Allowed,
        CachePolicy::Normal,
        &keys,
        &endpoints,
    )
    .await
    .unwrap();
    assert_eq!(first.method, "exa-deep");
    assert!(
        first
            .notes
            .iter()
            .any(|n| n.contains("routed Exa search to type=deep for additionalQueries"))
    );

    let second = search_cached(
        &cache,
        &query,
        &order,
        None,
        PaidMode::Allowed,
        CachePolicy::Normal,
        &keys,
        &endpoints,
    )
    .await
    .unwrap();
    assert_eq!(second.method, "exa-deep");

    let mut without_extra = query.clone();
    without_extra.additional_queries.clear();
    let mut different_extra = query.clone();
    different_extra.additional_queries = vec!["rust monoio compio comparison".to_owned()];

    let key_with = search_cache_key(&query, &order, PaidMode::Allowed, None).unwrap();
    let key_without = search_cache_key(&without_extra, &order, PaidMode::Allowed, None).unwrap();
    let key_diff = search_cache_key(&different_extra, &order, PaidMode::Allowed, None).unwrap();
    assert_ne!(key_with, key_without);
    assert_ne!(key_with, key_diff);

    exa.verify().await;
}

#[tokio::test]
async fn additional_queries_reject_invalid_modes_counts_blanks_and_other_providers() {
    let order = default_search_order();
    let keys = exa_keys();
    let endpoints = exa_endpoints("http://127.0.0.1:9");

    for explicit_mode in [ExaSearchMode::Lite, ExaSearchMode::Auto] {
        let mut q = base_query("rust lints");
        q.explicit_exa_type = Some(explicit_mode);
        q.additional_queries = vec!["cargo workspace lints".to_owned()];
        for provider in [None, Some(SearchProvider::Exa)] {
            let err = run_search(&q, &order, provider, PaidMode::Allowed, &keys, &endpoints)
                .await
                .unwrap_err();
            assert!(matches!(err, SearchError::UnsupportedFlag(_)));
            assert!(err.to_string().contains("--type deep"));
        }
    }

    let mut too_many = base_query("rust lints");
    too_many.additional_queries = (0..=MAX_EXA_ADDITIONAL_QUERIES)
        .map(|i| format!("variant {i}"))
        .collect();
    let err = run_search(
        &too_many,
        &order,
        Some(SearchProvider::Exa),
        PaidMode::Allowed,
        &keys,
        &endpoints,
    )
    .await
    .unwrap_err();
    assert!(matches!(err, SearchError::UnsupportedFlag(_)));
    assert!(err.to_string().contains("at most 10"));

    let mut blank = base_query("rust lints");
    blank.additional_queries = vec!["   ".to_owned()];
    let err = run_search(
        &blank,
        &order,
        Some(SearchProvider::Exa),
        PaidMode::Allowed,
        &keys,
        &endpoints,
    )
    .await
    .unwrap_err();
    assert!(matches!(err, SearchError::UnsupportedFlag(_)));
    assert!(err.to_string().contains("must not be empty"));

    let mut other_provider = base_query("rust lints");
    other_provider.additional_queries = vec!["cargo workspace lints".to_owned()];
    for provider in [
        SearchProvider::Perplexity,
        SearchProvider::Parallel,
        SearchProvider::DuckDuckGo,
    ] {
        let err = run_search(
            &other_provider,
            &order,
            Some(provider),
            PaidMode::Allowed,
            &keys,
            &endpoints,
        )
        .await
        .unwrap_err();
        assert!(matches!(err, SearchError::UnsupportedFlag(_)));
        assert!(err.to_string().contains("--additional-query"));
    }
}

#[tokio::test]
async fn multi_claim_decisions_auto_route_to_deep_and_respect_explicit_lite_override() {
    let deep_exa = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/search"))
        .and(body_partial_json(json!({
            "query": "rust 1.100 workspace lints",
            "type": "deep"
        })))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw(include_str!("fixtures/exa-search.json"), "application/json"),
        )
        .expect(1)
        .mount(&deep_exa)
        .await;

    let mut multi = base_query("rust 1.100 workspace lints");
    multi.decisions = vec![
        "lints=Does Rust 1.100 support workspace lints?".to_owned(),
        "msrv=Does Rust 1.100 require a new MSRV?".to_owned(),
    ];
    let order = default_search_order();
    let keys = exa_keys();

    let routed = run_search(
        &multi,
        &order,
        Some(SearchProvider::Exa),
        PaidMode::Allowed,
        &keys,
        &exa_endpoints(&deep_exa.uri()),
    )
    .await
    .unwrap();
    assert_eq!(routed.method, "exa-deep");
    assert!(
        routed
            .notes
            .iter()
            .any(|n| n.contains("routed Exa search to type=deep for multi-claim decisions (2"))
    );
    assert!(
        routed
            .notes
            .iter()
            .any(|n| n.contains("multi-claim Exa decisions ran with limit=5"))
    );

    let lite_exa = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/search"))
        .and(body_partial_json(json!({
            "query": "rust 1.100 workspace lints",
            "type": "lite"
        })))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw(include_str!("fixtures/exa-search.json"), "application/json"),
        )
        .expect(1)
        .mount(&lite_exa)
        .await;

    let mut explicit_lite = multi.clone();
    explicit_lite.explicit_exa_type = Some(ExaSearchMode::Lite);
    let stayed_lite = run_search(
        &explicit_lite,
        &order,
        Some(SearchProvider::Exa),
        PaidMode::Allowed,
        &keys,
        &exa_endpoints(&lite_exa.uri()),
    )
    .await
    .unwrap();
    assert_eq!(stayed_lite.method, "exa-lite");
    assert!(
        !stayed_lite
            .notes
            .iter()
            .any(|n| n.contains("routed Exa search to type=deep"))
    );

    let key_auto = search_cache_key(&multi, &order, PaidMode::Allowed, None).unwrap();
    let key_explicit = search_cache_key(&explicit_lite, &order, PaidMode::Allowed, None).unwrap();
    assert_ne!(key_auto, key_explicit);

    deep_exa.verify().await;
    lite_exa.verify().await;
}

#[tokio::test]
async fn synthesize_forwards_additional_queries_on_deep_search_wire_body() {
    let exa = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/search"))
        .and(header("x-api-key", EXA_SECRET))
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            include_str!("fixtures/exa-synthesis.json"),
            "application/json",
        ))
        .expect(1)
        .mount(&exa)
        .await;

    let client = LookupClient::builder()
        .config(Config::default())
        .keys(exa_keys())
        .search_endpoints(exa_endpoints(&exa.uri()))
        .without_cache()
        .build()
        .unwrap();

    let mut opts = SynthesizeCallOptions::new("rust 1.100 workspace lints");
    opts.additional_queries = vec!["cargo lints workspace inheritance".to_owned()];
    let res = client.synthesize(opts).await.unwrap();
    assert_eq!(res.method, "exa-deep-synthesis");

    let recorded = exa.received_requests().await.unwrap();
    assert_eq!(recorded.len(), 1);
    let body: Value = serde_json::from_slice(&recorded[0].body).unwrap();
    assert_eq!(body["type"], "deep");
    assert_eq!(
        body["additionalQueries"],
        json!(["cargo lints workspace inheritance"])
    );
    exa.verify().await;
}

#[tokio::test]
async fn auto_routed_deep_search_raises_default_timeout_and_honors_explicit_timeout() {
    let slow_ok = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/search"))
        .and(header("x-api-key", EXA_SECRET))
        .and(body_partial_json(json!({ "type": "deep" })))
        .respond_with(
            ResponseTemplate::new(200)
                .set_delay(Duration::from_millis(250))
                .set_body_raw(include_str!("fixtures/exa-search.json"), "application/json"),
        )
        .expect(1)
        .mount(&slow_ok)
        .await;

    let mut cfg = Config::default();
    cfg.http.timeout = Duration::from_millis(100);

    let ok_client = LookupClient::builder()
        .config(cfg.clone())
        .keys(exa_keys())
        .search_endpoints(exa_endpoints(&slow_ok.uri()))
        .without_cache()
        .build()
        .unwrap();

    let mut auto_opts = SearchCallOptions::new("rust 1.100 workspace lints");
    auto_opts.decisions = vec![
        "has_lints=bool:Does it support workspace lints?".to_owned(),
        "is_stable=bool:Is it in stable Rust?".to_owned(),
    ];
    let res = ok_client.search(auto_opts).await.unwrap();
    assert_eq!(res.method, "exa-deep");
    slow_ok.verify().await;

    let too_slow = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/search"))
        .and(header("x-api-key", EXA_SECRET))
        .respond_with(
            ResponseTemplate::new(200)
                .set_delay(Duration::from_millis(500))
                .set_body_raw(include_str!("fixtures/exa-search.json"), "application/json"),
        )
        .mount(&too_slow)
        .await;

    let strict_client = LookupClient::builder()
        .config(cfg)
        .keys(exa_keys())
        .search_endpoints(exa_endpoints(&too_slow.uri()))
        .without_cache()
        .build()
        .unwrap();

    let mut explicit_opts = SearchCallOptions::new("rust 1.100 workspace lints");
    explicit_opts.decisions = vec![
        "has_lints=bool:Does it support workspace lints?".to_owned(),
        "is_stable=bool:Is it in stable Rust?".to_owned(),
    ];
    explicit_opts.timeout = Some(Duration::from_millis(80));
    let err = strict_client.search(explicit_opts).await.unwrap_err();
    assert!(matches!(err, SearchError::Failed(_)));
}
