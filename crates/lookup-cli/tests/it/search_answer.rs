//! Integration tests for `LKP-005` (`lookup search`) and `LKP-006`
//! (`lookup answer`): recorded provider replays, Exa Decisions and warnings,
//! Perplexity `effort` vs `profile`, `DuckDuckGo` HTML parsing, unsupported
//! flag rejection, fallback notes, caching, output rendering, and key
//! redaction.

use std::time::Duration;

use ctl_core::prelude::Present as _;
use lookup_cli::answer::{
    AnswerEndpoints, AnswerQuery, answer_cache_key, answer_cached, run_answer,
};
use lookup_cli::cache::{CachePolicy, PaidMode, open_cache};
use lookup_cli::config::{
    AnswerProvider, ExaSearchMode, PerplexityEffort, PerplexitySearchType, PerplexityTarget,
    SearchProvider, default_answer_order, default_search_order,
};
use lookup_cli::output::{AnswerOutput, SearchOutput};
use lookup_cli::paid_fetch::PaidKeys;
use lookup_cli::search::{
    SearchEndpoints, SearchError, SearchQuery, run_search, search_cache_key, search_cached,
};
use serde_json::{Value, json};
use tempfile::TempDir;
use wiremock::matchers::{body_partial_json, header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const EXA_SECRET: &str = "exa-search-answer-secret-777";
const PPLX_SECRET: &str = "pplx-search-answer-secret-888";

fn base_search_query(query: &str) -> SearchQuery {
    SearchQuery {
        query: query.to_owned(),
        limit: 5,
        include_domains: Vec::new(),
        exclude_domains: Vec::new(),
        since: None,
        exa_mode: ExaSearchMode::Lite,
        explicit_exa_type: None,
        perplexity_type: PerplexitySearchType::Fast,
        decisions: Vec::new(),
        timeout: Duration::from_secs(10),
    }
}

#[tokio::test]
async fn search_exa_lite_with_decisions_warnings_and_caching() {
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

    let mut req = base_search_query("rust 1.100 cargo lints");
    req.decisions
        .push("workspace_lints=Does Rust 1.100 support workspace cargo lints?".to_owned());
    let keys = PaidKeys {
        exa: Some(EXA_SECRET.to_owned()),
        perplexity: None,
        firecrawl: None,
    };
    let endpoints = SearchEndpoints {
        exa: exa.uri(),
        perplexity: exa.uri(),
        duckduckgo: exa.uri(),
    };
    let dir = TempDir::new().unwrap();
    let cache = open_cache(dir.path()).unwrap();
    let order = default_search_order();

    // First call hits upstream; second call hits unixd-cache (expect(1)).
    let first = search_cached(
        &cache,
        &req,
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
        &req,
        &order,
        None,
        PaidMode::Allowed,
        CachePolicy::Normal,
        &keys,
        &endpoints,
    )
    .await
    .unwrap();
    assert_eq!(first, second);
    assert_eq!(first.method, "exa-lite");
    assert_eq!(first.results.len(), 1);
    assert_eq!(first.results[0].title, "Rust 1.100 Release Notes");
    assert_eq!(
        first.decisions.get("workspace_lints").map(String::as_str),
        Some("yes (p=0.94)")
    );
    assert!(
        first
            .notes
            .iter()
            .any(|note| note.contains("IGNORED_FIELD"))
    );
    assert!(
        first
            .notes
            .iter()
            .any(|note| note.contains("FRESHNESS_FALLBACK"))
    );

    // Output renders cleanly in both text and JSON, with zero key leaks.
    let output = SearchOutput::from(first);
    let json_text = serde_json::to_string(&output).unwrap();
    let doc_blocks = output.present().blocks().len();
    assert!(doc_blocks >= 2);
    assert!(json_text.contains("workspace_lints"));
    let cache_key = search_cache_key(&req, &order, PaidMode::Allowed, None).unwrap();
    let reordered_key = search_cache_key(
        &req,
        &[SearchProvider::Perplexity, SearchProvider::Exa],
        PaidMode::Allowed,
        None,
    )
    .unwrap();
    assert_ne!(cache_key.digest(), reordered_key.digest());
    assert!(!json_text.contains(EXA_SECRET));
    assert!(!cache_key.digest().contains(EXA_SECRET));

    exa.verify().await;
}

#[tokio::test]
async fn search_falls_back_to_perplexity_and_duckduckgo_and_rejects_unsupported_flags() {
    let pplx = MockServer::start().await;
    let ddg = MockServer::start().await;

    Mock::given(method("POST"))
        .and(path("/search"))
        .and(header("authorization", format!("Bearer {PPLX_SECRET}")))
        .and(body_partial_json(json!({
            "query": "perplexity fast search",
            "search_type": "fast",
            "max_results": 5,
            "search_domain_filter": ["docs.perplexity.ai", "-spam.example"],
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
    };

    // 1. Missing EXA_API_KEY skips Exa and runs Perplexity fast with domain &
    //    date filters.
    let mut pplx_req = base_search_query("perplexity fast search");
    pplx_req
        .include_domains
        .push("docs.perplexity.ai".to_owned());
    pplx_req.exclude_domains.push("spam.example".to_owned());
    pplx_req.since = Some("2026-11-01".to_owned());
    let pplx_keys = PaidKeys {
        exa: None,
        perplexity: Some(PPLX_SECRET.to_owned()),
        firecrawl: None,
    };
    let pplx_res = run_search(
        &pplx_req,
        &order,
        None,
        PaidMode::Allowed,
        &pplx_keys,
        &endpoints,
    )
    .await
    .unwrap();
    assert_eq!(pplx_res.method, "perplexity-fast");
    assert_eq!(pplx_res.results.len(), 1);
    assert!(pplx_res.notes.iter().any(|n| n.contains("skipped exa")));

    // 2. `--no-paid` skips paid search providers and parses recorded DuckDuckGo
    //    HTML (unwrapping `uddg` redirect links).
    let ddg_req = base_search_query("rust unixd");
    let ddg_res = run_search(
        &ddg_req,
        &order,
        None,
        PaidMode::Disabled,
        &pplx_keys,
        &endpoints,
    )
    .await
    .unwrap();
    assert_eq!(ddg_res.method, "duckduckgo");
    assert_eq!(ddg_res.results.len(), 2);
    assert_eq!(ddg_res.results[0].url, "https://docs.rs/unixd");
    assert_eq!(ddg_res.results[1].url, "https://crates.io/crates/unixd");

    // 3. Unsupported flags on DuckDuckGo and Perplexity return explicit errors
    //    rather than silently dropping the flag.
    let mut bad_ddg = base_search_query("rust");
    bad_ddg.since = Some("2026-01-01".to_owned());
    let err = run_search(
        &bad_ddg,
        &order,
        Some(SearchProvider::DuckDuckGo),
        PaidMode::Allowed,
        &PaidKeys::default(),
        &endpoints,
    )
    .await
    .unwrap_err();
    assert!(matches!(err, SearchError::UnsupportedFlag(_)));
    assert!(err.to_string().contains("--since"));

    let mut bad_type = base_search_query("rust");
    bad_type.explicit_exa_type = Some(ExaSearchMode::Deep);
    let type_err = run_search(
        &bad_type,
        &order,
        Some(SearchProvider::Perplexity),
        PaidMode::Allowed,
        &pplx_keys,
        &endpoints,
    )
    .await
    .unwrap_err();
    assert!(matches!(type_err, SearchError::UnsupportedFlag(_)));
    assert!(type_err.to_string().contains("--type"));

    let mut bad_pplx = base_search_query("rust");
    bad_pplx
        .decisions
        .push("is_rust=Is Rust memory safe?".to_owned());
    let pplx_err = run_search(
        &bad_pplx,
        &order,
        Some(SearchProvider::Perplexity),
        PaidMode::Allowed,
        &pplx_keys,
        &endpoints,
    )
    .await
    .unwrap_err();
    assert!(matches!(pplx_err, SearchError::UnsupportedFlag(_)));
    assert!(pplx_err.to_string().contains("--decision"));

    // 4. Fallback walk when paid providers fail and DuckDuckGo rejects
    //    `--since` returns SearchError::Failed (preserving prior skip notes and
    //    stale fallback eligibility), not UnsupportedFlag.
    let mut fallback_since = base_search_query("rust");
    fallback_since.since = Some("2026-01-01".to_owned());
    let fallback_err = run_search(
        &fallback_since,
        &order,
        None,
        PaidMode::Allowed,
        &PaidKeys::default(),
        &endpoints,
    )
    .await
    .unwrap_err();
    assert!(matches!(fallback_err, SearchError::Failed(_)));
    assert!(fallback_err.to_string().contains("skipped exa"));

    // 5. `--decision` treats non-identifier text before `=` as part of the
    //    question and rejects duplicate decision names.
    let mut dup_req = base_search_query("rust");
    dup_req.decisions.push("dup=First question?".to_owned());
    dup_req.decisions.push("dup=Second question?".to_owned());
    let dup_err = run_search(
        &dup_req,
        &order,
        Some(SearchProvider::Exa),
        PaidMode::Allowed,
        &PaidKeys {
            exa: Some(EXA_SECRET.to_owned()),
            perplexity: None,
            firecrawl: None,
        },
        &endpoints,
    )
    .await
    .unwrap_err();
    assert!(matches!(dup_err, SearchError::UnsupportedFlag(_)));
    assert!(dup_err.to_string().contains("duplicate"));
}

#[tokio::test]
async fn answer_perplexity_effort_profile_and_exa_fallback_render_text_and_json() {
    let pplx_effort = MockServer::start().await;
    let pplx_profile = MockServer::start().await;
    let exa = MockServer::start().await;

    Mock::given(method("POST"))
        .and(path("/v1/agent"))
        .and(header("authorization", format!("Bearer {PPLX_SECRET}")))
        .and(body_partial_json(json!({
            "input": "How do Rust workspace lints work?",
            "effort": "low"
        })))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw(include_str!("fixtures/pplx-agent.json"), "application/json"),
        )
        .expect(1)
        .mount(&pplx_effort)
        .await;

    Mock::given(method("POST"))
        .and(path("/v1/agent"))
        .and(body_partial_json(json!({
            "input": "How do Rust workspace lints work?",
            "profile": { "id": "custom-research-1", "type": "custom" }
        })))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw(include_str!("fixtures/pplx-agent.json"), "application/json"),
        )
        .expect(1)
        .mount(&pplx_profile)
        .await;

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
    let dir = TempDir::new().unwrap();
    let cache = open_cache(dir.path()).unwrap();

    // 1. Perplexity effort reaches the request body and caches cleanly.
    let effort_req = AnswerQuery {
        question: "How do Rust workspace lints work?".to_owned(),
        perplexity_target: PerplexityTarget::Effort(PerplexityEffort::Low),
        timeout: Duration::from_secs(10),
    };
    let keys = PaidKeys {
        exa: Some(EXA_SECRET.to_owned()),
        perplexity: Some(PPLX_SECRET.to_owned()),
        firecrawl: None,
    };
    let ep_effort = AnswerEndpoints {
        perplexity: pplx_effort.uri(),
        exa: exa.uri(),
    };
    let ans = answer_cached(
        &cache,
        &effort_req,
        &order,
        None,
        PaidMode::Allowed,
        CachePolicy::Normal,
        &keys,
        &ep_effort,
    )
    .await
    .unwrap();
    let ans_cached = answer_cached(
        &cache,
        &effort_req,
        &order,
        None,
        PaidMode::Allowed,
        CachePolicy::Normal,
        &keys,
        &ep_effort,
    )
    .await
    .unwrap();
    assert_eq!(ans, ans_cached);
    assert_eq!(ans.method, "perplexity-agent");
    assert!(ans.answer.contains("[workspace.lints]"));
    assert_eq!(ans.sources.len(), 1);

    // 2. Perplexity custom profile reaches the request body.
    let profile_req = AnswerQuery {
        question: "How do Rust workspace lints work?".to_owned(),
        perplexity_target: PerplexityTarget::Profile("custom-research-1".to_owned()),
        timeout: Duration::from_secs(10),
    };
    let ep_profile = AnswerEndpoints {
        perplexity: pplx_profile.uri(),
        exa: exa.uri(),
    };
    let prof_ans = run_answer(
        &profile_req,
        &order,
        Some(AnswerProvider::Perplexity),
        PaidMode::Allowed,
        &keys,
        &ep_profile,
    )
    .await
    .unwrap();
    assert_eq!(prof_ans.method, "perplexity-agent");

    // 3. Missing PERPLEXITY_API_KEY skips Perplexity and falls back to Exa
    //    /answer, rendering both text and JSON with zero key leaks.
    let exa_only_keys = PaidKeys {
        exa: Some(EXA_SECRET.to_owned()),
        perplexity: None,
        firecrawl: None,
    };
    let exa_ans = run_answer(
        &effort_req,
        &order,
        None,
        PaidMode::Allowed,
        &exa_only_keys,
        &ep_effort,
    )
    .await
    .unwrap();
    assert_eq!(exa_ans.method, "exa-answer");
    assert!(
        exa_ans
            .notes
            .iter()
            .any(|n| n.contains("skipped perplexity"))
    );
    let output = AnswerOutput::from(exa_ans);
    let json_val: Value = serde_json::to_value(&output).unwrap();
    assert_eq!(json_val["method"], "exa-answer");
    assert!(output.present().blocks().len() >= 2);
    let key_digest = answer_cache_key(&effort_req, &order, PaidMode::Allowed, None)
        .unwrap()
        .digest()
        .to_owned();
    let alt_digest = answer_cache_key(
        &effort_req,
        &[AnswerProvider::Exa, AnswerProvider::Perplexity],
        PaidMode::Allowed,
        None,
    )
    .unwrap()
    .digest()
    .to_owned();
    assert_ne!(key_digest, alt_digest);
    let dump = format!("{json_val} {key_digest}");
    assert!(!dump.contains(EXA_SECRET));
    assert!(!dump.contains(PPLX_SECRET));

    pplx_effort.verify().await;
    pplx_profile.verify().await;
    exa.verify().await;
}
