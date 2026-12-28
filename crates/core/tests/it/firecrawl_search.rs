//! Synthetic `.test` integration tests for Firecrawl v2 search, 0-credit
//! Alexandria tool catalogue discovery, vertical `/search/gov` and
//! `/search/research/papers`, strict no-key-only keyless fallback, and bounded
//! `/batch/scrape` and `/extract` polling.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use indoc::indoc;
use insta::assert_snapshot;
use lookup_core::cache::PaidMode;
use lookup_core::client::{FetchCallOptions, LookupClient, SearchCallOptions};
use lookup_core::config::{
    Config, FirecrawlConfig, FirecrawlSearchLane, HttpConfig, PaidFetchProvider, SearchProvider,
    parse_config,
};
use lookup_core::firecrawl_batch::{
    FirecrawlBatchError, FirecrawlBatchScrapeRequest, FirecrawlExtractRequest,
};
use lookup_core::firecrawl_search::{
    FirecrawlSearchCategory, FirecrawlSearchOptions, FirecrawlSearchSource, KEYLESS_FALLBACK_NOTE,
};
use lookup_core::paid_fetch::{PaidEndpoints, PaidKeys};
use lookup_core::search::{SearchEndpoints, SearchError};
use rstest::rstest;
use serde_json::json;
use wiremock::matchers::{body_string_contains, header, header_exists, method, path, query_param};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

#[tokio::test]
async fn firecrawl_search_and_alexandria_discovery_decode_hits_and_tools() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/search"))
        .and(header("authorization", "Bearer fc_secret_search_key"))
        .and(body_string_contains(r#""type":"alexandria""#))
        .and(body_string_contains(r#""domainTools":true"#))
        .and(body_string_contains(r#""lane":"ultra""#))
        .and(body_string_contains(r#""developer""#))
        .and(body_string_contains(r#""from":"2026-01-01""#))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "success": true,
            "creditsUsed": 2,
            "data": {
                "web": [
                    {
                        "title": "Async Guide",
                        "url": "https://docs.example.test/async",
                        "description": "Structured concurrency overview."
                    }
                ],
                "tools": [
                    {
                        "id": "tool-docs-01",
                        "provider": "docs-provider",
                        "capability": "search_docs",
                        "name": "Docs Search",
                        "description": "Query indexed reference pages",
                        "creditsCost": 0,
                        "perRecord": false,
                        "matchedBy": ["semantic", "domain"],
                        "matchedUrls": ["https://docs.example.test/async"]
                    }
                ]
            }
        })))
        .expect(1)
        .mount(&server)
        .await;

    let endpoints = SearchEndpoints {
        firecrawl: server.uri(),
        ..SearchEndpoints::default()
    };
    let client = LookupClient::builder()
        .config(Config::default())
        .keys(PaidKeys {
            firecrawl: Some("fc_secret_search_key".to_owned()),
            ..PaidKeys::default()
        })
        .search_endpoints(endpoints)
        .without_cache()
        .build()
        .unwrap();

    let mut fc = FirecrawlSearchOptions::default()
        .with_sources([
            FirecrawlSearchSource::Web,
            FirecrawlSearchSource::Alexandria,
        ])
        .with_categories([FirecrawlSearchCategory::Developer])
        .with_explicit_lane(FirecrawlSearchLane::Ultra);
    fc.domain_tools = true;
    let result = client
        .search(
            SearchCallOptions::new("rust structured concurrency")
                .with_provider(SearchProvider::Firecrawl)
                .with_include_domains(vec!["docs.example.test".to_owned()])
                .with_since("2026-01-01".to_owned())
                .with_firecrawl(|_| fc),
        )
        .await
        .unwrap();

    assert_eq!(result.method, "firecrawl-ultra");
    assert_eq!(result.results.len(), 1);
    assert_eq!(result.results[0].url, "https://docs.example.test/async");
    assert_eq!(result.tools.len(), 1);
    assert_eq!(result.tools[0].provider, "docs-provider");
    assert_eq!(result.tools[0].capability, "search_docs");
    assert_eq!(result.tools[0].matched_by, vec!["semantic", "domain"]);
    assert_eq!(result.notes, Vec::<String>::new());
}

#[tokio::test]
async fn firecrawl_gov_and_papers_route_to_vertical_endpoints() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/search/gov"))
        .and(body_string_contains(r#""jurisdiction":"us-ca""#))
        .and(body_string_contains(r#""court":"ca9""#))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "success": true,
            "data": {
                "gov": [
                    {
                        "position": 1,
                        "title": "Sample Regulatory Filing",
                        "url": "https://gov.example.test/filing/42",
                        "description": "Administrative record summary.",
                        "jurisdiction": "us-ca",
                        "court": "ca9"
                    }
                ]
            }
        })))
        .expect(1)
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path("/search/research/papers"))
        .and(query_param("authors", "Ada Lovelace"))
        .and(query_param("categories", "cs.PL"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "success": true,
            "results": [
                {
                    "paperId": "paper-001",
                    "primaryId": "2601.00001",
                    "title": "Deterministic Type Inference",
                    "abstract": "Fast inference algorithms for modern compilers.",
                    "authors": ["Ada Lovelace"],
                    "createdDate": "2026-01-15",
                    "score": 0.98,
                    "ids": {
                        "url": ["https://papers.example.test/2601.00001"]
                    }
                }
            ]
        })))
        .expect(1)
        .mount(&server)
        .await;

    let endpoints = SearchEndpoints {
        firecrawl: server.uri(),
        ..SearchEndpoints::default()
    };
    let client = LookupClient::builder()
        .config(Config::default())
        .keys(PaidKeys {
            firecrawl: Some("fc_vertical_key".to_owned()),
            ..PaidKeys::default()
        })
        .search_endpoints(endpoints)
        .without_cache()
        .build()
        .unwrap();

    let gov = client
        .search(
            SearchCallOptions::new("administrative procedure")
                .with_provider(SearchProvider::Firecrawl)
                .with_firecrawl(|fc| fc.with_gov_jurisdiction("us-ca").with_gov_court("ca9")),
        )
        .await
        .unwrap();
    assert_eq!(gov.method, "firecrawl-gov");
    assert_eq!(gov.results[0].url, "https://gov.example.test/filing/42");
    assert_snapshot!(
        gov.results[0].snippet,
        @"Administrative record summary. | jurisdiction=us-ca, court=ca9"
    );

    let papers = client
        .search(
            SearchCallOptions::new("type inference")
                .with_provider(SearchProvider::Firecrawl)
                .with_firecrawl(|fc| {
                    fc.with_paper_authors(["Ada Lovelace".to_owned()])
                        .with_paper_categories(["cs.PL".to_owned()])
                }),
        )
        .await
        .unwrap();
    assert_eq!(papers.method, "firecrawl-papers");
    assert_eq!(
        papers.results[0].url,
        "https://papers.example.test/2601.00001"
    );
    assert_eq!(
        papers.results[0].published_date.as_deref(),
        Some("2026-01-15")
    );
}

fn firecrawl_client_for(uri: &str, config: Config, key: Option<&str>) -> LookupClient {
    LookupClient::builder()
        .config(config)
        .keys(PaidKeys {
            firecrawl: key.map(ToOwned::to_owned),
            ..PaidKeys::default()
        })
        .search_endpoints(SearchEndpoints {
            firecrawl: uri.to_owned(),
            ..SearchEndpoints::default()
        })
        .paid_endpoints(PaidEndpoints {
            firecrawl: uri.to_owned(),
            ..PaidEndpoints::default()
        })
        .without_cache()
        .build()
        .unwrap()
}

#[tokio::test]
async fn firecrawl_keyless_fallback_runs_only_without_key_and_never_downgrades() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/search"))
        .and(header("authorization", "Bearer fc_configured_secret"))
        .respond_with(ResponseTemplate::new(401).set_body_json(json!({
            "error": "invalid api key fc_configured_secret"
        })))
        .expect(1)
        .mount(&server)
        .await;

    Mock::given(method("POST"))
        .and(path("/search"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "success": true,
            "data": {
                "web": [{
                    "title": "Keyless Result",
                    "url": "https://public.example.test/keyless",
                    "description": "Returned via keyless fallback."
                }]
            }
        })))
        .expect(1)
        .mount(&server)
        .await;

    let keyless_md = indoc! {"
        # Keyless Scrape

        Substantive body returned via Firecrawl keyless fallback when no API key is configured.
    "};
    Mock::given(method("POST"))
        .and(path("/scrape"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "success": true,
            "data": { "markdown": keyless_md }
        })))
        .expect(1)
        .mount(&server)
        .await;

    let keyed_client = firecrawl_client_for(
        &server.uri(),
        Config::default(),
        Some("fc_configured_secret"),
    );
    let err = keyed_client
        .search(SearchCallOptions::new("keyed failure").with_provider(SearchProvider::Firecrawl))
        .await
        .unwrap_err();
    assert!(!err.to_string().contains("fc_configured_secret"));

    let disabled_client = firecrawl_client_for(
        &server.uri(),
        Config::default().with_firecrawl(FirecrawlConfig::without_keyless_fallback),
        None,
    );
    let disabled_err = disabled_client
        .search(SearchCallOptions::new("no keyless").with_provider(SearchProvider::Firecrawl))
        .await
        .unwrap_err();
    assert!(matches!(disabled_err, SearchError::Failed(_)));

    let keyless_client = firecrawl_client_for(
        &server.uri(),
        Config::default().with_http(HttpConfig::with_allow_private_hosts),
        None,
    );
    let search_res = keyless_client
        .search(SearchCallOptions::new("keyless ok").with_provider(SearchProvider::Firecrawl))
        .await
        .unwrap();
    assert_eq!(
        search_res.results[0].url,
        "https://public.example.test/keyless"
    );
    assert!(search_res.notes.iter().any(|n| n == KEYLESS_FALLBACK_NOTE));

    let scrape_res = keyless_client
        .fetch(
            "https://public.example.test/doc",
            FetchCallOptions::default().with_provider(PaidFetchProvider::Firecrawl),
        )
        .await
        .unwrap();
    assert_eq!(scrape_res.method, "firecrawl-scrape");
    assert!(scrape_res.notes.iter().any(|n| n == KEYLESS_FALLBACK_NOTE));
}

struct BatchPollResponder {
    step: AtomicUsize,
}

impl Respond for BatchPollResponder {
    fn respond(&self, _request: &Request) -> ResponseTemplate {
        if self.step.fetch_add(1, Ordering::SeqCst) == 0 {
            ResponseTemplate::new(200).set_body_json(json!({
                "status": "scraping",
                "total": 2,
                "completed": 1,
                "data": []
            }))
        } else {
            let page_one = indoc! {"
                # Page One

                Content one.
            "};
            let page_two = indoc! {"
                # Page Two

                Content two.
            "};
            ResponseTemplate::new(200).set_body_json(json!({
                "status": "completed",
                "total": 2,
                "completed": 2,
                "creditsUsed": 2,
                "data": [
                    {
                        "markdown": page_one,
                        "metadata": {
                            "sourceURL": "https://batch.example.test/one",
                            "statusCode": 200
                        }
                    },
                    {
                        "markdown": page_two,
                        "metadata": {
                            "sourceURL": "https://batch.example.test/two",
                            "statusCode": 200
                        }
                    }
                ]
            }))
        }
    }
}

#[tokio::test]
async fn firecrawl_batch_scrape_and_extract_poll_to_completion_and_enforce_guards() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/batch/scrape"))
        .and(header("authorization", "Bearer fc_batch_key"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "success": true,
            "id": "batch-job-1"
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/batch/scrape/batch-job-1"))
        .and(header_exists("authorization"))
        .respond_with(BatchPollResponder {
            step: AtomicUsize::new(0),
        })
        .expect(2)
        .mount(&server)
        .await;

    Mock::given(method("POST"))
        .and(path("/extract"))
        .and(header("authorization", "Bearer fc_batch_key"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "success": true,
            "id": "extract-job-1"
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/extract/extract-job-1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "success": true,
            "status": "completed",
            "tokensUsed": 120,
            "data": {
                "product": "lookup",
                "license": "MIT"
            }
        })))
        .expect(1)
        .mount(&server)
        .await;

    let cfg = Config::default().with_firecrawl(|_| {
        FirecrawlConfig::default()
            .with_batch_poll_interval(Duration::from_millis(10))
            .with_batch_timeout(Duration::from_secs(2))
    });
    let client = LookupClient::builder()
        .config(cfg)
        .keys(PaidKeys {
            firecrawl: Some("fc_batch_key".to_owned()),
            ..PaidKeys::default()
        })
        .paid_endpoints(PaidEndpoints {
            firecrawl: server.uri(),
            ..PaidEndpoints::default()
        })
        .without_cache()
        .build()
        .unwrap();

    let no_paid_err = client
        .firecrawl_batch_scrape(
            FirecrawlBatchScrapeRequest::new(vec!["https://batch.example.test/one".to_owned()]),
            PaidMode::Disabled,
        )
        .await
        .unwrap_err();
    assert!(matches!(no_paid_err, FirecrawlBatchError::Client(_)));

    let batch = client
        .firecrawl_batch_scrape(
            FirecrawlBatchScrapeRequest::new(vec![
                "https://batch.example.test/one".to_owned(),
                "https://batch.example.test/two".to_owned(),
            ]),
            PaidMode::Allowed,
        )
        .await
        .unwrap();
    assert_eq!(batch.job_id, "batch-job-1");
    assert_eq!(batch.pages.len(), 2);
    assert_eq!(batch.credits_used, Some(2));

    let extracted = client
        .firecrawl_extract(
            FirecrawlExtractRequest::new(vec!["https://batch.example.test/one".to_owned()])
                .with_prompt("Extract product and license"),
            PaidMode::Allowed,
        )
        .await
        .unwrap();
    assert_eq!(extracted.job_id, "extract-job-1");
    assert_eq!(extracted.tokens_used, Some(120));
    assert_eq!(
        extracted.extracted,
        BTreeMap::from([
            ("license".to_owned(), json!("MIT")),
            ("product".to_owned(), json!("lookup")),
        ])
    );
}

#[rstest]
#[case::zero_poll_interval(indoc! {r#"
    [firecrawl]
    batch_poll_interval = "0s"
"#})]
#[case::zero_batch_timeout(indoc! {r#"
    [firecrawl]
    batch_timeout = "0s"
"#})]
#[case::poll_exceeds_timeout(indoc! {r#"
    [firecrawl]
    batch_poll_interval = "10s"
    batch_timeout = "5s"
"#})]
#[case::unknown_lane(indoc! {r#"
    [firecrawl]
    lane = "hyper"
"#})]
fn firecrawl_config_rejects_invalid_settings(#[case] raw: &str) {
    assert!(parse_config(raw).is_err(), "expected invalid config: {raw}");
}

#[tokio::test]
async fn non_firecrawl_provider_rejects_firecrawl_specific_flags() {
    let client = LookupClient::builder()
        .config(Config::default())
        .keys(PaidKeys {
            exa: Some("exa_key".to_owned()),
            ..PaidKeys::default()
        })
        .without_cache()
        .build()
        .unwrap();

    let err = client
        .search(
            SearchCallOptions::new("flag rejection")
                .with_provider(SearchProvider::Exa)
                .with_firecrawl(|fc| fc.with_sources([FirecrawlSearchSource::Alexandria])),
        )
        .await
        .unwrap_err();
    assert_snapshot!(
        err.to_string(),
        @"provider `exa` does not support `--source`"
    );
}

#[rstest]
#[case::category(
    FirecrawlSearchOptions::default().with_categories([FirecrawlSearchCategory::Gov]),
    Some("--category")
)]
#[case::lane(
    FirecrawlSearchOptions::default().with_explicit_lane(FirecrawlSearchLane::Ultra),
    Some("--lane")
)]
#[case::domain_tools(
    FirecrawlSearchOptions::default().with_domain_tools(),
    Some("--domain-tools")
)]
#[case::gov_jurisdiction(
    FirecrawlSearchOptions::default().with_gov_jurisdiction("us"),
    Some("--gov-jurisdiction")
)]
#[case::gov_court(
    FirecrawlSearchOptions::default().with_gov_court("scotus"),
    Some("--gov-court")
)]
#[case::paper_author(
    FirecrawlSearchOptions::default().with_paper_authors(["Ada"]),
    Some("--paper-author")
)]
#[case::paper_category(
    FirecrawlSearchOptions::default().with_paper_categories(["cs.LG"]),
    Some("--paper-category")
)]
#[case::none(FirecrawlSearchOptions::default(), None)]
fn firecrawl_options_detect_exclusive_flag_and_cache_part(
    #[case] opts: FirecrawlSearchOptions,
    #[case] expected: Option<&'static str>,
) {
    assert_eq!(opts.first_exclusive_flag(), expected);
    assert!(
        opts.cache_part().contains("lane="),
        "cache_part must include lane"
    );
}

#[test]
fn firecrawl_source_and_category_parse_and_reject_invalid() {
    assert_eq!(
        "alexandria".parse::<FirecrawlSearchSource>().unwrap(),
        FirecrawlSearchSource::Alexandria
    );
    assert!(
        "bogus".parse::<FirecrawlSearchSource>().is_err(),
        "unknown source must error"
    );
    assert_eq!(
        "developer".parse::<FirecrawlSearchCategory>().unwrap(),
        FirecrawlSearchCategory::Developer
    );
    assert!(
        "bogus".parse::<FirecrawlSearchCategory>().is_err(),
        "unknown category must error"
    );
}

#[tokio::test]
async fn firecrawl_search_decodes_news_images_papers_warning_and_gov_fallback() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/search"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "success": true,
            "warning": "partial index",
            "data": {
                "news": [{
                    "title": "Release Notes",
                    "url": "https://news.example.test/release",
                    "snippet": "Shipped v2",
                    "date": "2026-05-01"
                }],
                "images": [{
                    "title": "Diagram",
                    "imageUrl": "https://img.example.test/arch.png"
                }],
                "papers": [{
                    "paperId": "paper-p1",
                    "primaryId": "https://papers.example.test/p1",
                    "title": "Fast Search",
                    "abstract": "Sub-ms retrieval.",
                    "authors": ["Ada", "Lin"],
                    "score": 0.9
                }]
            }
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/search/gov"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "success": true,
            "warning": "fallback web",
            "data": {
                "web": [{
                    "title": "Public Filing",
                    "url": "https://gov.example.test/filing",
                    "description": "Quarterly report"
                }]
            }
        })))
        .mount(&server)
        .await;

    let client = LookupClient::builder()
        .config(Config::default())
        .keys(PaidKeys {
            firecrawl: Some("fc_multi_key".to_owned()),
            ..PaidKeys::default()
        })
        .search_endpoints(SearchEndpoints {
            firecrawl: server.uri(),
            ..SearchEndpoints::default()
        })
        .without_cache()
        .build()
        .unwrap();

    let mixed = client
        .search(
            SearchCallOptions::new("release diagram")
                .with_provider(SearchProvider::Firecrawl)
                .with_firecrawl(|fc| {
                    fc.with_sources([
                        FirecrawlSearchSource::News,
                        FirecrawlSearchSource::Images,
                        FirecrawlSearchSource::Papers,
                    ])
                    .with_categories([
                        FirecrawlSearchCategory::Gov,
                        FirecrawlSearchCategory::Research,
                        FirecrawlSearchCategory::Pdf,
                    ])
                }),
        )
        .await
        .unwrap();
    assert_eq!(mixed.results.len(), 3);
    assert_eq!(mixed.notes, vec!["firecrawl warning: partial index"]);

    let gov = client
        .search(
            SearchCallOptions::new("quarterly filing")
                .with_provider(SearchProvider::Firecrawl)
                .with_firecrawl(|fc| fc.with_gov_jurisdiction("us")),
        )
        .await
        .unwrap();
    assert_eq!(gov.method, "firecrawl-gov");
    assert_eq!(gov.results[0].url, "https://gov.example.test/filing");
    assert_eq!(gov.notes, vec!["firecrawl warning: fallback web"]);
}
