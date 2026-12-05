//! Integration tests for `LKP-004`: paid fetch fallback steps (Exa `/contents`,
//! Perplexity Context, optional Firecrawl `/scrape`), `--no-paid`, missing
//! keys, `--provider`, and API-key redaction across outputs, errors, and cache
//! keys.

use ctl_core::document::Block;
use ctl_core::prelude::Present as _;
use indoc::indoc;
use lookup_cli::cache::{
    PaidMode, classify_failure, fetch_cache_key_for, fetch_cache_key_for_options,
    fetch_cache_key_with_highlights,
};
use lookup_cli::config::{HttpConfig, PaidFetchProvider, default_fetch_paid_order};
use lookup_cli::fetch::FetchOptions;
use lookup_cli::http::{HttpClient, build_fetch_client_with};
use lookup_cli::output::FetchOutput;
use lookup_cli::paid_fetch::{PaidEndpoints, PaidFetchOptions, PaidKeys, fetch_with_paid};
use lookup_cli::ssrf::HostPolicy;
use serde_json::json;
use url::Url;
use wiremock::matchers::{body_partial_json, header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const EXA_SECRET: &str = "exa-secret-fetch-test-111";
const PPLX_SECRET: &str = "pplx-secret-fetch-test-222";
const FC_SECRET: &str = "fc-secret-fetch-test-333";
const PARALLEL_SECRET: &str = "parallel-secret-fetch-test-444";

fn local_client() -> HttpClient {
    build_fetch_client_with(&HttpConfig {
        allow_private_hosts: true,
        ..HttpConfig::default()
    })
    .unwrap()
}

fn local_fetch_options() -> FetchOptions {
    FetchOptions {
        host_policy: HostPolicy::AllowPrivate,
        ..FetchOptions::default()
    }
}

#[tokio::test]
async fn paid_steps_do_not_run_when_free_step_succeeds_or_no_paid_is_set() {
    let origin = MockServer::start().await;
    let paid_server = MockServer::start().await;
    let good_md = indoc! {"
        # Free Markdown

        Complete technical content served anonymously without hitting any paid provider at all.
    "};

    Mock::given(method("GET"))
        .and(path("/free"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(good_md.as_bytes().to_vec(), "text/markdown"),
        )
        .mount(&origin)
        .await;
    Mock::given(method("GET"))
        .and(path("/paper.pdf"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(b"%PDF-1.7".to_vec(), "application/pdf"),
        )
        .mount(&origin)
        .await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&paid_server)
        .await;

    let free_client = local_client();
    let keys = PaidKeys {
        exa: Some(EXA_SECRET.to_owned()),
        perplexity: Some(PPLX_SECRET.to_owned()),
        firecrawl: Some(FC_SECRET.to_owned()),
        ..PaidKeys::default()
    };
    let endpoints = PaidEndpoints {
        exa: paid_server.uri(),
        perplexity: paid_server.uri(),
        firecrawl: paid_server.uri(),
        parallel: paid_server.uri(),
    };
    let order = [PaidFetchProvider::Exa, PaidFetchProvider::Perplexity];

    // 1. Free step passes -> zero paid requests.
    let opts = PaidFetchOptions {
        order: &order,
        only: None,
        paid: PaidMode::Allowed,
        keys: &keys,
        endpoints: &endpoints,
    };
    let res = fetch_with_paid(
        &free_client,
        &format!("{}/free", origin.uri()),
        &local_fetch_options(),
        &opts,
    )
    .await
    .unwrap();
    assert_eq!(res.method, "direct-markdown");

    // 2. Binary PDF with `--no-paid` -> fails naming content-type, zero paid
    //    requests.
    let no_paid_opts = PaidFetchOptions {
        order: &order,
        only: None,
        paid: PaidMode::Disabled,
        keys: &keys,
        endpoints: &endpoints,
    };
    let err = fetch_with_paid(
        &free_client,
        &format!("{}/paper.pdf", origin.uri()),
        &local_fetch_options(),
        &no_paid_opts,
    )
    .await
    .unwrap_err();
    insta::assert_snapshot!(
        "paid_fetch_pdf_no_paid_error",
        err.to_string().replace(&origin.uri(), "http://origin.test")
    );

    // 3. Binary PDF with missing keys -> fails naming skipped steps, zero paid
    //    requests.
    let empty_keys = PaidKeys::default();
    let no_key_opts = PaidFetchOptions {
        order: &order,
        only: None,
        paid: PaidMode::Allowed,
        keys: &empty_keys,
        endpoints: &endpoints,
    };
    let no_key_err = fetch_with_paid(
        &free_client,
        &format!("{}/paper.pdf", origin.uri()),
        &local_fetch_options(),
        &no_key_opts,
    )
    .await
    .unwrap_err();
    insta::assert_snapshot!(
        "paid_fetch_pdf_missing_keys_error",
        no_key_err
            .to_string()
            .replace(&origin.uri(), "http://origin.test")
    );

    paid_server.verify().await;
}

async fn assert_single_request_omits(server: &MockServer, fields: &[&str]) {
    let reqs = server.received_requests().await.unwrap();
    assert_eq!(reqs.len(), 1, "expected one recorded provider request");
    let body: serde_json::Value = serde_json::from_slice(&reqs[0].body).unwrap();
    for field in fields {
        assert!(body.get(*field).is_none(), "unexpected {field}: {body}");
    }
}

async fn assert_paid_fetch_wire_omits_defaults(
    exa: &MockServer,
    pplx: &MockServer,
    firecrawl: &MockServer,
) {
    assert_single_request_omits(exa, &["livecrawlTimeout", "subpages"]).await;
    assert_single_request_omits(
        pplx,
        &["formats", "max_age_seconds", "cache_only", "timeout_ms"],
    )
    .await;
    assert_single_request_omits(
        firecrawl,
        &[
            "onlyMainContent",
            "timeout",
            "mobile",
            "removeBase64Images",
            "blockAds",
            "skipTlsVerification",
            "fastMode",
            "zeroDataRetention",
            "storeInCache",
            "parsers",
            "formats",
        ],
    )
    .await;
}

async fn mount_paid_fallback_servers() -> (MockServer, MockServer, MockServer, MockServer) {
    let origin = MockServer::start().await;
    let exa_server = MockServer::start().await;
    let pplx_server = MockServer::start().await;
    let fc_server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/blocked"))
        .respond_with(ResponseTemplate::new(403))
        .mount(&origin)
        .await;

    // Exa fails with 401; Perplexity Context succeeds.
    Mock::given(method("POST"))
        .and(path("/contents"))
        .and(header("x-api-key", EXA_SECRET))
        .respond_with(ResponseTemplate::new(401).set_body_raw(
            r#"{"requestId":"r1","error":"Invalid API key","tag":"INVALID_API_KEY"}"#,
            "application/json",
        ))
        .mount(&exa_server)
        .await;

    Mock::given(method("POST"))
        .and(path("/v1/context"))
        .and(header("authorization", format!("Bearer {PPLX_SECRET}")))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw(include_str!("fixtures/context.json"), "application/json"),
        )
        .mount(&pplx_server)
        .await;

    Mock::given(method("POST"))
        .and(path("/scrape"))
        .and(header("authorization", format!("Bearer {FC_SECRET}")))
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            include_str!("fixtures/firecrawl-scrape.json"),
            "application/json",
        ))
        .mount(&fc_server)
        .await;

    (origin, exa_server, pplx_server, fc_server)
}

#[tokio::test]
async fn falls_through_from_exa_to_perplexity_context_and_supports_optional_firecrawl() {
    let (origin, exa_server, pplx_server, fc_server) = mount_paid_fallback_servers().await;

    let free_client = local_client();
    let keys = PaidKeys {
        exa: Some(EXA_SECRET.to_owned()),
        perplexity: Some(PPLX_SECRET.to_owned()),
        firecrawl: Some(FC_SECRET.to_owned()),
        ..PaidKeys::default()
    };
    let endpoints = PaidEndpoints {
        exa: exa_server.uri(),
        perplexity: pplx_server.uri(),
        firecrawl: fc_server.uri(),
        ..PaidEndpoints::default()
    };
    let order = [PaidFetchProvider::Exa, PaidFetchProvider::Perplexity];

    // 1. Default walk: origin 403 -> Exa 401 -> Perplexity Context succeeds.
    let opts = PaidFetchOptions {
        order: &order,
        only: None,
        paid: PaidMode::Allowed,
        keys: &keys,
        endpoints: &endpoints,
    };
    let result = fetch_with_paid(
        &free_client,
        &format!("{}/blocked", origin.uri()),
        &local_fetch_options(),
        &opts,
    )
    .await
    .unwrap();
    assert_eq!(result.method, "perplexity-context");
    insta::assert_snapshot!("paid_fetch_perplexity_fallback_body", result.body);
    let fallback_notes: Vec<String> = result
        .notes
        .iter()
        .map(|n| {
            redact_http_date(
                &n.replace(&origin.uri(), "http://origin.test")
                    .replace(&exa_server.uri(), "http://exa.test"),
            )
        })
        .collect();
    insta::assert_json_snapshot!("paid_fetch_perplexity_fallback_notes", fallback_notes);

    // 2. Explicit `--provider firecrawl` bypasses free steps and runs Firecrawl
    //    directly.
    let fc_opts = PaidFetchOptions {
        order: &order,
        only: Some(PaidFetchProvider::Firecrawl),
        paid: PaidMode::Allowed,
        keys: &keys,
        endpoints: &endpoints,
    };
    let fc_result = fetch_with_paid(
        &free_client,
        &format!("{}/blocked", origin.uri()),
        &local_fetch_options(),
        &fc_opts,
    )
    .await
    .unwrap();
    assert_eq!(fc_result.method, "firecrawl-scrape");
    insta::assert_snapshot!("paid_fetch_firecrawl_body", fc_result.body);
    assert_paid_fetch_wire_omits_defaults(&exa_server, &pplx_server, &fc_server).await;

    // 3. Key redaction: zero secrets in results, notes, debug output, or cache
    //    keys.
    let cache_key = fetch_cache_key_for(
        &Url::parse("https://example.com/blocked").unwrap(),
        PaidMode::Allowed,
        Some(PaidFetchProvider::Firecrawl),
    )
    .unwrap();
    let combined = format!("{keys:?} {result:?} {fc_result:?} {}", cache_key.digest());
    for secret in [EXA_SECRET, PPLX_SECRET, FC_SECRET] {
        assert!(!combined.contains(secret), "secret leaked: {secret}");
    }
}

#[tokio::test]
async fn paid_fetch_preserves_transient_error_for_stale_fallback() {
    let origin = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/flaky"))
        .respond_with(ResponseTemplate::new(503))
        .mount(&origin)
        .await;

    let free_client = local_client();
    let order = default_fetch_paid_order();
    let keys = PaidKeys::default();
    let endpoints = PaidEndpoints {
        exa: origin.uri(),
        perplexity: origin.uri(),
        firecrawl: origin.uri(),
        parallel: origin.uri(),
    };
    let paid_opts = PaidFetchOptions {
        order: &order,
        only: None,
        paid: PaidMode::Allowed,
        keys: &keys,
        endpoints: &endpoints,
    };
    let error = fetch_with_paid(
        &free_client,
        &format!("{}/flaky", origin.uri()),
        &local_fetch_options(),
        &paid_opts,
    )
    .await
    .unwrap_err();
    assert!(
        classify_failure(&error).is_some(),
        "expected transient free error to remain stale-eligible, got: {error}"
    );
}

#[tokio::test]
async fn perplexity_context_highlights_returns_passages_and_full_markdown() {
    let pplx = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/context"))
        .and(header("authorization", format!("Bearer {PPLX_SECRET}")))
        .and(body_partial_json(json!({
            "formats": ["markdown", "highlights"],
            "highlights": {
                "query": "key technical details",
                "max_tokens_per_url": 256
            }
        })))
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            include_str!("fixtures/context-highlights.json"),
            "application/json",
        ))
        .expect(1)
        .mount(&pplx)
        .await;

    let order = default_fetch_paid_order();
    let keys = PaidKeys {
        perplexity: Some(PPLX_SECRET.to_owned()),
        ..PaidKeys::default()
    };
    let endpoints = PaidEndpoints {
        exa: pplx.uri(),
        perplexity: pplx.uri(),
        firecrawl: pplx.uri(),
        parallel: pplx.uri(),
    };
    let paid_opts = PaidFetchOptions {
        order: &order,
        only: Some(PaidFetchProvider::Perplexity),
        paid: PaidMode::Allowed,
        keys: &keys,
        endpoints: &endpoints,
    };
    let fetch_opts = FetchOptions {
        highlights_query: Some("key technical details".to_owned()),
        highlights_max_tokens: Some(256),
        ..local_fetch_options()
    };
    let result = fetch_with_paid(
        &local_client(),
        "https://example.com/blocked",
        &fetch_opts,
        &paid_opts,
    )
    .await
    .unwrap();
    assert_eq!(result.method, "perplexity-context");
    insta::assert_snapshot!("paid_fetch_perplexity_highlights_body", result.body);
    assert_eq!(
        result.highlights.as_deref(),
        Some("Perplexity Context returns query-focused passages alongside full Markdown.")
    );

    let output = FetchOutput::from(result);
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
    insta::assert_snapshot!("paid_fetch_perplexity_highlights_rendered", rendered);

    let url = Url::parse("https://example.com/blocked").unwrap();
    let only = Some(PaidFetchProvider::Perplexity);
    let plain_key = fetch_cache_key_for(&url, PaidMode::Allowed, only).unwrap();
    let same_key =
        fetch_cache_key_with_highlights(&url, PaidMode::Allowed, only, &order, None, None).unwrap();
    let hl_key = fetch_cache_key_with_highlights(
        &url,
        PaidMode::Allowed,
        only,
        &order,
        Some("key technical details"),
        Some(256),
    )
    .unwrap();
    assert_eq!(plain_key.digest(), same_key.digest());
    assert_ne!(plain_key.digest(), hl_key.digest());
    pplx.verify().await;
}

#[tokio::test]
async fn highlights_query_routes_to_perplexity_and_notes_when_paid_disabled() {
    let origin = MockServer::start().await;
    let pplx = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/page"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(
                b"Plain page body text served directly without hitting any paid provider at all."
                    .to_vec(),
                "text/markdown",
            ),
        )
        .mount(&origin)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/context"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            include_str!("fixtures/context-highlights.json"),
            "application/json",
        ))
        .expect(1)
        .mount(&pplx)
        .await;

    let order = default_fetch_paid_order();
    let keys = PaidKeys {
        perplexity: Some("pplx-key-hl".to_owned()),
        ..PaidKeys::default()
    };
    let endpoints = PaidEndpoints {
        perplexity: pplx.uri(),
        ..PaidEndpoints::default()
    };
    let fetch_opts = FetchOptions {
        highlights_query: Some("key technical details".to_owned()),
        highlights_max_tokens: Some(256),
        ..local_fetch_options()
    };
    let target = format!("{}/page", origin.uri());

    let paid_opts = PaidFetchOptions {
        order: &order,
        only: None,
        paid: PaidMode::Allowed,
        keys: &keys,
        endpoints: &endpoints,
    };
    let via_pplx = fetch_with_paid(&local_client(), &target, &fetch_opts, &paid_opts)
        .await
        .unwrap();
    assert_eq!(via_pplx.method, "perplexity-context");
    assert!(via_pplx.highlights.is_some());

    let no_paid_opts = PaidFetchOptions {
        paid: PaidMode::Disabled,
        ..paid_opts
    };
    let free_only = fetch_with_paid(&local_client(), &target, &fetch_opts, &no_paid_opts)
        .await
        .unwrap();
    assert_eq!(free_only.method, "direct-markdown");
    assert!(free_only.highlights.is_none());
    assert!(
        free_only
            .notes
            .iter()
            .any(|note| note.contains("highlights unavailable: served by direct-markdown"))
    );
    pplx.verify().await;
}

#[tokio::test]
async fn highlights_prewalk_failure_is_noted_and_not_retried() {
    let origin = MockServer::start().await;
    let pplx = MockServer::start().await;
    let firecrawl = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/down"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&origin)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/context"))
        .respond_with(ResponseTemplate::new(502))
        .expect(1)
        .mount(&pplx)
        .await;
    Mock::given(method("POST"))
        .and(path("/scrape"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            include_str!("fixtures/firecrawl-scrape.json"),
            "application/json",
        ))
        .expect(1)
        .mount(&firecrawl)
        .await;

    let order = [PaidFetchProvider::Perplexity, PaidFetchProvider::Firecrawl];
    let keys = PaidKeys {
        perplexity: Some(PPLX_SECRET.to_owned()),
        firecrawl: Some(FC_SECRET.to_owned()),
        ..PaidKeys::default()
    };
    let endpoints = PaidEndpoints {
        perplexity: pplx.uri(),
        firecrawl: firecrawl.uri(),
        ..PaidEndpoints::default()
    };
    let fetch_opts = FetchOptions {
        highlights_query: Some("key technical details".to_owned()),
        ..local_fetch_options()
    };
    let paid_opts = PaidFetchOptions {
        order: &order,
        only: None,
        paid: PaidMode::Allowed,
        keys: &keys,
        endpoints: &endpoints,
    };

    let result = fetch_with_paid(
        &local_client(),
        &format!("{}/down", origin.uri()),
        &fetch_opts,
        &paid_opts,
    )
    .await
    .unwrap();
    assert_eq!(result.method, "firecrawl-scrape");
    assert!(result.highlights.is_none());
    let prewalk_notes: Vec<String> = result
        .notes
        .iter()
        .map(|n| {
            n.replace(&origin.uri(), "http://origin.test")
                .replace(&pplx.uri(), "http://perplexity.test")
        })
        .collect();
    insta::assert_json_snapshot!("paid_fetch_highlights_prewalk_notes", prewalk_notes);
    pplx.verify().await;
    firecrawl.verify().await;
}

#[tokio::test]
async fn parallel_extract_preserves_forum_comments_highlights_and_fetch_policy() {
    let parallel = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/extract"))
        .and(header("x-api-key", PARALLEL_SECRET))
        .and(body_partial_json(json!({
            "urls": ["https://forum.acme.test/item?id=42000001"],
            "objective": "Summarize workspace lint feedback",
            "advanced_settings": {
                "full_content": true,
                "fetch_policy": {
                    "max_age_seconds": 900
                }
            }
        })))
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            include_str!("fixtures/parallel-extract.json"),
            "application/json",
        ))
        .expect(1)
        .mount(&parallel)
        .await;

    let order = default_fetch_paid_order();
    let keys = PaidKeys {
        parallel: Some(PARALLEL_SECRET.to_owned()),
        ..PaidKeys::default()
    };
    let endpoints = PaidEndpoints {
        parallel: parallel.uri(),
        ..PaidEndpoints::default()
    };
    let fetch_opts = FetchOptions {
        highlights_query: Some("Summarize workspace lint feedback".to_owned()),
        parallel_max_age_seconds: Some(900),
        ..local_fetch_options()
    };
    let paid_opts = PaidFetchOptions {
        order: &order,
        only: Some(PaidFetchProvider::Parallel),
        paid: PaidMode::Allowed,
        keys: &keys,
        endpoints: &endpoints,
    };
    let result = fetch_with_paid(
        &local_client(),
        "https://forum.acme.test/item?id=42000001",
        &fetch_opts,
        &paid_opts,
    )
    .await
    .unwrap();
    assert_eq!(result.method, "parallel-extract");
    insta::assert_snapshot!("paid_fetch_parallel_extract_body", result.body);
    insta::assert_snapshot!(
        "paid_fetch_parallel_extract_highlights",
        result.highlights.as_deref().unwrap()
    );
    let dump = format!("{keys:?} {result:?}");
    assert!(!dump.contains(PARALLEL_SECRET));
    parallel.verify().await;
}

#[test]
fn parallel_max_age_isolates_fetch_cache_key_when_parallel_participates() {
    let url = Url::parse("https://forum.acme.test/item?id=42000001").unwrap();
    let default_order = default_fetch_paid_order();
    let order_with_parallel = vec![PaidFetchProvider::Exa, PaidFetchProvider::Parallel];
    let opts_none = local_fetch_options();
    let opts_600 = FetchOptions {
        parallel_max_age_seconds: Some(600),
        ..local_fetch_options()
    };
    let opts_900 = FetchOptions {
        parallel_max_age_seconds: Some(900),
        ..local_fetch_options()
    };

    let only_none = fetch_cache_key_for_options(
        &url,
        PaidMode::Allowed,
        Some(PaidFetchProvider::Parallel),
        &default_order,
        &opts_none,
    )
    .unwrap();
    let only_600 = fetch_cache_key_for_options(
        &url,
        PaidMode::Allowed,
        Some(PaidFetchProvider::Parallel),
        &default_order,
        &opts_600,
    )
    .unwrap();
    let only_900 = fetch_cache_key_for_options(
        &url,
        PaidMode::Allowed,
        Some(PaidFetchProvider::Parallel),
        &default_order,
        &opts_900,
    )
    .unwrap();
    assert_ne!(only_none.digest(), only_600.digest());
    assert_ne!(only_600.digest(), only_900.digest());

    let ordered_none = fetch_cache_key_for_options(
        &url,
        PaidMode::Allowed,
        None,
        &order_with_parallel,
        &opts_none,
    )
    .unwrap();
    let ordered_900 = fetch_cache_key_for_options(
        &url,
        PaidMode::Allowed,
        None,
        &order_with_parallel,
        &opts_900,
    )
    .unwrap();
    assert_ne!(ordered_none.digest(), ordered_900.digest());

    let exa_none = fetch_cache_key_for_options(
        &url,
        PaidMode::Allowed,
        Some(PaidFetchProvider::Exa),
        &order_with_parallel,
        &opts_none,
    )
    .unwrap();
    let exa_900 = fetch_cache_key_for_options(
        &url,
        PaidMode::Allowed,
        Some(PaidFetchProvider::Exa),
        &order_with_parallel,
        &opts_900,
    )
    .unwrap();
    assert_eq!(exa_none.digest(), exa_900.digest());

    let free_none = fetch_cache_key_for_options(
        &url,
        PaidMode::Disabled,
        Some(PaidFetchProvider::Parallel),
        &order_with_parallel,
        &opts_none,
    )
    .unwrap();
    let free_900 = fetch_cache_key_for_options(
        &url,
        PaidMode::Disabled,
        Some(PaidFetchProvider::Parallel),
        &order_with_parallel,
        &opts_900,
    )
    .unwrap();
    assert_eq!(free_none.digest(), free_900.digest());
}

fn redact_http_date(text: &str) -> String {
    const PREFIX: &str = r#""date": ""#;
    let Some((before, after_prefix)) = text.split_once(PREFIX) else {
        return text.to_owned();
    };
    let Some((_, after_quote)) = after_prefix.split_once('"') else {
        return text.to_owned();
    };
    format!(r#"{before}{PREFIX}<HTTP_DATE>"{after_quote}"#)
}
