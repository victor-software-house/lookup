//! Integration tests for `LKP-035`: `AnswerProvider::Parallel`, Parallel
//! `FindAll` (`/v1beta/findall/ingest`, `/v1beta/findall/runs`, polling, and
//! `/result`), host-scoped `glab-cli/config.yml` token discovery, and research
//! Markdown rendering deduplication.

use std::time::Duration;

use indoc::indoc;
use lookup_core::{
    answer::{AnswerEndpoints, AnswerQuery, AnswerRetryPolicy, answer_cache_key, run_answer},
    cache::PaidMode,
    client::{LookupClient, render::render_research_body_markdown},
    code::{parse_glab_config_yml, read_glab_config_token},
    config::{AnswerProvider, Config, PerplexityEffort, PerplexityTarget},
    paid_fetch::PaidKeys,
    research::{
        DEFAULT_RESEARCH_TIMEOUT, FindAllMatchCondition, ParallelFindAllRequest,
        ParallelResearchMode, ResearchCitation, ResearchError, ResearchMode, ResearchPollConfig,
        ResearchProvider, ResearchRequest, ResearchResult,
    },
    search::SearchEndpoints,
};
use rstest::rstest;
use serde_json::json;
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{body_partial_json, method, path},
};

use super::common;

fn fast_poll() -> ResearchPollConfig {
    ResearchPollConfig {
        poll_interval: Duration::from_millis(10),
        timeout: Duration::from_secs(5),
    }
}

#[tokio::test]
async fn answer_provider_parallel_uses_responses_endpoint_and_isolates_cache() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/responses"))
        .and(body_partial_json(json!({ "model": "parallel" })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "resp-ans-1",
            "object": "response",
            "created_at": 1_700_000_000.0,
            "model": "parallel",
            "status": "completed",
            "parallel_tool_calls": false,
            "output": [{
                "type": "message",
                "id": "msg-1",
                "role": "assistant",
                "status": "completed",
                "content": [{
                    "type": "output_text",
                    "text": "Parallel cited answer.",
                    "annotations": [{
                        "type": "url_citation",
                        "title": "RFC Spec",
                        "url": "https://docs.example.test/rfc",
                        "start_index": 0,
                        "end_index": 10
                    }]
                }]
            }]
        })))
        .expect(1)
        .mount(&server)
        .await;

    let query = AnswerQuery {
        question: "What does HTTP/3 use for transport?".to_owned(),
        perplexity_target: PerplexityTarget::Effort(PerplexityEffort::Fast),
        timeout: Duration::from_secs(5),
        retry_429: AnswerRetryPolicy::default(),
    };
    let keys = PaidKeys {
        parallel: Some("par-answer-secret".to_owned()),
        ..PaidKeys::default()
    };
    let endpoints = AnswerEndpoints {
        parallel: server.uri(),
        ..AnswerEndpoints::default()
    };
    let order = [AnswerProvider::Perplexity, AnswerProvider::Exa];
    let result = run_answer(
        &query,
        &order,
        Some(AnswerProvider::Parallel),
        PaidMode::Allowed,
        &keys,
        &endpoints,
    )
    .await
    .unwrap();
    assert_eq!(result.method, "parallel-response");
    assert_eq!(result.answer, "Parallel cited answer.");
    assert_eq!(result.sources.len(), 1);
    assert_eq!(result.sources[0].title, "RFC Spec");
    assert_eq!(result.sources[0].url, "https://docs.example.test/rfc");

    let key_par = answer_cache_key(
        &query,
        &order,
        PaidMode::Allowed,
        Some(AnswerProvider::Parallel),
    )
    .unwrap();
    let key_exa =
        answer_cache_key(&query, &order, PaidMode::Allowed, Some(AnswerProvider::Exa)).unwrap();
    assert_ne!(key_par.digest(), key_exa.digest());
    server.verify().await;
}

async fn mount_findall_happy_mocks(server: &MockServer) {
    Mock::given(method("POST"))
        .and(path("/v1beta/findall/ingest"))
        .and(body_partial_json(json!({
            "objective": "Find Rust HTTP/3 client crates"
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "objective": "Find Rust HTTP/3 client crates",
            "entity_type": "rust_crate",
            "match_conditions": [
                { "name": "http3", "description": "Supports HTTP/3" }
            ],
            "generator": "core",
            "match_limit": 20
        })))
        .expect(1)
        .mount(server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1beta/findall/runs"))
        .and(body_partial_json(json!({
            "entity_type": "rust_crate",
            "generator": "pro",
            "match_limit": 15
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "findall_id": "fa-run-1",
            "generator": "pro",
            "status": {
                "status": "running",
                "is_active": true,
                "metrics": { "generated_candidates_count": 2, "matched_candidates_count": 0 }
            }
        })))
        .expect(1)
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1beta/findall/runs/fa-run-1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "findall_id": "fa-run-1",
            "generator": "pro",
            "status": {
                "status": "completed",
                "is_active": false,
                "metrics": { "generated_candidates_count": 2, "matched_candidates_count": 1 },
                "termination_reason": "candidates_exhausted"
            }
        })))
        .expect(1)
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1beta/findall/runs/fa-run-1/result"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "run": {
                "findall_id": "fa-run-1",
                "generator": "pro",
                "status": {
                    "status": "completed",
                    "is_active": false,
                    "metrics": { "generated_candidates_count": 2, "matched_candidates_count": 1 }
                }
            },
            "candidates": [
                {
                    "candidate_id": "cand-1",
                    "name": "quiche-client",
                    "url": "https://crates.example.test/quiche-client",
                    "description": "QUIC and HTTP/3 client",
                    "match_status": "matched",
                    "output": { "http3": true },
                    "basis": [{
                        "field": "http3",
                        "reasoning": "README documents HTTP/3",
                        "citations": [{
                            "title": "Docs",
                            "url": "https://docs.example.test/quiche",
                            "excerpts": []
                        }]
                    }]
                },
                {
                    "candidate_id": "cand-2",
                    "name": "legacy-http1",
                    "url": "https://crates.example.test/legacy-http1",
                    "match_status": "unmatched"
                }
            ]
        })))
        .expect(1)
        .mount(server)
        .await;
}

#[tokio::test]
async fn parallel_findall_ingests_polls_and_decodes_matched_candidates() {
    let server = MockServer::start().await;
    mount_findall_happy_mocks(&server).await;

    let client = LookupClient::builder()
        .config(Config::default())
        .keys(PaidKeys {
            parallel: Some("par-findall-secret".to_owned()),
            ..PaidKeys::default()
        })
        .search_endpoints(SearchEndpoints {
            parallel: server.uri(),
            ..SearchEndpoints::default()
        })
        .without_cache()
        .build()
        .unwrap();

    let res = client
        .research(
            ResearchRequest::new(ResearchProvider::Parallel, "Find Rust HTTP/3 client crates")
                .with_mode(ParallelResearchMode::FindAll)
                .with_processor("pro".to_owned())
                .with_match_limit(15)
                .with_poll(fast_poll()),
            PaidMode::Allowed,
        )
        .await
        .unwrap();
    assert_eq!(res.mode, ResearchMode::FindAll);
    assert_eq!(res.id, "fa-run-1");
    assert_eq!(res.model.as_deref(), Some("pro"));
    assert_eq!(
        res.content,
        "- [quiche-client](<https://crates.example.test/quiche-client>): QUIC and HTTP/3 client"
    );
    assert_eq!(
        res.structured.as_ref().unwrap().as_array().unwrap().len(),
        2
    );
    assert_eq!(res.citations.len(), 1);
    assert_eq!(res.citations[0].url, "https://docs.example.test/quiche");
    server.verify().await;
}

#[tokio::test]
async fn parallel_findall_skips_ingest_when_explicit_schema_given_and_surfaces_failure() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1beta/findall/runs"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "findall_id": "fa-fail-1",
            "generator": "core",
            "status": {
                "status": "failed",
                "is_active": false,
                "metrics": { "generated_candidates_count": 0, "matched_candidates_count": 0 },
                "termination_reason": "error_occurred"
            }
        })))
        .expect(1)
        .mount(&server)
        .await;

    let client = LookupClient::builder()
        .config(Config::default())
        .keys(PaidKeys {
            parallel: Some("par-secret".to_owned()),
            ..PaidKeys::default()
        })
        .search_endpoints(SearchEndpoints {
            parallel: server.uri(),
            ..SearchEndpoints::default()
        })
        .without_cache()
        .build()
        .unwrap();

    let cond = FindAllMatchCondition::parse_spec("soc2: Has SOC2 Type II", 0).unwrap();
    assert_eq!(cond.name, "soc2");
    assert_eq!(cond.description, "Has SOC2 Type II");

    let bare = FindAllMatchCondition::parse_spec("Written in Rust", 1).unwrap();
    assert_eq!(bare.name, "condition_2");

    let err = client
        .parallel_findall_run(
            ParallelFindAllRequest::new("Find compliant vendors")
                .with_candidate_category("company".to_owned())
                .with_match_conditions(vec![cond])
                .with_poll(fast_poll()),
            PaidMode::Allowed,
        )
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        ResearchError::ProviderFailed {
            provider: "parallel",
            detail: _,
        }
    ));

    let bad_limit = client
        .parallel_findall_run(
            ParallelFindAllRequest::new("Find vendors").with_match_limit(2),
            PaidMode::Allowed,
        )
        .await
        .unwrap_err();
    assert!(matches!(
        bad_limit,
        ResearchError::InvalidMatchLimit {
            limit: _,
            min: _,
            max: _,
        }
    ));
    server.verify().await;
}

#[rstest]
#[case::default_host("gitlab.com", Some("glpat-public-token"))]
#[case::quoted_self_hosted("https://gitlab.example.test", Some("glpat-self-hosted"))]
#[case::unlisted_host("code.example.test", None)]
fn glab_config_yml_parses_host_scoped_tokens(#[case] host: &str, #[case] expected: Option<&str>) {
    let yaml = indoc! {r#"
        check_update: false
        hosts:
          gitlab.com:
            token: glpat-public-token # inline comment
            api_host: gitlab.com
          "gitlab.example.test":
            token: "glpat-self-hosted"
            git_protocol: ssh
        editor: vim
    "#};
    assert_eq!(parse_glab_config_yml(yaml, host).as_deref(), expected);

    let dir = common::temp_dir();
    let cfg_path = common::write_file(dir.path(), "config.yml", yaml);
    assert_eq!(
        read_glab_config_token(Some(&cfg_path), host).as_deref(),
        expected
    );
}

#[test]
fn render_research_body_deduplicates_structured_json_and_citation_urls() {
    let structured = json!({"rank": 1, "crate": "reqwest"});
    let pretty = serde_json::to_string_pretty(&structured).unwrap();
    let res = ResearchResult {
        provider: ResearchProvider::Parallel,
        mode: ResearchMode::Task,
        id: "task-dup".to_owned(),
        status: "completed".to_owned(),
        content: pretty,
        model: Some("core".to_owned()),
        structured: Some(structured),
        citations: vec![
            ResearchCitation {
                title: Some("Primary".to_owned()),
                url: "https://docs.example.test/one".to_owned(),
            },
            ResearchCitation {
                title: Some("Duplicate".to_owned()),
                url: "https://docs.example.test/one".to_owned(),
            },
            ResearchCitation {
                title: None,
                url: "https://docs.example.test/two".to_owned(),
            },
        ],
        cost_usd: None,
    };
    let rendered = render_research_body_markdown(&res);
    assert_eq!(rendered.matches(r#""crate": "reqwest""#).count(), 1);
    assert_eq!(
        rendered
            .lines()
            .filter(|line| line.contains("https://docs.example.test/one"))
            .count(),
        1
    );
    assert_eq!(
        rendered
            .lines()
            .filter(|line| line.contains("https://docs.example.test/two"))
            .count(),
        1
    );
}

#[test]
fn research_provider_default_timeout_matches_mode() {
    assert_eq!(
        ResearchProvider::Exa.default_timeout(None),
        DEFAULT_RESEARCH_TIMEOUT
    );
    assert_eq!(
        ResearchProvider::Parallel.default_timeout(Some(ParallelResearchMode::Response)),
        Duration::from_secs(60)
    );
    assert_eq!(
        ResearchProvider::Parallel.default_timeout(Some(ParallelResearchMode::FindAll)),
        DEFAULT_RESEARCH_TIMEOUT
    );
}
