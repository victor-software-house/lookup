//! Integration tests for MCP `extract` (Firecrawl `/extract`) and `research`
//! (Exa `/agent/runs`, Perplexity `/v1/async/sonar`, Parallel `/v1/tasks/runs`,
//! and Parallel `/v1/responses`) tools.

use std::time::Duration;

use lookup_core::{
    client::LookupClient,
    config::{Config, FirecrawlConfig},
    paid_fetch::{PaidEndpoints, PaidKeys},
    search::SearchEndpoints,
};
use lookup_mcp::{ExtractToolParams, LookupMcpServer, ResearchToolParams};
use serde_json::json;
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{method, path},
};

#[tokio::test]
async fn mcp_extract_polls_firecrawl_and_records_artifact() {
    let srv = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/extract"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "success": true,
            "id": "ext-mcp-1"
        })))
        .mount(&srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/extract/ext-mcp-1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "success": true,
            "status": "completed",
            "data": { "plan": "pro", "price_usd": 49 },
            "tokensUsed": 210
        })))
        .mount(&srv)
        .await;

    let cfg = Config {
        firecrawl: FirecrawlConfig::default()
            .with_batch_poll_interval(Duration::from_millis(10))
            .with_batch_timeout(Duration::from_secs(5)),
        ..Config::default()
    };
    let client = LookupClient::builder()
        .config(cfg)
        .keys(PaidKeys {
            firecrawl: Some("fc-test-secret".to_owned()),
            ..PaidKeys::default()
        })
        .paid_endpoints(PaidEndpoints {
            firecrawl: srv.uri(),
            ..PaidEndpoints::default()
        })
        .without_cache()
        .build()
        .unwrap();
    let mcp = LookupMcpServer::new(client);

    let res = mcp
        .execute_extract(ExtractToolParams {
            urls: vec!["https://pricing.example.test".to_owned()],
            prompt: Some("Extract plan and price".to_owned()),
            schema: Some(r#"{"type":"object","properties":{"plan":{"type":"string"}}}"#.to_owned()),
            timeout_secs: Some(5),
            no_paid: false,
        })
        .await
        .unwrap();
    assert_ne!(res.is_error, Some(true));
    let structured = res.structured_content.unwrap();
    assert_eq!(structured["job_id"], "ext-mcp-1");
    assert_eq!(structured["extracted"]["plan"], "pro");
    assert_eq!(structured["tokens_used"], 210);
    assert!(
        structured["artifact_uri"]
            .as_str()
            .is_some_and(|u| u.starts_with("lookup://artifacts/"))
    );

    // Invalid empty URLs returns an MCP invalid_params error.
    let err = mcp
        .execute_extract(ExtractToolParams {
            urls: Vec::new(),
            ..ExtractToolParams::default()
        })
        .await
        .unwrap_err();
    assert!(err.message.contains("urls"));
}

async fn mount_research_mocks(srv: &MockServer) {
    Mock::given(method("POST"))
        .and(path("/agent/runs"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "exa-run-1",
            "object": "agent_run",
            "status": "completed",
            "createdAt": "2026-06-01T00:00:00Z",
            "output": {
                "text": "Exa research synthesis.",
                "grounding": [{
                    "field": "text",
                    "citations": [{ "title": "Spec", "url": "https://docs.example.test/spec" }]
                }]
            },
            "costDollars": { "total": 0.05, "search": 0.02, "agentCompute": 0.03, "emails": 0.0, "phoneNumbers": 0.0 },
            "usage": { "agentComputeUnits": 1.0, "emails": 0.0, "phoneNumbers": 0.0, "searches": 1.0 }
        })))
        .mount(srv)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/async/sonar"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "pplx-run-1",
            "model": "sonar-deep-research",
            "created_at": 1_700_000_000,
            "status": "COMPLETED",
            "response": {
                "id": "cmpl-1",
                "model": "sonar-deep-research",
                "created": 1_700_000_001,
                "choices": [{
                    "index": 0,
                    "message": { "role": "assistant", "content": "Perplexity async brief." },
                    "delta": { "role": "assistant", "content": "" }
                }],
                "citations": ["https://docs.example.test/async"]
            }
        })))
        .mount(srv)
        .await;
    mount_parallel_research_mocks(srv).await;
}

async fn mount_parallel_research_mocks(srv: &MockServer) {
    Mock::given(method("POST"))
        .and(path("/v1/tasks/runs"))
        .respond_with(ResponseTemplate::new(202).set_body_json(json!({
            "run_id": "par-task-1",
            "interaction_id": "int-1",
            "status": "completed",
            "processor": "core",
            "is_active": false
        })))
        .mount(srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1/tasks/runs/par-task-1/result"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "run": {
                "run_id": "par-task-1",
                "interaction_id": "int-1",
                "status": "completed",
                "processor": "core",
                "is_active": false
            },
            "output": {
                "type": "text",
                "content": "Parallel task output.",
                "basis": []
            }
        })))
        .mount(srv)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/responses"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "par-resp-1",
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
                    "text": "Parallel response output.",
                    "annotations": []
                }]
            }]
        })))
        .mount(srv)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1beta/findall/runs"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "findall_id": "par-fa-1",
            "generator": "core",
            "status": {
                "status": "completed",
                "is_active": false,
                "metrics": { "generated_candidates_count": 1, "matched_candidates_count": 1 }
            }
        })))
        .mount(srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1beta/findall/runs/par-fa-1/result"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "run": {
                "findall_id": "par-fa-1",
                "generator": "core",
                "status": {
                    "status": "completed",
                    "is_active": false,
                    "metrics": { "generated_candidates_count": 1, "matched_candidates_count": 1 }
                }
            },
            "candidates": [{
                "candidate_id": "c-1",
                "name": "Example Crate",
                "url": "https://crates.example.test/example",
                "description": "Fast crate",
                "match_status": "matched"
            }]
        })))
        .mount(srv)
        .await;
}

#[tokio::test]
async fn mcp_research_executes_exa_perplexity_and_parallel_modes() {
    let srv = MockServer::start().await;
    mount_research_mocks(&srv).await;

    let client = LookupClient::builder()
        .keys(PaidKeys {
            exa: Some("exa-secret".to_owned()),
            perplexity: Some("pplx-secret".to_owned()),
            parallel: Some("par-secret".to_owned()),
            ..PaidKeys::default()
        })
        .search_endpoints(SearchEndpoints {
            exa: srv.uri(),
            perplexity: srv.uri(),
            parallel: srv.uri(),
            ..SearchEndpoints::default()
        })
        .without_cache()
        .build()
        .unwrap();
    let mcp = LookupMcpServer::new(client);

    let exa_res = mcp
        .execute_research(ResearchToolParams {
            query: "Compare async runtimes".to_owned(),
            provider: Some("exa".to_owned()),
            effort: Some("low".to_owned()),
            poll_interval_ms: Some(10),
            timeout_secs: Some(5),
            ..ResearchToolParams::default()
        })
        .await
        .unwrap();
    assert_eq!(exa_res.structured_content.unwrap()["mode"], "agent");

    let pplx_res = mcp
        .execute_research(ResearchToolParams {
            query: "Compare async runtimes".to_owned(),
            provider: Some("perplexity".to_owned()),
            poll_interval_ms: Some(10),
            timeout_secs: Some(5),
            ..ResearchToolParams::default()
        })
        .await
        .unwrap();
    assert_eq!(pplx_res.structured_content.unwrap()["mode"], "async-sonar");

    let par_task = mcp
        .execute_research(ResearchToolParams {
            query: "Compare async runtimes".to_owned(),
            provider: Some("parallel".to_owned()),
            mode: Some("task".to_owned()),
            poll_interval_ms: Some(10),
            timeout_secs: Some(5),
            ..ResearchToolParams::default()
        })
        .await
        .unwrap();
    assert_ne!(
        par_task.is_error,
        Some(true),
        "par_task error: {:?}",
        par_task.content
    );
    assert_eq!(par_task.structured_content.unwrap()["mode"], "task");

    let par_resp = mcp
        .execute_research(ResearchToolParams {
            query: "Compare async runtimes".to_owned(),
            provider: Some("parallel".to_owned()),
            mode: Some("response".to_owned()),
            timeout_secs: Some(5),
            ..ResearchToolParams::default()
        })
        .await
        .unwrap();
    assert_eq!(par_resp.structured_content.unwrap()["mode"], "response");

    let par_findall = mcp
        .execute_research(ResearchToolParams {
            query: "Find Rust HTTP crates".to_owned(),
            provider: Some("parallel".to_owned()),
            mode: Some("findall".to_owned()),
            candidate_category: Some("crate".to_owned()),
            match_conditions: vec!["rust: Written in Rust".to_owned()],
            match_limit: Some(10),
            poll_interval_ms: Some(10),
            timeout_secs: Some(5),
            ..ResearchToolParams::default()
        })
        .await
        .unwrap();
    assert_ne!(
        par_findall.is_error,
        Some(true),
        "par_findall error: {:?}",
        par_findall.content
    );
    assert_eq!(par_findall.structured_content.unwrap()["mode"], "findall");
}
