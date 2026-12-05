//! Integration tests for `LKP-012`: `yolowhtml` single-parse extraction and
//! barrier fast failover, split TTFB timeout, fast 429 paid failover, raced
//! probe timeout, SPA JSON fallback, `llms-full.txt`, conditional 304
//! revalidation, daemon `quick_cache` hot tier, and per-origin host capability
//! cache.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use indoc::indoc;
use lookup_core::cache::{
    CachePolicy, MemoryHotCache, PaidMode, fetch_cached_with_client, open_cache,
};
use lookup_core::config::{Config, MemoryCacheConfig, PaidFetchProvider};
use lookup_core::daemon::{DaemonRequest, LookupRpcHandler};
use lookup_core::fetch::{
    FetchError, FetchOptions, FetchResult, HostCapabilityCache, fetch_free, fetch_free_with_client,
};
use lookup_core::http::build_fetch_client_with;
use lookup_core::paid_fetch::{PaidEndpoints, PaidFetchOptions, PaidKeys, fetch_with_paid};
use lookup_core::ssrf::HostPolicy;
use serde_json::json;
use tempfile::TempDir;
use unixd::tokio::AsyncRpcHandler as _;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn local_options() -> FetchOptions {
    FetchOptions {
        host_policy: HostPolicy::AllowPrivate,
        ..FetchOptions::default()
    }
}

fn exa_contents_body(url: &str, text: &str) -> serde_json::Value {
    json!({
        "requestId": "req-lkp012",
        "results": [{
            "id": url,
            "url": url,
            "title": "Paid Result",
            "text": text,
        }]
    })
}

#[tokio::test]
async fn barrier_detection_skips_probes_and_fails_over_to_paid() {
    let origin = MockServer::start().await;
    let exa = MockServer::start().await;
    let challenge_html = indoc! {"
        <!doctype html><html><head><title>Just a moment...</title></head><body>
        <div id='cf-browser-verification'>Verifying you are human. Enable JavaScript and cookies to continue.</div>
        </body></html>
    "};

    Mock::given(method("GET"))
        .and(path("/protected"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw(challenge_html.as_bytes().to_vec(), "text/html"),
        )
        .mount(&origin)
        .await;

    let target = format!("{}/protected", origin.uri());

    // Free-only mode surfaces FetchError::Barrier and sends zero `.md`/`llms`
    // probes.
    let err = fetch_free(&target, &local_options()).await.unwrap_err();
    assert!(
        matches!(err, FetchError::Barrier(_)),
        "expected Barrier error, got {err:?}"
    );
    let requests = origin.received_requests().await.unwrap();
    assert_eq!(requests.len(), 1, "barrier must skip follow-up probes");

    // With paid enabled, fails over straight to Exa without probing.
    let paid_text = "Full documentation article returned immediately by Exa after Cloudflare barrier detection skipped doomed probes.";
    Mock::given(method("POST"))
        .and(path("/contents"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(exa_contents_body(&target, paid_text)),
        )
        .mount(&exa)
        .await;

    let mut http = Config::default().http;
    http.allow_private_hosts = true;
    let client = build_fetch_client_with(&http).unwrap();
    let keys = PaidKeys {
        exa: Some("test-exa-key".to_owned()),
        ..PaidKeys::default()
    };
    let endpoints = PaidEndpoints {
        exa: exa.uri(),
        ..PaidEndpoints::default()
    };
    let paid_opts = PaidFetchOptions {
        order: &[PaidFetchProvider::Exa],
        only: None,
        paid: PaidMode::Allowed,
        keys: &keys,
        endpoints: &endpoints,
    };
    let hit = fetch_with_paid(&client, &target, &local_options(), &paid_opts)
        .await
        .unwrap();
    assert_eq!(hit.method, "exa-contents");
    assert_eq!(hit.body, paid_text);
    assert!(
        hit.notes.iter().any(|n| n.contains("barrier")),
        "expected barrier note, got {:?}",
        hit.notes
    );
}

#[tokio::test]
async fn tarpit_ttfb_timeout_and_fast_429_fail_over_without_stalling() {
    let origin = MockServer::start().await;
    let exa = MockServer::start().await;

    // Tarpit: delays headers 5 seconds while ttfb_timeout is 150ms.
    Mock::given(method("GET"))
        .and(path("/tarpit"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_delay(Duration::from_secs(5))
                .set_body_raw(b"too late".to_vec(), "text/plain"),
        )
        .mount(&origin)
        .await;

    // Long 429 Retry-After: 30s while retry_429_max_wait is 100ms.
    Mock::given(method("GET"))
        .and(path("/slow-429"))
        .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "30"))
        .mount(&origin)
        .await;

    let tarpit_url = format!("{}/tarpit", origin.uri());
    let slow_429_url = format!("{}/slow-429", origin.uri());
    let paid_text = "Fast-failover content delivered without burning the full 20-second deadline or sleeping 10 seconds on 429.";

    Mock::given(method("POST"))
        .and(path("/contents"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(exa_contents_body(&tarpit_url, paid_text)),
        )
        .mount(&exa)
        .await;

    let mut http = Config::default().http;
    http.allow_private_hosts = true;
    let client = build_fetch_client_with(&http).unwrap();
    let opts = FetchOptions {
        timeout: Duration::from_secs(20),
        ttfb_timeout: Duration::from_millis(150),
        retry_429_max_wait: Duration::from_millis(100),
        host_policy: HostPolicy::AllowPrivate,
        ..FetchOptions::default()
    };
    let keys = PaidKeys {
        exa: Some("test-exa-key".to_owned()),
        ..PaidKeys::default()
    };
    let endpoints = PaidEndpoints {
        exa: exa.uri(),
        ..PaidEndpoints::default()
    };
    let paid_opts = PaidFetchOptions {
        order: &[PaidFetchProvider::Exa],
        only: None,
        paid: PaidMode::Allowed,
        keys: &keys,
        endpoints: &endpoints,
    };

    let t0 = Instant::now();
    let tarpit_hit = fetch_with_paid(&client, &tarpit_url, &opts, &paid_opts)
        .await
        .unwrap();
    assert_eq!(tarpit_hit.method, "exa-contents");
    assert!(
        t0.elapsed() < Duration::from_secs(2),
        "tarpit failover took {:?}",
        t0.elapsed()
    );

    let t1 = Instant::now();
    let rate_hit = fetch_with_paid(&client, &slow_429_url, &opts, &paid_opts)
        .await
        .unwrap();
    assert_eq!(rate_hit.method, "exa-contents");
    assert!(
        t1.elapsed() < Duration::from_secs(2),
        "fast 429 failover took {:?}",
        t1.elapsed()
    );
}

#[tokio::test]
async fn slow_md_probe_respects_probe_timeout_and_uses_readability() {
    let origin = MockServer::start().await;
    let html = indoc! {"
        <!doctype html><html><head><title>Fast Article</title></head><body>
        <article><h1>Fast Fallback Guide</h1>
        <p>This article is already parsed in memory by yolowhtml so a stalled speculative .md probe must not stall the response.</p>
        <p>Bounded probe timeouts let us keep the fast readability path while still racing fast alternate markdown mirrors.</p>
        </article></body></html>
    "};

    Mock::given(method("GET"))
        .and(path("/guide"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(html.as_bytes().to_vec(), "text/html"),
        )
        .mount(&origin)
        .await;
    Mock::given(method("GET"))
        .and(path("/guide.md"))
        .respond_with(ResponseTemplate::new(404).set_delay(Duration::from_secs(4)))
        .mount(&origin)
        .await;

    let opts = FetchOptions {
        timeout: Duration::from_secs(20),
        probe_timeout: Duration::from_millis(120),
        host_policy: HostPolicy::AllowPrivate,
        ..FetchOptions::default()
    };
    let start = Instant::now();
    let result = fetch_free(&format!("{}/guide", origin.uri()), &opts)
        .await
        .unwrap();
    assert_eq!(result.method, "readability");
    assert!(result.body.contains("Fast Fallback Guide"));
    assert!(
        start.elapsed() < Duration::from_secs(2),
        "probe timeout exceeded: {:?}",
        start.elapsed()
    );
}

#[tokio::test]
async fn spa_next_data_and_llms_full_txt_extraction_work() {
    let origin = MockServer::start().await;

    // SPA shell with substantive prose inside __NEXT_DATA__.
    let spa_html = indoc! {r#"
        <!doctype html><html><head><title>Next App Docs</title></head><body>
        <div id="__next"></div>
        <script id="__NEXT_DATA__" type="application/json">{"props":{"pageProps":{"article":{"body":"Server hydration payloads frequently contain complete documentation text even when the initial HTML body contains only an empty mount root for client rendering."}}}}</script>
        </body></html>
    "#};
    Mock::given(method("GET"))
        .and(path("/spa-docs"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(spa_html.as_bytes().to_vec(), "text/html"),
        )
        .mount(&origin)
        .await;

    let spa_res = fetch_free(&format!("{}/spa-docs", origin.uri()), &local_options())
        .await
        .unwrap();
    assert_eq!(spa_res.method, "spa-json");
    assert!(spa_res.body.contains("Server hydration payloads"));

    // llms-full.txt beats llms.txt when both exist.
    let shell = "<!doctype html><html><body><div>Loading</div></body></html>";
    let full_body = indoc! {"
        # Complete Reference

        This llms-full.txt bundle includes the full documentation text for every endpoint and configuration option in one document.
    "};
    let short_body = indoc! {"
        # Index

        This shorter llms.txt summary should lose when llms-full.txt answers at the same directory level.
    "};
    Mock::given(method("GET"))
        .and(path("/ref/page"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(shell.as_bytes().to_vec(), "text/html"),
        )
        .mount(&origin)
        .await;
    Mock::given(method("GET"))
        .and(path("/ref/llms-full.txt"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(full_body.as_bytes().to_vec(), "text/plain"),
        )
        .mount(&origin)
        .await;
    Mock::given(method("GET"))
        .and(path("/ref/llms.txt"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(short_body.as_bytes().to_vec(), "text/plain"),
        )
        .mount(&origin)
        .await;

    let llms_res = fetch_free(&format!("{}/ref/page", origin.uri()), &local_options())
        .await
        .unwrap();
    assert_eq!(llms_res.method, "llms-txt");
    assert_eq!(llms_res.body, full_body);
}

#[tokio::test]
async fn conditional_304_revalidation_extends_cache_without_redownloading() {
    let origin = MockServer::start().await;
    let body = indoc! {"
        # Versioned Guide

        This markdown response carries an ETag validator so refresh requests revalidate with 304 Not Modified without downloading the body again.
    "};

    // Initial 200 with ETag.
    Mock::given(method("GET"))
        .and(path("/etag-doc"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("etag", r#""v1-abc""#)
                .set_body_raw(body.as_bytes().to_vec(), "text/markdown"),
        )
        .up_to_n_times(1)
        .mount(&origin)
        .await;

    // Subsequent conditional request with matching If-None-Match gets 304.
    Mock::given(method("GET"))
        .and(path("/etag-doc"))
        .and(header("if-none-match", r#""v1-abc""#))
        .respond_with(ResponseTemplate::new(304).insert_header("etag", r#""v1-abc""#))
        .mount(&origin)
        .await;

    let dir = TempDir::new().unwrap();
    let cache = open_cache(dir.path()).unwrap();
    let mut http = Config::default().http;
    http.allow_private_hosts = true;
    let client = build_fetch_client_with(&http).unwrap();
    let url = format!("{}/etag-doc", origin.uri());

    let first = fetch_cached_with_client(
        &client,
        &cache,
        &url,
        &local_options(),
        CachePolicy::Normal,
        PaidMode::Disabled,
    )
    .await
    .unwrap();
    assert_eq!(first.body, body);
    assert_eq!(first.etag.as_deref(), Some(r#""v1-abc""#));

    // Refresh sends If-None-Match, gets 304, returns original body intact.
    let revalidated = fetch_cached_with_client(
        &client,
        &cache,
        &url,
        &local_options(),
        CachePolicy::Refresh,
        PaidMode::Disabled,
    )
    .await
    .unwrap();
    assert_eq!(revalidated.body, body);
    assert_eq!(revalidated.method, "direct-markdown");
    assert_eq!(revalidated.notes, Vec::<String>::new());
}

#[tokio::test]
async fn host_capability_cache_and_daemon_memory_hot_tier_skip_repeat_work() {
    let origin = MockServer::start().await;
    let html_a = indoc! {"
        <!doctype html><html><head><title>Page A</title></head><body>
        <article><h1>Page A</h1><p>First article on a host without markdown mirrors so the negative capability cache records that .md probes 404.</p></article>
        </body></html>
    "};
    let html_b = indoc! {"
        <!doctype html><html><head><title>Page B</title></head><body>
        <article><h1>Page B</h1><p>Second article on the same origin skips the doomed .md probe completely thanks to the per-origin host capability cache.</p></article>
        </body></html>
    "};

    Mock::given(method("GET"))
        .and(path("/a"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(html_a.as_bytes().to_vec(), "text/html"),
        )
        .mount(&origin)
        .await;
    Mock::given(method("GET"))
        .and(path("/b"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(html_b.as_bytes().to_vec(), "text/html"),
        )
        .mount(&origin)
        .await;

    let mut http = Config::default().http;
    http.allow_private_hosts = true;
    let client = build_fetch_client_with(&http).unwrap();
    let host_cache = Arc::new(HostCapabilityCache::new(Duration::from_mins(5)));
    let opts = FetchOptions {
        host_policy: HostPolicy::AllowPrivate,
        host_cache: Some(Arc::clone(&host_cache)),
        ..FetchOptions::default()
    };

    // First page sends GET /a + GET /a.md (2 requests).
    let res_a = fetch_free_with_client(&client, &format!("{}/a", origin.uri()), &opts)
        .await
        .unwrap();
    assert_eq!(res_a.method, "readability");
    assert_eq!(origin.received_requests().await.unwrap().len(), 2);

    // Second page on the same origin skips /b.md completely (only 1 new
    // request!).
    let res_b = fetch_free_with_client(&client, &format!("{}/b", origin.uri()), &opts)
        .await
        .unwrap();
    assert_eq!(res_b.method, "readability");
    let total_reqs = origin.received_requests().await.unwrap();
    assert_eq!(total_reqs.len(), 3);
    assert!(
        !total_reqs.iter().any(|req| req.url.path() == "/b.md"),
        "expected /b.md probe to be skipped by host capability cache"
    );

    // MemoryHotCache enforces max_entries & max_bytes cleanly.
    let mem = MemoryHotCache::new(MemoryCacheConfig {
        max_bytes: 10_000,
        max_entries: 2,
    });
    let sample = |label: &str| FetchResult {
        url: format!("https://example.com/{label}"),
        final_url: format!("https://example.com/{label}"),
        content_type: "text/markdown".to_owned(),
        method: "direct-markdown".to_owned(),
        body: format!("body-{label}"),
        highlights: None,
        decisions: BTreeMap::new(),
        truncated: false,
        notes: Vec::new(),
        etag: None,
        last_modified: None,
        telemetry: None,
    };
    mem.insert("k1".to_owned(), sample("1"), Duration::from_mins(5));
    mem.insert("k2".to_owned(), sample("2"), Duration::from_mins(5));
    mem.insert("k3".to_owned(), sample("3"), Duration::from_mins(5));
    assert!(mem.len() <= 2, "expected <= 2 entries, got {}", mem.len());
    assert!(mem.get_fresh("k3").is_some());

    // Daemon serves subsequent hit directly from RAM even if disk cache is
    // cleared.
    let dir = TempDir::new().unwrap();
    let cache = open_cache(dir.path()).unwrap();
    let mut cfg = Config::default();
    cfg.http.allow_private_hosts = true;
    let handler = LookupRpcHandler::with_config(cache.clone(), client, &cfg);
    let req = DaemonRequest {
        url: format!("{}/a", origin.uri()),
        timeout_ms: 10_000,
        no_paid: true,
        refresh: false,
        provider: None,
        paid_order: Vec::new(),
    };
    let first_rpc = handler.handle(req.clone()).await.unwrap();
    assert!(first_rpc.body.contains("Page A"));
    let count_after_first = origin.received_requests().await.unwrap().len();
    cache.clear().unwrap();
    let hot_rpc = handler.handle(req).await.unwrap();
    assert_eq!(hot_rpc.body, first_rpc.body);
    assert_eq!(
        origin.received_requests().await.unwrap().len(),
        count_after_first,
        "hot RAM cache hit must not contact origin after disk cache clear"
    );
}
