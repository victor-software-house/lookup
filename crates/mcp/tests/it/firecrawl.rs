//! Synthetic `.test` integration tests for MCP `search` with Firecrawl
//! Alexandria tool discovery.

use lookup_core::client::LookupClient;
use lookup_core::config::Config;
use lookup_core::paid_fetch::PaidKeys;
use lookup_core::search::SearchEndpoints;
use lookup_mcp::{LookupMcpServer, SearchToolParams};
use serde_json::json;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

#[tokio::test]
async fn mcp_search_firecrawl_returns_structured_alexandria_tools_and_markdown() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/search"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "success": true,
            "data": {
                "web": [{
                    "title": "Crate Docs",
                    "url": "https://docs.example.test/crate",
                    "description": "Reference documentation."
                }],
                "tools": [{
                    "provider": "crate-index",
                    "capability": "lookup_crate",
                    "description": "Inspect crate metadata",
                    "creditsCost": 0
                }]
            }
        })))
        .expect(1)
        .mount(&server)
        .await;

    let client = LookupClient::builder()
        .config(Config::default())
        .keys(PaidKeys {
            firecrawl: Some("fc_mcp_secret".to_owned()),
            ..PaidKeys::default()
        })
        .search_endpoints(SearchEndpoints {
            firecrawl: server.uri(),
            ..SearchEndpoints::default()
        })
        .without_cache()
        .build()
        .unwrap();
    let mcp = LookupMcpServer::new(client);

    let res = mcp
        .execute_search(SearchToolParams {
            query: "crate metadata".to_owned(),
            limit: Some(5),
            provider: Some("firecrawl".to_owned()),
            sources: vec!["web".to_owned(), "alexandria".to_owned()],
            categories: vec!["developer".to_owned()],
            lane: Some("instant".to_owned()),
            domain_tools: Some(true),
            ..SearchToolParams::default()
        })
        .await
        .unwrap();

    assert_ne!(res.is_error, Some(true));
    let structured = res.structured_content.expect("structured search content");
    assert_eq!(structured["tools"][0]["provider"], "crate-index");
    assert_eq!(structured["tools"][0]["capability"], "lookup_crate");
    let text = res
        .content
        .first()
        .and_then(|c| c.as_text())
        .map_or_default(|t| t.text.as_str());
    let tools_section = text
        .split_once("## Alexandria Tools")
        .map_or_default(|(_, rest)| format!("## Alexandria Tools{rest}"));
    insta::assert_snapshot!(
        tools_section,
        @"
    ## Alexandria Tools

    - `crate-index` / `lookup_crate`: Inspect crate metadata (0 credits)
    "
    );
}
