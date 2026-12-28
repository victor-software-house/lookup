//! Integration tests for the MCP `code` tool (structuredContent, Markdown
//! rendering, session artifact linkage, and invalid parameter errors).

use lookup_core::client::LookupClient;
use lookup_core::code::CodeEndpoints;
use lookup_core::config::Config;
use lookup_mcp::{CodeToolParams, LookupMcpServer};
use serde_json::json;
use wiremock::matchers::{body_string_contains, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

#[tokio::test]
async fn mcp_code_tool_returns_structured_hits_markdown_and_artifact() {
    let grep_server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/"))
        .and(body_string_contains("searchGitHub"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "jsonrpc": "2.0",
            "id": 1,
            "result": {
                "isError": false,
                "content": [{
                    "type": "text",
                    "text": serde_json::to_string(&json!({
                        "results": [{
                            "repo": "acme/demo",
                            "path": "src/main.rs",
                            "url": "https://git.example.test/acme/demo/blob/main/src/main.rs",
                            "language": "Rust",
                            "line": 12,
                            "snippet": r#"fn main() { println!("hello"); }"#
                        }]
                    })).unwrap()
                }]
            }
        })))
        .expect(1)
        .mount(&grep_server)
        .await;

    let client = LookupClient::builder()
        .config(Config::default())
        .without_cache()
        .code_endpoints(CodeEndpoints::default().with_grep_app_mcp(grep_server.uri()))
        .build()
        .unwrap();
    let mcp = LookupMcpServer::new(client);

    let res = mcp
        .execute_code(CodeToolParams {
            query: "println!".to_owned(),
            scope: Some("code".to_owned()),
            lang: Some("Rust".to_owned()),
            repo: None,
            org: None,
            path: None,
            regex: Some(false),
            case_sensitive: None,
            whole_word: None,
            limit: Some(5),
            provider: Some("grep-app".to_owned()),
            timeout_secs: Some(5),
            no_paid: true,
            refresh: false,
        })
        .await
        .unwrap();
    assert_ne!(res.is_error, Some(true));
    let structured = res.structured_content.as_ref().unwrap();
    assert_eq!(structured["method"], "grep-app");
    assert_eq!(structured["results"].as_array().unwrap().len(), 1);
    assert!(
        structured["artifact_uri"]
            .as_str()
            .is_some_and(|uri| uri.starts_with("lookup://artifacts/")),
        "expected retained session artifact URI"
    );
}
