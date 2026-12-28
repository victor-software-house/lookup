//! Integration tests for MCP `pkg` and `docs` tools.

use std::sync::Arc;

use lookup_core::client::LookupClient;
use lookup_core::config::SecretsConfig;
use lookup_core::credentials::SecretBroker;
use lookup_core::docs::DocsEndpoints;
use lookup_core::pkg::PkgEndpoints;
use lookup_mcp::{DocsToolParams, LookupMcpServer, PkgToolParams};
use serde_json::json;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

#[tokio::test]
async fn mcp_pkg_and_docs_tools_return_structured_content_and_artifacts() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/crates"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "crates": [{
                "name": "acme-kit",
                "description": "Synthetic Rust toolkit",
                "max_stable_version": "0.3.1",
                "downloads": 900
            }]
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/crate/acme-kit/latest/json"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "crate_version": "0.3.1",
            "index": {
                "1": {
                    "name": "Client",
                    "docs": "Main synthetic client entry point.",
                    "inner": { "struct": {} }
                }
            }
        })))
        .mount(&server)
        .await;

    let broker = Arc::new(SecretBroker::new(&SecretsConfig::default()).without_process_env());
    let client = LookupClient::builder()
        .secret_broker(broker)
        .pkg_endpoints(PkgEndpoints::default().with_crates_io(server.uri()))
        .docs_endpoints(DocsEndpoints::default().with_docs_rs(server.uri()))
        .without_cache()
        .build()
        .unwrap();
    let mcp = LookupMcpServer::new(client);

    let pkg_res = mcp
        .execute_pkg(PkgToolParams {
            query: "acme-kit".to_owned(),
            ecosystem: Some("cargo".to_owned()),
            ..PkgToolParams::default()
        })
        .await
        .unwrap();
    assert_ne!(pkg_res.is_error, Some(true));
    let pkg_structured = pkg_res.structured_content.unwrap();
    assert_eq!(pkg_structured["method"], "crates-io");
    assert_eq!(pkg_structured["results"][0]["name"], "acme-kit");
    assert!(pkg_structured["artifact_uri"].is_string());

    let docs_res = mcp
        .execute_docs(DocsToolParams {
            query: "acme-kit".to_owned(),
            topic: Some("client".to_owned()),
            provider: Some("docs-rs".to_owned()),
            ..DocsToolParams::default()
        })
        .await
        .unwrap();
    assert_ne!(docs_res.is_error, Some(true));
    let docs_structured = docs_res.structured_content.unwrap();
    assert_eq!(docs_structured["method"], "docs-rs");
    assert_eq!(docs_structured["results"][0]["title"], "Client");
    assert!(docs_structured["artifact_uri"].is_string());
}
