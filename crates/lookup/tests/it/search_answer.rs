//! Integration tests for `LKP-005` (`lookup search`) and `LKP-006`
//! (`lookup answer`): recorded provider replays, Exa Decisions and warnings,
//! Perplexity `effort` vs `profile`, `DuckDuckGo` HTML parsing, unsupported
//! flag rejection, fallback notes, caching, output rendering, and key
//! redaction.

use std::time::Duration;

use ctl_core::document::Block;
use ctl_core::prelude::Present as _;
use lookup::answer::{
    AnswerEndpoints, AnswerQuery, AnswerRetryPolicy, answer_cache_key, answer_cached, run_answer,
};
use lookup::cache::{CachePolicy, CacheStatus, CallTelemetry, PaidMode, open_cache};
use lookup::client::{LookupClient, SynthesizeCallOptions};
use lookup::config::{
    AnswerProvider, Config, ExaSearchMode, ParallelSearchMode, PerplexityEffort,
    PerplexitySearchMode, PerplexityTarget, SearchProvider, default_answer_order,
    default_search_order,
};
use lookup::decisions::{DecisionAnswer, DecisionCalibration, NoulVerdict};
use lookup::output::{AnswerOutput, SearchOutput};
use lookup::paid_fetch::PaidKeys;
use lookup::search::{
    SearchEndpoints, SearchError, SearchQuery, parse_duckduckgo_html, run_search, search_cache_key,
    search_cached,
};
use rstest::rstest;
use serde_json::{Value, json};
use wiremock::matchers::{body_partial_json, header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::common;

const EXA_SECRET: &str = "exa-search-answer-secret-777";
const PPLX_SECRET: &str = "pplx-search-answer-secret-888";
const PARALLEL_SECRET: &str = "parallel-search-secret-999";

fn base_search_query(query: &str) -> SearchQuery {
    SearchQuery {
        query: query.to_owned(),
        limit: 5,
        include_domains: Vec::new(),
        exclude_domains: Vec::new(),
        since: None,
        exa_mode: ExaSearchMode::Lite,
        explicit_exa_mode: None,
        additional_queries: Vec::new(),
        perplexity_mode: PerplexitySearchMode::Fast,
        parallel_mode: ParallelSearchMode::Fast,
        parallel_max_age_seconds: None,
        decisions: Vec::new(),
        calibration: DecisionCalibration::default(),
        exa_dilution_limit: 5,
        synthesize: false,
        timeout: Duration::from_secs(10),
    }
}

fn assert_cached_cost_hit(
    first: Option<&CallTelemetry>,
    second: Option<&CallTelemetry>,
    expected_cost: f64,
) {
    let first_t = first.unwrap();
    let second_t = second.unwrap();
    assert_eq!(
        first_t.cache_status,
        CacheStatus::Miss,
        "first call must be a cache miss"
    );
    assert!(
        (first_t.cost_usd.unwrap() - expected_cost).abs() < 1e-9,
        "first call must record upstream cost"
    );
    assert_eq!(
        second_t.cache_status,
        CacheStatus::Hit,
        "second call must be a cache hit"
    );
    assert!(
        second_t.cost_usd.unwrap().abs() < 1e-12,
        "cache hit must bill zero USD"
    );
    assert!(
        (second_t.avoided_cost_usd.unwrap() - expected_cost).abs() < 1e-9,
        "cache hit must record avoided upstream cost"
    );
}

async fn assert_exa_lite_wire_body(exa: &MockServer) {
    let recorded = exa.received_requests().await.unwrap();
    assert_eq!(
        recorded.len(),
        1,
        "expected one recorded Exa search request"
    );
    let wire_body: Value = serde_json::from_slice(&recorded[0].body).unwrap();
    for field in ["stream", "moderation", "additionalQueries"] {
        assert!(
            wire_body.get(field).is_none(),
            "unexpected {field}: {wire_body}"
        );
    }
    for field in ["livecrawlTimeout", "subpages"] {
        assert!(
            wire_body["contents"].get(field).is_none(),
            "unexpected contents.{field}: {wire_body}"
        );
    }
}

#[derive(Clone, Copy)]
enum ExaRedactionSurface {
    Json,
    CacheKey,
}

#[rstest]
#[tokio::test]
async fn search_exa_lite_with_decisions_warnings_and_caching(
    #[values(ExaRedactionSurface::Json, ExaRedactionSurface::CacheKey)]
    surface: ExaRedactionSurface,
) {
    let exa = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/search"))
        .and(header("x-api-key", EXA_SECRET))
        .and(body_partial_json(json!({
            "query": "rust 1.100 cargo lints",
            "type": "lite",
            "numResults": 5,
            "contents": { "highlights": true }
        })))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw(include_str!("fixtures/exa-search.json"), "application/json"),
        )
        .expect(1)
        .mount(&exa)
        .await;

    let mut query = base_search_query("rust 1.100 cargo lints");
    query
        .decisions
        .push("workspace_lints=Does Rust 1.100 support workspace cargo lints?".to_owned());
    let keys = PaidKeys {
        exa: Some(EXA_SECRET.to_owned()),
        ..PaidKeys::default()
    };
    let endpoints = SearchEndpoints {
        exa: exa.uri(),
        perplexity: exa.uri(),
        duckduckgo: exa.uri(),
        ..SearchEndpoints::default()
    };
    let dir = common::temp_dir();
    let cache = open_cache(dir.path()).unwrap();
    let order = default_search_order();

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
    assert_cached_cost_hit(first.telemetry.as_ref(), second.telemetry.as_ref(), 0.007);
    let (mut first_body, mut second_body) = (first.clone(), second);
    (first_body.telemetry, second_body.telemetry) = (None, None);
    assert_eq!(first_body, second_body);
    assert_eq!(first.method, "exa-lite");
    assert_eq!(
        first.decisions.get("workspace_lints"),
        Some(&DecisionAnswer::Noul {
            probability: 0.94,
            verdict: NoulVerdict::Yes,
            unsettled: false,
        })
    );
    insta::assert_json_snapshot!("search_exa_lite_notes", first.notes);

    let output = SearchOutput::from(first);
    let json_val: Value = serde_json::to_value(&output).unwrap();
    let json_text = serde_json::to_string(&output).unwrap();
    assert!(output.present().blocks().len() >= 2);
    assert_eq!(
        json_val["decisions"]["workspace_lints"]["verdict"],
        json!("yes")
    );
    let default_key = search_cache_key(&query, &order, PaidMode::Allowed, None).unwrap();
    let alt_key = search_cache_key(
        &query,
        &[SearchProvider::Perplexity, SearchProvider::Exa],
        PaidMode::Allowed,
        None,
    )
    .unwrap();
    assert_ne!(default_key.digest(), alt_key.digest());
    let text = match surface {
        ExaRedactionSurface::Json => json_text.as_str(),
        ExaRedactionSurface::CacheKey => default_key.digest(),
    };
    assert!(!text.contains(EXA_SECRET));
    assert_exa_lite_wire_body(&exa).await;
    exa.verify().await;
}

#[tokio::test]
async fn search_falls_back_to_perplexity_and_duckduckgo() {
    let pplx = MockServer::start().await;
    let ddg = MockServer::start().await;

    Mock::given(method("POST"))
        .and(path("/search"))
        .and(header("authorization", format!("Bearer {PPLX_SECRET}")))
        .and(body_partial_json(json!({
            "query": "perplexity fast search",
            "search_type": "fast",
            "max_results": 5,
            "search_domain_filter": ["docs.acme.test", "-spam.example"],
            "search_after_date_filter": "11/1/2026"
        })))
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            include_str!("fixtures/pplx-search.json"),
            "application/json",
        ))
        .mount(&pplx)
        .await;

    Mock::given(method("POST"))
        .and(path("/html/"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw(include_str!("fixtures/ddg-search.html"), "text/html"),
        )
        .mount(&ddg)
        .await;

    let order = default_search_order();
    let endpoints = SearchEndpoints {
        exa: pplx.uri(),
        perplexity: pplx.uri(),
        duckduckgo: format!("{}/html/", ddg.uri()),
        ..SearchEndpoints::default()
    };
    let pplx_keys = PaidKeys {
        perplexity: Some(PPLX_SECRET.to_owned()),
        ..PaidKeys::default()
    };

    let mut filtered = base_search_query("perplexity fast search");
    filtered.include_domains.push("docs.acme.test".to_owned());
    filtered.exclude_domains.push("spam.example".to_owned());
    filtered.since = Some("2026-11-01".to_owned());
    let pplx_hit = run_search(
        &filtered,
        &order,
        None,
        PaidMode::Allowed,
        &pplx_keys,
        &endpoints,
    )
    .await
    .unwrap();
    assert_eq!(pplx_hit.method, "perplexity-fast");
    assert_eq!(pplx_hit.results.len(), 1);
    assert!(pplx_hit.notes.iter().any(|n| n.contains("skipped exa")));

    // `--no-paid` falls back to DuckDuckGo HTML, unwrapping `uddg` and dropping
    // non-HTTP(S) links (`javascript:`).
    let ddg_hit = run_search(
        &base_search_query("rust unixd"),
        &order,
        None,
        PaidMode::Disabled,
        &pplx_keys,
        &endpoints,
    )
    .await
    .unwrap();
    assert_eq!(ddg_hit.method, "duckduckgo");
    assert_eq!(ddg_hit.results.len(), 2);
    assert_eq!(ddg_hit.results[0].url, "https://docs.acme.test/widget");
    assert_eq!(
        ddg_hit.results[1].url,
        "https://pkg.example.net/crates/widget"
    );
    assert_eq!(
        parse_duckduckgo_html(include_str!("fixtures/ddg-empty.html"), 10),
        Vec::new()
    );
}

#[tokio::test]
async fn search_rejects_unsupported_flags_and_preserves_fallback_errors() {
    let order = default_search_order();
    let endpoints = SearchEndpoints::default();
    let keys = PaidKeys {
        exa: Some(EXA_SECRET.to_owned()),
        perplexity: Some(PPLX_SECRET.to_owned()),
        ..PaidKeys::default()
    };

    let mut ddg_since = base_search_query("rust");
    ddg_since.since = Some("2026-01-01".to_owned());
    let ddg_err = run_search(
        &ddg_since,
        &order,
        Some(SearchProvider::DuckDuckGo),
        PaidMode::Allowed,
        &PaidKeys::default(),
        &endpoints,
    )
    .await
    .unwrap_err();
    assert!(matches!(ddg_err, SearchError::UnsupportedFlag(_)));

    let mut pplx_type = base_search_query("rust");
    pplx_type.explicit_exa_mode = Some(ExaSearchMode::Deep);
    let type_err = run_search(
        &pplx_type,
        &order,
        Some(SearchProvider::Perplexity),
        PaidMode::Allowed,
        &keys,
        &endpoints,
    )
    .await
    .unwrap_err();
    assert!(matches!(type_err, SearchError::UnsupportedFlag(_)));

    let mut pplx_decision = base_search_query("rust");
    pplx_decision
        .decisions
        .push("is_rust=Is Rust memory safe?".to_owned());
    let dec_err = run_search(
        &pplx_decision,
        &order,
        Some(SearchProvider::Perplexity),
        PaidMode::Allowed,
        &keys,
        &endpoints,
    )
    .await
    .unwrap_err();
    assert!(matches!(dec_err, SearchError::UnsupportedFlag(_)));

    let fallback_err = run_search(
        &ddg_since,
        &order,
        None,
        PaidMode::Allowed,
        &PaidKeys::default(),
        &endpoints,
    )
    .await
    .unwrap_err();
    assert!(matches!(fallback_err, SearchError::Failed(_)));

    let mut duplicate = base_search_query("rust");
    duplicate.decisions.push("dup=First question?".to_owned());
    duplicate.decisions.push("dup=Second question?".to_owned());
    let dup_err = run_search(
        &duplicate,
        &order,
        Some(SearchProvider::Exa),
        PaidMode::Allowed,
        &keys,
        &endpoints,
    )
    .await
    .unwrap_err();
    assert!(matches!(dup_err, SearchError::UnsupportedFlag(_)));

    insta::assert_json_snapshot!(
        "search_unsupported_flag_errors",
        json!({
            "ddg_since": ddg_err.to_string(),
            "pplx_type": type_err.to_string(),
            "pplx_decision": dec_err.to_string(),
            "fallback": fallback_err.to_string(),
            "duplicate_decision": dup_err.to_string(),
        })
    );
}

async fn mount_pplx_agent_mock(server: &MockServer, expected_body: Value) {
    Mock::given(method("POST"))
        .and(path("/v1/agent"))
        .and(header("authorization", format!("Bearer {PPLX_SECRET}")))
        .and(body_partial_json(expected_body))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw(include_str!("fixtures/pplx-agent.json"), "application/json"),
        )
        .expect(1)
        .mount(server)
        .await;
}

#[tokio::test]
async fn answer_perplexity_effort_and_profile_reach_request_and_cache() {
    let pplx_effort = MockServer::start().await;
    let pplx_profile = MockServer::start().await;

    mount_pplx_agent_mock(
        &pplx_effort,
        json!({
            "input": "How do Rust workspace lints work?",
            "effort": "low"
        }),
    )
    .await;
    mount_pplx_agent_mock(
        &pplx_profile,
        json!({
            "input": "How do Rust workspace lints work?",
            "profile": { "id": "custom-research-1", "type": "custom" }
        }),
    )
    .await;

    let order = default_answer_order();
    let dir = common::temp_dir();
    let cache = open_cache(dir.path()).unwrap();
    let keys = PaidKeys {
        perplexity: Some(PPLX_SECRET.to_owned()),
        ..PaidKeys::default()
    };

    let effort_query = AnswerQuery {
        question: "How do Rust workspace lints work?".to_owned(),
        perplexity_target: PerplexityTarget::Effort(PerplexityEffort::Low),
        timeout: Duration::from_secs(10),
        retry_429: AnswerRetryPolicy::default(),
    };
    let ep_effort = AnswerEndpoints {
        perplexity: pplx_effort.uri(),
        exa: pplx_effort.uri(),
    };
    let first = answer_cached(
        &cache,
        &effort_query,
        &order,
        None,
        PaidMode::Allowed,
        CachePolicy::Normal,
        &keys,
        &ep_effort,
    )
    .await
    .unwrap();
    let second = answer_cached(
        &cache,
        &effort_query,
        &order,
        None,
        PaidMode::Allowed,
        CachePolicy::Normal,
        &keys,
        &ep_effort,
    )
    .await
    .unwrap();
    assert_cached_cost_hit(
        first.telemetry.as_ref(),
        second.telemetry.as_ref(),
        0.001_61,
    );
    let (mut first_body, mut second_body) = (first.clone(), second);
    (first_body.telemetry, second_body.telemetry) = (None, None);
    assert_eq!(first_body, second_body);
    assert_eq!(first.method, "perplexity-agent");
    assert!(first.answer.contains("[workspace.lints]"));

    let profile_query = AnswerQuery {
        question: "How do Rust workspace lints work?".to_owned(),
        perplexity_target: PerplexityTarget::Profile("custom-research-1".to_owned()),
        timeout: Duration::from_secs(10),
        retry_429: AnswerRetryPolicy::default(),
    };
    let ep_profile = AnswerEndpoints {
        perplexity: pplx_profile.uri(),
        exa: pplx_profile.uri(),
    };
    let prof_ans = run_answer(
        &profile_query,
        &order,
        Some(AnswerProvider::Perplexity),
        PaidMode::Allowed,
        &keys,
        &ep_profile,
    )
    .await
    .unwrap();
    assert_eq!(prof_ans.method, "perplexity-agent");

    pplx_effort.verify().await;
    pplx_profile.verify().await;
}

#[rstest]
#[tokio::test]
async fn answer_falls_back_to_exa_and_redacts_secrets(
    #[values(EXA_SECRET, PPLX_SECRET)] secret: &str,
) {
    let exa = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/answer"))
        .and(header("x-api-key", EXA_SECRET))
        .and(body_partial_json(json!({
            "query": "How do Rust workspace lints work?",
            "text": false
        })))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw(include_str!("fixtures/exa-answer.json"), "application/json"),
        )
        .expect(1)
        .mount(&exa)
        .await;

    let order = default_answer_order();
    let query = AnswerQuery {
        question: "How do Rust workspace lints work?".to_owned(),
        perplexity_target: PerplexityTarget::Effort(PerplexityEffort::Fast),
        timeout: Duration::from_secs(10),
        retry_429: AnswerRetryPolicy::default(),
    };
    let keys = PaidKeys {
        exa: Some(EXA_SECRET.to_owned()),
        ..PaidKeys::default()
    };
    let endpoints = AnswerEndpoints {
        perplexity: exa.uri(),
        exa: exa.uri(),
    };
    let ans = run_answer(&query, &order, None, PaidMode::Allowed, &keys, &endpoints)
        .await
        .unwrap();
    assert_eq!(ans.method, "exa-answer");
    insta::assert_json_snapshot!("answer_exa_fallback_notes", ans.notes);

    let output = AnswerOutput::from(ans);
    let json_val: Value = serde_json::to_value(&output).unwrap();
    assert_eq!(json_val["method"], "exa-answer");
    assert!(output.present().blocks().len() >= 2);
    let default_key = answer_cache_key(&query, &order, PaidMode::Allowed, None)
        .unwrap()
        .digest()
        .to_owned();
    let alt_key = answer_cache_key(
        &query,
        &[AnswerProvider::Exa, AnswerProvider::Perplexity],
        PaidMode::Allowed,
        None,
    )
    .unwrap()
    .digest()
    .to_owned();
    assert_ne!(default_key, alt_key);
    let dump = format!("{json_val} {default_key}");
    assert!(!dump.contains(secret));
    exa.verify().await;
}

#[tokio::test]
async fn synthesize_exa_deep_decodes_grounding_and_rejects_lite() {
    let exa = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/search"))
        .and(header("x-api-key", EXA_SECRET))
        .and(body_partial_json(json!({
            "query": "rust 1.100 workspace lints",
            "type": "deep",
            "outputSchema": { "type": "text" }
        })))
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            include_str!("fixtures/exa-synthesis.json"),
            "application/json",
        ))
        .expect(1)
        .mount(&exa)
        .await;

    let client = LookupClient::builder()
        .config(Config::default())
        .keys(PaidKeys {
            exa: Some(EXA_SECRET.to_owned()),
            ..PaidKeys::default()
        })
        .without_cache()
        .search_endpoints(SearchEndpoints {
            exa: exa.uri(),
            perplexity: exa.uri(),
            duckduckgo: exa.uri(),
            ..SearchEndpoints::default()
        })
        .build()
        .unwrap();

    let result = client
        .synthesize(SynthesizeCallOptions::new("rust 1.100 workspace lints"))
        .await
        .unwrap();
    assert_eq!(result.method, "exa-deep-synthesis");
    assert_eq!(result.results.len(), 2);
    let syn = result.synthesis.as_ref().unwrap();
    assert_eq!(syn.grounding.len(), 1);
    assert_eq!(syn.grounding[0].field, "content");
    assert_eq!(syn.grounding[0].confidence, "high");
    assert_eq!(syn.grounding[0].citations.len(), 2);

    let output = SearchOutput::from(result);
    let doc = output.present();
    let rendered = doc
        .blocks()
        .iter()
        .find_map(
            |block| {
                if let Block::Verbatim(text) = block { Some(text.as_str()) } else { None }
            },
        )
        .unwrap();
    insta::assert_snapshot!("synthesize_exa_deep_rendered", rendered);

    let mut lite_opts = SynthesizeCallOptions::new("rust 1.100 workspace lints");
    lite_opts.search_mode = ExaSearchMode::Lite;
    let err = client.synthesize(lite_opts).await.unwrap_err();
    assert!(matches!(err, SearchError::UnsupportedFlag(_)));

    let plain_q = base_search_query("rust 1.100 workspace lints");
    let mut synth_q = base_search_query("rust 1.100 workspace lints");
    synth_q.synthesize = true;
    let order = default_search_order();
    let plain_key = search_cache_key(&plain_q, &order, PaidMode::Allowed, None)
        .unwrap()
        .digest()
        .to_owned();
    let synth_key = search_cache_key(&synth_q, &order, PaidMode::Allowed, None)
        .unwrap()
        .digest()
        .to_owned();
    assert_ne!(plain_key, synth_key);
    exa.verify().await;
}

#[tokio::test]
async fn search_parallel_sends_policy_surfaces_warnings_and_isolates_cache() {
    let parallel = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/search"))
        .and(header("x-api-key", PARALLEL_SECRET))
        .and(body_partial_json(json!({
            "objective": "acme workspace lints",
            "search_queries": ["acme workspace lints"],
            "mode": "fast",
            "advanced_settings": {
                "max_results": 5,
                "source_policy": {
                    "include_domains": ["acme.test"],
                    "exclude_domains": ["spam.example"],
                    "after_date": "2026-11-01"
                },
                "fetch_policy": {
                    "max_age_seconds": 600
                }
            }
        })))
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            include_str!("fixtures/parallel-search.json"),
            "application/json",
        ))
        .expect(1)
        .mount(&parallel)
        .await;

    let mut query = base_search_query("acme workspace lints");
    query.include_domains.push("acme.test".to_owned());
    query.exclude_domains.push("spam.example".to_owned());
    query.since = Some("2026-11-01".to_owned());
    query.parallel_max_age_seconds = Some(600);

    let keys = PaidKeys {
        parallel: Some(PARALLEL_SECRET.to_owned()),
        ..PaidKeys::default()
    };
    let endpoints = SearchEndpoints {
        parallel: parallel.uri(),
        ..SearchEndpoints::default()
    };
    let order = default_search_order();
    let result = run_search(
        &query,
        &order,
        Some(SearchProvider::Parallel),
        PaidMode::Allowed,
        &keys,
        &endpoints,
    )
    .await
    .unwrap();
    assert_eq!(result.method, "parallel-fast");
    assert_eq!(result.results.len(), 1);
    insta::assert_json_snapshot!("search_parallel_notes", result.notes);
    assert!(!format!("{result:?}").contains(PARALLEL_SECRET));

    let mut adv_query = query.clone();
    adv_query.parallel_mode = ParallelSearchMode::Advanced;
    let fast_key = search_cache_key(
        &query,
        &order,
        PaidMode::Allowed,
        Some(SearchProvider::Parallel),
    )
    .unwrap()
    .digest()
    .to_owned();
    let adv_key = search_cache_key(
        &adv_query,
        &order,
        PaidMode::Allowed,
        Some(SearchProvider::Parallel),
    )
    .unwrap()
    .digest()
    .to_owned();
    assert_ne!(fast_key, adv_key);
    parallel.verify().await;
}

#[tokio::test]
async fn search_parallel_rejects_exa_only_flags() {
    let keys = PaidKeys {
        parallel: Some(PARALLEL_SECRET.to_owned()),
        ..PaidKeys::default()
    };
    let endpoints = SearchEndpoints::default();
    let order = default_search_order();

    let mut bad_type = base_search_query("rust 1.100 cargo lints");
    bad_type.explicit_exa_mode = Some(ExaSearchMode::Deep);
    let err = run_search(
        &bad_type,
        &order,
        Some(SearchProvider::Parallel),
        PaidMode::Allowed,
        &keys,
        &endpoints,
    )
    .await
    .unwrap_err();
    assert!(matches!(err, SearchError::UnsupportedFlag(_)));

    let mut bad_decision = base_search_query("rust 1.100 cargo lints");
    bad_decision.decisions.push("q=Is this true?".to_owned());
    let err = run_search(
        &bad_decision,
        &order,
        Some(SearchProvider::Parallel),
        PaidMode::Allowed,
        &keys,
        &endpoints,
    )
    .await
    .unwrap_err();
    assert!(matches!(err, SearchError::UnsupportedFlag(_)));
}
