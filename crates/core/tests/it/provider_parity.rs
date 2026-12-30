//! Integration tests for Exa, Perplexity, and Parallel provider parity,
//! `DecideProvider::Parallel`, Exa `outputSchema` client guard, and bounded
//! async research SDK helpers.

use std::{collections::BTreeMap, time::Duration};

use indoc::indoc;
use lookup_core::{
    cache::PaidMode,
    client::{DecideCallOptions, FetchCallOptions, LookupClient, SearchCallOptions},
    config::{
        Config, DecideProvider, ExaSearchMode, HttpConfig, PaidFetchProvider, SearchProvider,
        parse_config,
    },
    decisions::{DecideEndpoints, DecisionAnswer, DecisionQuestion, NoulVerdict},
    paid_fetch::{PaidEndpoints, PaidKeys},
    research::{
        ExaAgentRunRequest, ParallelResponseRequest, ParallelTaskRunRequest,
        PerplexityAsyncSonarRequest, ResearchError, ResearchPollConfig,
    },
    search::{
        ExaCategory, PerplexityRecency, PerplexitySearchOptions, SearchEndpoints,
        validate_exa_output_schema,
    },
};
use rstest::rstest;
use serde_json::json;
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{body_partial_json, header, method, path},
};

#[rstest]
#[case::valid_object(
    r#"{"type":"object","properties":{"summary":{"type":"string"},"tags":{"type":"array","items":{"type":"string"}}},"required":["summary"],"additionalProperties":false}"#,
    true
)]
#[case::non_object_root(r#"{"type":"string"}"#, false)]
#[case::format_keyword_rejected(
    r#"{"type":"object","properties":{"when":{"type":"string","format":"date-time"}}}"#,
    false
)]
#[case::nine_properties_rejected(
    r#"{"type":"object","properties":{"a":{"type":"string"},"b":{"type":"string"},"c":{"type":"string"},"d":{"type":"string"},"e":{"type":"string"},"f":{"type":"string"},"g":{"type":"string"},"h":{"type":"string"},"i":{"type":"string"}}}"#,
    false
)]
#[case::depth_six_rejected(
    r#"{"type":"object","properties":{"l2":{"type":"object","properties":{"l3":{"type":"object","properties":{"l4":{"type":"object","properties":{"l5":{"type":"object","properties":{"l6":{"type":"string"}}}}}}}}}}}"#,
    false
)]
fn exa_output_schema_guard_enforces_limits(#[case] schema: &str, #[case] expected_ok: bool) {
    assert_eq!(validate_exa_output_schema(schema).is_ok(), expected_ok);
}

#[tokio::test]
async fn exa_search_wires_expanded_mode_category_until_and_custom_schema() {
    let exa = MockServer::start().await;
    let schema = r#"{"type":"object","properties":{"summary":{"type":"string"}},"required":["summary"],"additionalProperties":false}"#;
    Mock::given(method("POST"))
        .and(path("/search"))
        .and(header("x-api-key", "exa-parity-key"))
        .and(body_partial_json(json!({
            "type": "deep-reasoning",
            "category": "publication",
            "endPublishedDate": "2026-06-30T23:59:59Z",
            "outputSchema": {
                "type": "object",
                "required": ["summary"],
                "additionalProperties": false
            }
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "results": [{
                "title": "Async Runtime Study",
                "url": "https://papers.example.test/async-study",
                "highlights": ["Work-stealing executors scale cleanly."]
            }],
            "output": {
                "content": { "summary": "Work-stealing executors scale cleanly." },
                "grounding": []
            }
        })))
        .expect(1)
        .mount(&exa)
        .await;

    let client = LookupClient::builder()
        .keys(PaidKeys {
            exa: Some("exa-parity-key".to_owned()),
            ..PaidKeys::default()
        })
        .search_endpoints(SearchEndpoints {
            exa: exa.uri(),
            ..SearchEndpoints::default()
        })
        .without_cache()
        .build()
        .unwrap();

    let opts = SearchCallOptions::new("async runtime benchmarks")
        .with_provider(SearchProvider::Exa)
        .with_search_mode(ExaSearchMode::DeepReasoning)
        .with_exa_category(ExaCategory::Publication)
        .with_since("2026-01-01".to_owned())
        .with_until("2026-06-30".to_owned())
        .with_exa_output_schema(schema.to_owned());
    let res = client.search(opts).await.unwrap();
    assert_eq!(res.method, "exa-deep-reasoning-synthesis");
    assert!(res.synthesis.unwrap().content.contains("Work-stealing"));

    let bad_range = SearchCallOptions::new("async runtime benchmarks")
        .with_provider(SearchProvider::Exa)
        .with_since("2026-07-01".to_owned())
        .with_until("2026-06-30".to_owned());
    let err = client.search(bad_range).await.unwrap_err();
    assert!(err.is_unsupported_flag());
    exa.verify().await;
}

async fn mount_perplexity_parity_mocks(server: &MockServer) {
    Mock::given(method("POST"))
        .and(path("/search"))
        .and(header("authorization", "Bearer pplx-parity-key"))
        .and(body_partial_json(json!({
            "search_before_date_filter": "6/30/2026",
            "search_recency_filter": "week",
            "search_language_filter": ["en"],
            "country": "US"
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "pplx-search-1",
            "results": [{
                "title": "Release Notes",
                "url": "https://docs.example.test/releases",
                "snippet": "Weekly update summary."
            }]
        })))
        .expect(1)
        .mount(server)
        .await;

    Mock::given(method("POST"))
        .and(path("/v1/context"))
        .and(header("authorization", "Bearer pplx-parity-key"))
        .and(body_partial_json(json!({
            "max_age_seconds": 3600,
            "criteria": {
                "has_api": {
                    "type": "noul",
                    "instructions": "Does this page document an API?"
                }
            }
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "request_id": "ctx-1",
            "results": [{
                "url": "https://docs.example.test/api",
                "status": { "type": "ok" },
                "markdown": indoc! {"
                    # API Reference

                    Complete HTTP endpoints.
                "},
                "criteria": {
                    "has_api": { "type": "noul", "noul": 0.94 }
                }
            }],
            "usage": {
                "fetched_urls": 1,
                "cost": { "currency": "USD", "total_cost": 0.002 }
            }
        })))
        .expect(1)
        .mount(server)
        .await;
}

#[tokio::test]
async fn perplexity_search_and_context_wire_filters_criteria_and_max_age() {
    let server = MockServer::start().await;
    mount_perplexity_parity_mocks(&server).await;

    let config = parse_config("perplexity.max_age_seconds = 3600\n").unwrap();
    let client = LookupClient::builder()
        .config(config.with_http(HttpConfig::with_allow_private_hosts))
        .keys(PaidKeys {
            perplexity: Some("pplx-parity-key".to_owned()),
            ..PaidKeys::default()
        })
        .search_endpoints(SearchEndpoints {
            perplexity: server.uri(),
            ..SearchEndpoints::default()
        })
        .paid_endpoints(PaidEndpoints {
            perplexity: server.uri(),
            ..PaidEndpoints::default()
        })
        .without_cache()
        .build()
        .unwrap();

    let pplx = PerplexitySearchOptions::default()
        .with_recency(PerplexityRecency::Week)
        .with_languages(vec!["en".to_owned()])
        .with_country("us".to_owned());
    let search_res = client
        .search(
            SearchCallOptions::new("rust release")
                .with_provider(SearchProvider::Perplexity)
                .with_until("2026-06-30".to_owned())
                .with_perplexity(|_| pplx),
        )
        .await
        .unwrap();
    assert_eq!(search_res.results.len(), 1);

    let fetch_res = client
        .fetch(
            "https://docs.example.test/api",
            FetchCallOptions::default()
                .with_provider(PaidFetchProvider::Perplexity)
                .with_context_criteria(vec!["has_api=Does this page document an API?".to_owned()]),
        )
        .await
        .unwrap();
    assert_eq!(fetch_res.method, "perplexity-context");
    assert!(matches!(
        fetch_res.decisions.get("has_api"),
        Some(DecisionAnswer::Noul {
            probability: _,
            verdict: NoulVerdict::Yes,
            unsettled: false,
        })
    ));

    let rejected = client
        .search(
            SearchCallOptions::new("rust")
                .with_provider(SearchProvider::Exa)
                .with_perplexity(|p| p.with_recency(PerplexityRecency::Day)),
        )
        .await
        .unwrap_err();
    assert!(rejected.is_unsupported_flag());
    server.verify().await;
}

async fn mount_parallel_search_and_decide_mocks(server: &MockServer) {
    Mock::given(method("POST"))
        .and(path("/v1/search"))
        .and(header("x-api-key", "par-parity-key"))
        .and(body_partial_json(json!({
            "search_queries": ["rust async", "tokio scheduler"]
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "search_id": "s-1",
            "session_id": "sess-1",
            "results": [{
                "url": "https://docs.example.test/tokio",
                "title": "Tokio Scheduler",
                "excerpts": ["Work-stealing runtime."]
            }]
        })))
        .expect(1)
        .mount(server)
        .await;

    Mock::given(method("POST"))
        .and(path("/v1/decisions"))
        .and(header("x-api-key", "par-parity-key"))
        .and(body_partial_json(json!({
            "mode": "fast",
            "state": "Apache-2.0 dual licensed crate."
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "decision_id": "dec-1",
            "mode": "fast",
            "answers": {
                "permissive": { "type": "noul", "noul": 0.96 },
                "tier": {
                    "type": "choice",
                    "choice": "oss",
                    "confidence": 0.91,
                    "probabilities": { "oss": 0.91, "commercial": 0.09 }
                },
                "quality": {
                    "type": "score",
                    "score": 1.8,
                    "confidence": 0.88,
                    "legend": { "0": "low", "1": "mid", "2": "high" },
                    "probabilities": { "0": 0.02, "1": 0.16, "2": 0.82 }
                }
            },
            "citations": [{
                "title": "License Policy",
                "url": "https://docs.example.test/license",
                "excerpts": ["Apache-2.0 is permissive."]
            }],
            "usage": { "input_tokens": 42, "output_tokens": 11 }
        })))
        .expect(1)
        .mount(server)
        .await;
}

fn sample_parallel_questions() -> BTreeMap<String, DecisionQuestion> {
    BTreeMap::from([
        (
            "permissive".to_owned(),
            DecisionQuestion::Noul {
                instructions: Some("Is the license permissive?".to_owned()),
                criteria: None,
            },
        ),
        (
            "tier".to_owned(),
            DecisionQuestion::Choice {
                instructions: Some("Classify license tier.".to_owned()),
                criteria: BTreeMap::from([
                    ("oss".to_owned(), Some("Open source".to_owned())),
                    ("commercial".to_owned(), Some("Commercial".to_owned())),
                ]),
            },
        ),
        (
            "quality".to_owned(),
            DecisionQuestion::Score {
                instructions: Some("Rate clarity.".to_owned()),
                criteria: vec!["low".to_owned(), "mid".to_owned(), "high".to_owned()],
            },
        ),
    ])
}

#[tokio::test]
async fn parallel_multi_query_search_and_decisions_provider() {
    let server = MockServer::start().await;
    mount_parallel_search_and_decide_mocks(&server).await;

    let client = LookupClient::builder()
        .keys(PaidKeys {
            parallel: Some("par-parity-key".to_owned()),
            ..PaidKeys::default()
        })
        .search_endpoints(SearchEndpoints {
            parallel: server.uri(),
            ..SearchEndpoints::default()
        })
        .decide_endpoints(DecideEndpoints {
            parallel: server.uri(),
            ..DecideEndpoints::default()
        })
        .without_cache()
        .build()
        .unwrap();

    let search = client
        .search(
            SearchCallOptions::new("rust async")
                .with_provider(SearchProvider::Parallel)
                .with_additional_queries(vec!["tokio scheduler".to_owned()]),
        )
        .await
        .unwrap();
    assert_eq!(search.results.len(), 1);

    let decided = client
        .decide(
            DecideCallOptions::new(
                "Apache-2.0 dual licensed crate.",
                sample_parallel_questions(),
            )
            .with_provider(DecideProvider::Parallel),
        )
        .await
        .unwrap();
    assert_eq!(decided.provider, "parallel");
    assert_eq!(decided.model, "fast");
    assert_eq!(decided.usage.unwrap().input_tokens, 42);
    assert!(
        decided
            .notes
            .iter()
            .any(|n| n.contains("https://docs.example.test/license"))
    );
    assert!(matches!(
        decided.answers.get("permissive"),
        Some(DecisionAnswer::Noul {
            probability: _,
            verdict: NoulVerdict::Yes,
            unsettled: _,
        })
    ));
    server.verify().await;
}

fn fast_research_poll() -> ResearchPollConfig {
    ResearchPollConfig::default()
        .with_poll_interval(Duration::from_millis(10))
        .with_timeout(Duration::from_secs(2))
}

async fn mount_exa_and_sonar_research_mocks(server: &MockServer) {
    Mock::given(method("POST"))
        .and(path("/agent/runs"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "run-exa-1",
            "object": "agent_run",
            "status": "queued",
            "createdAt": "2026-06-01T00:00:00Z",
            "output": { "text": "", "grounding": [] },
            "costDollars": { "total": 0.0, "search": 0.0, "agentCompute": 0.0, "emails": 0.0, "phoneNumbers": 0.0 },
            "usage": { "agentComputeUnits": 0.0, "emails": 0.0, "phoneNumbers": 0.0, "searches": 0.0 }
        })))
        .expect(1)
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/agent/runs/run-exa-1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "run-exa-1",
            "object": "agent_run",
            "status": "completed",
            "createdAt": "2026-06-01T00:00:00Z",
            "output": {
                "text": "Exa research brief.",
                "grounding": [{
                    "field": "text",
                    "citations": [{ "title": "Spec", "url": "https://docs.example.test/spec" }]
                }]
            },
            "costDollars": { "total": 0.05, "search": 0.02, "agentCompute": 0.03, "emails": 0.0, "phoneNumbers": 0.0 },
            "usage": { "agentComputeUnits": 1.0, "emails": 0.0, "phoneNumbers": 0.0, "searches": 1.0 }
        })))
        .expect(1)
        .mount(server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/async/sonar"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "sonar-req-1",
            "model": "sonar-deep-research",
            "created_at": 1_700_000_000,
            "status": "CREATED"
        })))
        .expect(1)
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1/async/sonar/sonar-req-1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "sonar-req-1",
            "model": "sonar-deep-research",
            "created_at": 1_700_000_000,
            "status": "COMPLETED",
            "response": {
                "id": "cmpl-1",
                "model": "sonar-deep-research",
                "created": 1_700_000_001,
                "choices": [{
                    "index": 0,
                    "message": { "role": "assistant", "content": "Deep Sonar report." },
                    "delta": { "role": "assistant", "content": "" }
                }],
                "citations": ["https://docs.example.test/sonar"]
            }
        })))
        .expect(1)
        .mount(server)
        .await;
}

#[tokio::test]
async fn exa_agent_and_perplexity_async_sonar_poll_to_completion() {
    let server = MockServer::start().await;
    mount_exa_and_sonar_research_mocks(&server).await;

    let client = LookupClient::builder()
        .config(Config::default())
        .keys(PaidKeys {
            exa: Some("exa-key".to_owned()),
            perplexity: Some("pplx-key".to_owned()),
            ..PaidKeys::default()
        })
        .search_endpoints(SearchEndpoints {
            exa: server.uri(),
            perplexity: server.uri(),
            ..SearchEndpoints::default()
        })
        .without_cache()
        .build()
        .unwrap();

    let exa_res = client
        .exa_agent_run(
            ExaAgentRunRequest::new("compare runtimes").with_poll(fast_research_poll()),
            PaidMode::Allowed,
        )
        .await
        .unwrap();
    assert_eq!(exa_res.content, "Exa research brief.");
    assert_eq!(exa_res.citations.len(), 1);
    assert_eq!(exa_res.cost_usd, Some(0.05));

    let sonar_res = client
        .perplexity_async_sonar(
            PerplexityAsyncSonarRequest::new("summarize RFC").with_poll(fast_research_poll()),
            PaidMode::Allowed,
        )
        .await
        .unwrap();
    assert_eq!(sonar_res.content, "Deep Sonar report.");
    assert_eq!(sonar_res.citations.len(), 1);
    assert_eq!(
        sonar_res.citations[0].url,
        "https://docs.example.test/sonar"
    );

    let denied = client
        .exa_agent_run(ExaAgentRunRequest::new("blocked"), PaidMode::Disabled)
        .await
        .unwrap_err();
    assert!(matches!(
        denied,
        ResearchError::PaidDisabled { provider: "exa" }
    ));
    server.verify().await;
}

async fn mount_parallel_research_mocks(server: &MockServer) {
    Mock::given(method("POST"))
        .and(path("/v1/tasks/runs"))
        .respond_with(ResponseTemplate::new(202).set_body_json(json!({
            "run_id": "task-run-1",
            "interaction_id": "int-1",
            "processor": "core",
            "status": "running",
            "is_active": true
        })))
        .expect(1)
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1/tasks/runs/task-run-1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "run_id": "task-run-1",
            "interaction_id": "int-1",
            "processor": "core",
            "status": "completed",
            "is_active": false
        })))
        .expect(1)
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1/tasks/runs/task-run-1/result"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "run": {
                "run_id": "task-run-1",
                "interaction_id": "int-1",
                "processor": "core",
                "status": "completed",
                "is_active": false
            },
            "output": {
                "type": "text",
                "content": "Parallel task output.",
                "basis": [{
                    "field": "output",
                    "reasoning": "Direct quote",
                    "citations": [{ "title": "Primary", "url": "https://docs.example.test/par", "excerpts": [] }]
                }]
            }
        })))
        .expect(1)
        .mount(server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/responses"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "resp-1",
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
                    "text": "Parallel response text.",
                    "annotations": [{
                        "type": "url_citation",
                        "title": "Ref",
                        "url": "https://docs.example.test/resp",
                        "start_index": 0,
                        "end_index": 10
                    }]
                }]
            }]
        })))
        .expect(1)
        .mount(server)
        .await;
}

#[tokio::test]
async fn parallel_tasks_and_responses_sdk_helpers_decode_outputs_and_citations() {
    let server = MockServer::start().await;
    mount_parallel_research_mocks(&server).await;

    let client = LookupClient::builder()
        .config(Config::default())
        .keys(PaidKeys {
            parallel: Some("par-key".to_owned()),
            ..PaidKeys::default()
        })
        .search_endpoints(SearchEndpoints {
            parallel: server.uri(),
            ..SearchEndpoints::default()
        })
        .without_cache()
        .build()
        .unwrap();

    let task_res = client
        .parallel_task_run(
            ParallelTaskRunRequest::new("audit crates").with_poll(fast_research_poll()),
            PaidMode::Allowed,
        )
        .await
        .unwrap();
    assert_eq!(task_res.content, "Parallel task output.");
    assert_eq!(task_res.citations.len(), 1);

    let resp_res = client
        .parallel_response(
            ParallelResponseRequest::new("quick summary"),
            PaidMode::Allowed,
        )
        .await
        .unwrap();
    assert_eq!(resp_res.content, "Parallel response text.");
    assert_eq!(resp_res.citations[0].url, "https://docs.example.test/resp");
    server.verify().await;
}
