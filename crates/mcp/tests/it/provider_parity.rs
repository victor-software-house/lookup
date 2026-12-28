//! Integration tests for MCP provider parity (`search` filters/schema,
//! `decide` with `parallel`, and `fetch` with Perplexity `context_criteria`).

use indoc::indoc;
use lookup_core::client::LookupClient;
use lookup_core::config::{Config, HttpConfig};
use lookup_core::decisions::DecideEndpoints;
use lookup_core::paid_fetch::{PaidEndpoints, PaidKeys};
use lookup_core::search::SearchEndpoints;
use lookup_mcp::{DecideToolParams, FetchToolParams, LookupMcpServer, SearchToolParams};
use serde_json::json;
use wiremock::matchers::{body_partial_json, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

async fn mount_mcp_parity_mocks(server: &MockServer) {
    Mock::given(method("POST"))
        .and(path("/search"))
        .and(body_partial_json(json!({
            "search_before_date_filter": "6/30/2026",
            "search_recency_filter": "month",
            "search_language_filter": ["en"],
            "country": "US"
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "mcp-search-1",
            "results": [{
                "title": "MCP Parity Hit",
                "url": "https://docs.example.test/mcp-parity",
                "snippet": "Matched with recency and language filters."
            }]
        })))
        .expect(1)
        .mount(server)
        .await;

    Mock::given(method("POST"))
        .and(path("/v1/decisions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "decision_id": "mcp-dec-1",
            "mode": "fast",
            "answers": {
                "ready": { "type": "noul", "noul": 0.95 }
            },
            "citations": [],
            "usage": { "input_tokens": 12, "output_tokens": 4 }
        })))
        .expect(1)
        .mount(server)
        .await;

    Mock::given(method("POST"))
        .and(path("/v1/context"))
        .and(body_partial_json(json!({
            "criteria": {
                "public": {
                    "type": "noul",
                    "instructions": "Is the API public?"
                }
            }
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "request_id": "mcp-ctx-1",
            "results": [{
                "url": "https://docs.example.test/public",
                "status": { "type": "ok" },
                "markdown": indoc! {"
                    # Public API

                    Open documentation.
                "},
                "criteria": {
                    "public": { "type": "noul", "noul": 0.92 }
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
async fn mcp_search_decide_and_fetch_forward_provider_parity_fields() {
    let server = MockServer::start().await;
    mount_mcp_parity_mocks(&server).await;

    let client = LookupClient::builder()
        .config(Config::default().with_http(HttpConfig::with_allow_private_hosts))
        .keys(PaidKeys {
            perplexity: Some("mcp-pplx-key".to_owned()),
            parallel: Some("mcp-par-key".to_owned()),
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
        .decide_endpoints(DecideEndpoints {
            parallel: server.uri(),
            ..DecideEndpoints::default()
        })
        .without_cache()
        .build()
        .unwrap();
    let mcp = LookupMcpServer::new(client);

    let search = mcp
        .execute_search(SearchToolParams {
            query: "rust parity".to_owned(),
            provider: Some("perplexity".to_owned()),
            until: Some("2026-06-30".to_owned()),
            recency: Some("month".to_owned()),
            languages: vec!["en".to_owned()],
            country: Some("US".to_owned()),
            ..SearchToolParams::default()
        })
        .await
        .unwrap();
    assert_eq!(search.is_error, Some(false));

    let decided = mcp
        .execute_decide(DecideToolParams {
            state: Some("Ready for release.".to_owned()),
            page_id: None,
            questions: json!(["ready=Is this ready?"]),
            provider: Some("parallel".to_owned()),
            model: None,
            timeout_secs: None,
            no_paid: false,
            refresh: false,
        })
        .await
        .unwrap();
    assert_eq!(decided.is_error, Some(false));
    assert_eq!(decided.structured_content.unwrap()["provider"], "parallel");

    let fetched = mcp
        .execute_fetch(FetchToolParams {
            url: Some("https://docs.example.test/public".to_owned()),
            provider: Some("perplexity".to_owned()),
            context_criteria: vec!["public=Is the API public?".to_owned()],
            ..FetchToolParams::default()
        })
        .await
        .unwrap();
    assert_eq!(fetched.is_error, Some(false));
    assert_eq!(
        fetched.structured_content.unwrap()["decisions"]["public"]["verdict"],
        "yes"
    );
    server.verify().await;
}
