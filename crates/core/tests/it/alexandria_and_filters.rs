//! Integration tests for `LKP-036`: Firecrawl Alexandria `POST /scrape` tool
//! execution with `[http].user_agent` propagation, omitted Exa/Perplexity/
//! Parallel search filters, and PR #106 Kody fixes (non-completed Parallel
//! answer status, non-default GitLab port + YAML tags, matched-only `FindAll`
//! citations, and positional citation numbering).

use std::time::Duration;

use indoc::indoc;
use lookup_core::{
    answer::{AnswerEndpoints, AnswerQuery, AnswerRetryPolicy, run_answer},
    cache::PaidMode,
    client::{LookupClient, SynthesizeCallOptions, render::render_research_body_markdown},
    code::parse_glab_config_yml,
    config::{
        AnswerProvider, Config, DocsProvider, PerplexityEffort, PerplexityTarget, SearchProvider,
    },
    docs::{
        AlexandriaDocTool, DocsCredentials, DocsEndpoints, DocsQuery, DocsRunContext,
        run_docs_search,
    },
    paid_fetch::PaidKeys,
    research::{
        FindAllMatchCondition, ParallelResearchMode, ResearchCitation, ResearchMode,
        ResearchPollConfig, ResearchProvider, ResearchRequest, ResearchResult,
    },
    search::{
        ExaSearchFilters, PerplexitySearchOptions, SearchEndpoints, SearchError, SearchQuery,
        run_search, search_cache_key,
    },
};
use rstest::rstest;
use serde_json::json;
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{body_partial_json, header, method, path},
};

#[rstest]
#[case::devdocs(AlexandriaDocTool::Devdocs, "firecrawl-devdocs", "docs/list", "rust")]
#[case::docs_rs(AlexandriaDocTool::DocsRs, "firecrawl-docs-rs", "crates/list", "serde")]
#[case::pkg_go_dev(
    AlexandriaDocTool::PkgGoDev,
    "firecrawl-pkg-go-dev",
    "packages/list",
    "github.com/example/pkg"
)]
#[case::github_releases(
    AlexandriaDocTool::GithubReleases,
    "github-com",
    "repositories/releases",
    "org/repo"
)]
#[tokio::test]
async fn alexandria_scrape_tool_executes_with_custom_user_agent_and_no_url_key(
    #[case] tool: AlexandriaDocTool,
    #[case] expected_provider: &str,
    #[case] expected_capability: &str,
    #[case] query_text: &str,
) {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/scrape"))
        .and(header("user-agent", "custom-agent/2.0"))
        .and(header("authorization", "Bearer fc-alexandria-key"))
        .and(body_partial_json(json!({
            "alexandria": {
                "provider": expected_provider,
                "capability": expected_capability,
            }
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "success": true,
            "scrape_id": "alex-1",
            "data": {
                "creditsCost": 1,
                "alexandria": [{
                    "provider": expected_provider,
                    "capability": expected_capability,
                    "creditsCost": 1,
                    "records": 1,
                    "data": {
                        "records": [
                            null,
                            {
                                "title": "Guide Entry",
                                "sourceUrl": "https://docs.example.test/entry",
                                "markdown": "Structured Alexandria doc snippet.",
                                "fields": { "version": "1.2.3" }
                            }
                        ]
                    }
                }]
            }
        })))
        .expect(1)
        .mount(&server)
        .await;

    let mut query = DocsQuery::new(query_text)
        .with_alexandria_tool(tool)
        .with_limit(5);
    if matches!(tool, AlexandriaDocTool::Devdocs | AlexandriaDocTool::DocsRs) {
        query = query.with_topic("derive".to_owned());
    }
    let endpoints = DocsEndpoints {
        firecrawl: server.uri(),
        ..DocsEndpoints::default()
    };
    let creds = DocsCredentials {
        firecrawl_key: Some("fc-alexandria-key".to_owned()),
        ..DocsCredentials::default()
    };
    let order = [DocsProvider::Context7, DocsProvider::Alexandria];
    let ctx = DocsRunContext {
        order: &order,
        only: None,
        paid: PaidMode::Allowed,
        user_agent: "custom-agent/2.0",
        credentials: &creds,
        endpoints: &endpoints,
    };

    let result = run_docs_search(&query, &ctx).await.unwrap();
    assert_eq!(result.method, "alexandria");
    assert_eq!(result.results.len(), 1);
    assert_eq!(result.results[0].category.as_deref(), Some(tool.as_str()));
    assert_eq!(result.results[0].title, "Guide Entry");

    let bad_ctx = DocsRunContext {
        only: Some(DocsProvider::DocsRs),
        ..ctx
    };
    let err = run_docs_search(&query, &bad_ctx).await.unwrap_err();
    assert!(err.to_string().contains("--alexandria-tool"));
    server.verify().await;
}

#[rstest]
#[case::devdocs_version(AlexandriaDocTool::Devdocs, "rust", None, Some("1.0.0"), "--version")]
#[case::github_topic(
    AlexandriaDocTool::GithubReleases,
    "org/repo",
    Some("notes"),
    None,
    "--topic"
)]
#[case::github_missing_slash(AlexandriaDocTool::GithubReleases, "serde", None, None, "owner/repo")]
#[case::github_extra_slash(
    AlexandriaDocTool::GithubReleases,
    "org/repo/extra",
    None,
    None,
    "owner/repo"
)]
#[tokio::test]
async fn alexandria_scrape_tool_rejects_unsupported_filters_and_invalid_repo(
    #[case] tool: AlexandriaDocTool,
    #[case] query_text: &str,
    #[case] topic: Option<&str>,
    #[case] version: Option<&str>,
    #[case] expected_needle: &str,
) {
    let server = MockServer::start().await;
    let endpoints = DocsEndpoints {
        firecrawl: server.uri(),
        ..DocsEndpoints::default()
    };
    let creds = DocsCredentials {
        firecrawl_key: Some("fc-alexandria-key".to_owned()),
        ..DocsCredentials::default()
    };
    let order = [DocsProvider::Alexandria];
    let ctx = DocsRunContext {
        order: &order,
        only: Some(DocsProvider::Alexandria),
        paid: PaidMode::Allowed,
        user_agent: "custom-agent/2.0",
        credentials: &creds,
        endpoints: &endpoints,
    };

    let query = DocsQuery::new(query_text)
        .maybe_topic(topic.map(str::to_owned))
        .maybe_version(version.map(str::to_owned))
        .with_alexandria_tool(tool);
    let err = run_docs_search(&query, &ctx).await.unwrap_err();
    assert!(
        err.to_string().contains(expected_needle),
        "unexpected error: {err}"
    );
    server.verify().await;
}

#[tokio::test]
async fn synthesize_forwards_exa_crawl_dates_and_system_prompt() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/search"))
        .and(header("x-api-key", "exa-synth-key"))
        .and(body_partial_json(json!({
            "startCrawlDate": "2026-03-01T00:00:00Z",
            "endCrawlDate": "2026-03-31T23:59:59Z",
            "systemPrompt": "Cite RFC sections"
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "output": { "content": "HTTP/3 uses QUIC.", "grounding": [] },
            "results": [{
                "title": "RFC 9114",
                "url": "https://docs.example.test/rfc9114",
                "highlights": ["QUIC transport"]
            }]
        })))
        .expect(1)
        .mount(&server)
        .await;

    let keys = PaidKeys {
        exa: Some("exa-synth-key".to_owned()),
        ..PaidKeys::default()
    };
    let client = LookupClient::builder()
        .config(Config::default())
        .keys(keys)
        .search_endpoints(SearchEndpoints {
            exa: server.uri(),
            ..SearchEndpoints::default()
        })
        .without_cache()
        .build()
        .unwrap();
    let opts = SynthesizeCallOptions::new("http3 quic").with_exa_filters(|_| {
        ExaSearchFilters::default()
            .with_crawled_since("2026-03-01".to_owned())
            .with_crawled_until("2026-03-31".to_owned())
            .with_system_prompt("Cite RFC sections".to_owned())
    });
    let res = client.synthesize(opts).await.unwrap();
    assert_eq!(res.results.len(), 1);
    server.verify().await;
}

#[tokio::test]
async fn omitted_exa_search_filters_forward_and_validate() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/search"))
        .and(header("x-api-key", "exa-key"))
        .and(body_partial_json(json!({
            "startCrawlDate": "2026-01-01T00:00:00Z",
            "endCrawlDate": "2026-02-01T23:59:59Z",
            "systemPrompt": "Prefer primary RFCs"
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "results": [{
                "title": "RFC 9114",
                "url": "https://docs.example.test/rfc9114",
                "highlights": ["HTTP/3 over QUIC"]
            }]
        })))
        .expect(1)
        .mount(&server)
        .await;

    let keys = PaidKeys {
        exa: Some("exa-key".to_owned()),
        parallel: Some("par-key".to_owned()),
        ..PaidKeys::default()
    };
    let endpoints = SearchEndpoints {
        exa: server.uri(),
        parallel: server.uri(),
        ..SearchEndpoints::default()
    };
    let order = [SearchProvider::Exa, SearchProvider::Parallel];

    let exa_q = SearchQuery::new("http3").with_exa_filters(|_| {
        ExaSearchFilters::default()
            .with_crawled_since("2026-01-01".to_owned())
            .with_crawled_until("2026-02-01".to_owned())
            .with_system_prompt("Prefer primary RFCs".to_owned())
    });
    let exa_res = run_search(
        &exa_q,
        &order,
        Some(SearchProvider::Exa),
        PaidMode::Allowed,
        &keys,
        &endpoints,
    )
    .await
    .unwrap();
    assert_eq!(exa_res.results.len(), 1);

    let bad_exa = run_search(
        &exa_q,
        &order,
        Some(SearchProvider::Parallel),
        PaidMode::Allowed,
        &keys,
        &endpoints,
    )
    .await
    .unwrap_err();
    assert!(matches!(
        bad_exa,
        SearchError::ProviderUnsupportedFlag {
            provider: "parallel",
            flag: "--crawled-since",
        }
    ));
    server.verify().await;
}

#[tokio::test]
async fn omitted_perplexity_and_parallel_search_filters_forward_and_isolate_cache() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/search"))
        .and(header("authorization", "Bearer pplx-key"))
        .and(body_partial_json(json!({
            "last_updated_after_filter": "1/15/2026",
            "last_updated_before_filter": "2/20/2026"
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "pplx-1",
            "results": [{
                "title": "Updated Guide",
                "url": "https://docs.example.test/updated",
                "snippet": "Fresh revision"
            }]
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/search"))
        .and(body_partial_json(json!({
            "advanced_settings": {
                "location": "BR"
            }
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "search_id": "par-loc-1",
            "session_id": "sess-1",
            "results": [{
                "title": "Local Result",
                "url": "https://docs.example.test/br",
                "excerpts": ["Regional match"]
            }]
        })))
        .expect(1)
        .mount(&server)
        .await;

    let keys = PaidKeys {
        perplexity: Some("pplx-key".to_owned()),
        parallel: Some("par-key".to_owned()),
        ..PaidKeys::default()
    };
    let endpoints = SearchEndpoints {
        perplexity: server.uri(),
        parallel: server.uri(),
        ..SearchEndpoints::default()
    };
    let order = [SearchProvider::Perplexity, SearchProvider::Parallel];

    let pplx_q = SearchQuery::new("http3").with_perplexity(
        PerplexitySearchOptions::default()
            .with_updated_since("2026-01-15".to_owned())
            .with_updated_until("2026-02-20".to_owned()),
    );
    let pplx_res = run_search(
        &pplx_q,
        &order,
        Some(SearchProvider::Perplexity),
        PaidMode::Allowed,
        &keys,
        &endpoints,
    )
    .await
    .unwrap();
    assert_eq!(pplx_res.results.len(), 1);

    let par_q = SearchQuery::new("http3").with_parallel_location("BR".to_owned());
    let par_res = run_search(
        &par_q,
        &order,
        Some(SearchProvider::Parallel),
        PaidMode::Allowed,
        &keys,
        &endpoints,
    )
    .await
    .unwrap();
    assert_eq!(par_res.results.len(), 1);
    server.verify().await;
}

#[rstest]
#[case::parallel(Some(SearchProvider::Parallel))]
#[case::exa(Some(SearchProvider::Exa))]
fn parallel_location_isolates_cache_keys_across_providers(#[case] only: Option<SearchProvider>) {
    let order = [SearchProvider::Exa, SearchProvider::Parallel];
    let par_q = SearchQuery::new("http3").with_parallel_location("BR".to_owned());
    let plain_q = SearchQuery::new("http3");
    let key_loc = search_cache_key(&par_q, &order, PaidMode::Allowed, only).unwrap();
    let key_plain = search_cache_key(&plain_q, &order, PaidMode::Allowed, only).unwrap();
    assert_ne!(key_loc.digest(), key_plain.digest());
}

#[tokio::test]
async fn parallel_answer_rejects_non_completed_status() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/responses"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "resp-inc-1",
            "object": "response",
            "created_at": 1_700_000_000.0,
            "model": "parallel",
            "status": "incomplete",
            "parallel_tool_calls": false,
            "output": [{
                "type": "message",
                "id": "msg-1",
                "role": "assistant",
                "status": "incomplete",
                "content": [{ "type": "output_text", "text": "Partial text", "annotations": [] }]
            }]
        })))
        .expect(1)
        .mount(&server)
        .await;

    let query = AnswerQuery {
        question: "Partial test".to_owned(),
        perplexity_target: PerplexityTarget::Effort(PerplexityEffort::Fast),
        timeout: Duration::from_secs(5),
        retry_429: AnswerRetryPolicy::default(),
    };
    let keys = PaidKeys {
        parallel: Some("par-secret".to_owned()),
        ..PaidKeys::default()
    };
    let ans_err = run_answer(
        &query,
        &[AnswerProvider::Parallel],
        Some(AnswerProvider::Parallel),
        PaidMode::Allowed,
        &keys,
        &AnswerEndpoints {
            parallel: server.uri(),
            ..AnswerEndpoints::default()
        },
    )
    .await
    .unwrap_err();
    assert!(ans_err.to_string().contains("incomplete"));
    server.verify().await;
}

#[tokio::test]
async fn findall_skips_unmatched_candidate_citations() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1beta/findall/runs"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "findall_id": "fa-unmatched-1",
            "generator": "core",
            "status": {
                "status": "completed",
                "is_active": false,
                "metrics": { "generated_candidates_count": 1, "matched_candidates_count": 0 }
            }
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1beta/findall/runs/fa-unmatched-1/result"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "run": {
                "findall_id": "fa-unmatched-1",
                "generator": "core",
                "status": {
                    "status": "completed",
                    "is_active": false,
                    "metrics": { "generated_candidates_count": 1, "matched_candidates_count": 0 }
                }
            },
            "candidates": [{
                "candidate_id": "c-rej",
                "name": "Rejected",
                "url": "https://docs.example.test/rej",
                "match_status": "unmatched",
                "basis": [{
                    "field": "check",
                    "reasoning": "Does not match",
                    "citations": [{
                        "title": "Rejected Source",
                        "url": "https://docs.example.test/rej-src",
                        "excerpts": []
                    }]
                }]
            }]
        })))
        .expect(1)
        .mount(&server)
        .await;

    let keys = PaidKeys {
        parallel: Some("par-secret".to_owned()),
        ..PaidKeys::default()
    };
    let client = LookupClient::builder()
        .config(Config::default())
        .keys(keys)
        .search_endpoints(SearchEndpoints {
            parallel: server.uri(),
            ..SearchEndpoints::default()
        })
        .without_cache()
        .build()
        .unwrap();
    let fa = client
        .research(
            ResearchRequest::new(ResearchProvider::Parallel, "Find zero matches")
                .with_mode(ParallelResearchMode::FindAll)
                .with_candidate_category("crate".to_owned())
                .with_match_conditions(vec![FindAllMatchCondition {
                    name: "ok".to_owned(),
                    description: "Must match".to_owned(),
                }])
                .with_poll(ResearchPollConfig {
                    poll_interval: Duration::from_millis(10),
                    timeout: Duration::from_secs(5),
                }),
            PaidMode::Allowed,
        )
        .await
        .unwrap();
    assert_eq!(fa.citations.len(), 0);
    server.verify().await;
}

#[rstest]
#[case::non_default_port("https://gitlab.example.test:8443", Some("glpat-port-token"))]
#[case::quoted_with_comment("gitlab.comment.test", Some("glpat-quoted-comment"))]
#[case::yaml_null_bare("gitlab.null-bare.test", None)]
#[case::yaml_null_prefixed("gitlab.null-val.test", Some("glpat-after-null"))]
#[case::yaml_null_quoted_comment("gitlab.null-quoted.test", Some("glpat-null-quoted"))]
#[case::yaml_str_tag("gitlab.tagged.test", Some("glpat-str-tag"))]
fn glab_config_handles_ports_tags_and_quoted_comments(
    #[case] host: &str,
    #[case] expected: Option<&str>,
) {
    let yaml = indoc! {r#"
        hosts:
          gitlab.example.test:8443:
            token: glpat-port-token
          gitlab.comment.test:
            token: "glpat-quoted-comment" # inline comment
          gitlab.null-bare.test:
            token: !!null
          gitlab.null-val.test:
            token: !!null glpat-after-null
          gitlab.null-quoted.test:
            token: !!null "glpat-null-quoted" # note
          gitlab.tagged.test:
            token: !!str glpat-str-tag
    "#};
    assert_eq!(parse_glab_config_yml(yaml, host).as_deref(), expected);
}

#[test]
fn render_research_preserves_positional_citation_numbers_after_duplicate() {
    let res = ResearchResult {
        provider: ResearchProvider::Perplexity,
        mode: ResearchMode::AsyncSonar,
        id: "sonar-pos".to_owned(),
        status: "COMPLETED".to_owned(),
        content: "Claim from [1] and [3].".to_owned(),
        model: Some("sonar-deep-research".to_owned()),
        structured: None,
        citations: vec![
            ResearchCitation {
                title: Some("First".to_owned()),
                url: "https://docs.example.test/one".to_owned(),
            },
            ResearchCitation {
                title: Some("Dup".to_owned()),
                url: "https://docs.example.test/one".to_owned(),
            },
            ResearchCitation {
                title: Some("Third".to_owned()),
                url: "https://docs.example.test/three".to_owned(),
            },
        ],
        cost_usd: None,
    };
    let rendered = render_research_body_markdown(&res);
    assert!(rendered.contains("3. [Third](<https://docs.example.test/three>)"));
}
