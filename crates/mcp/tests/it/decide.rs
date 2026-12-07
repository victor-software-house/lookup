//! MCP integration tests for `LKP-017`: `decide` tool (inline `state` and
//! retained `page_id`), `fetch` with `decide` (fresh URL and retained
//! `page_id`), and `search` with `decide`.

use indoc::indoc;
use lookup_core::client::{ClientBuildError, LookupClient};
use lookup_core::config::Config;
use lookup_core::decisions::DecideEndpoints;
use lookup_core::paid_fetch::PaidKeys;
use lookup_core::search::SearchEndpoints;
use lookup_mcp::{DecideToolParams, FetchToolParams, LookupMcpServer, SearchToolParams};
use serde_json::json;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const TS_KEY: &str = "mcp-ts-secret-key";

async fn mount_typesafe_mock(expected_calls: u64) -> MockServer {
    let ts_server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/systemone"))
        .and(header("authorization", format!("Bearer {TS_KEY}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "model": "jev-latest",
            "usage": { "input_tokens": 80, "output_tokens": 15 },
            "answers": {
                "oauth": { "type": "noul", "noul": 0.98 },
                "urgency": {
                    "type": "choice",
                    "choice": "high",
                    "confidence": 0.62,
                    "probabilities": { "high": 0.62, "low": 0.38 }
                }
            }
        })))
        .expect(expected_calls)
        .mount(&ts_server)
        .await;
    ts_server
}

fn build_mcp_server(ts_uri: &str) -> Result<LookupMcpServer, ClientBuildError> {
    let mut cfg = Config::default();
    cfg.http.allow_private_hosts = true;
    let client = LookupClient::builder()
        .config(cfg)
        .keys(PaidKeys {
            typesafe: Some(TS_KEY.to_owned()),
            ..PaidKeys::default()
        })
        .search_endpoints(SearchEndpoints {
            exa: ts_uri.to_owned(),
            perplexity: ts_uri.to_owned(),
            duckduckgo: ts_uri.to_owned(),
            ..SearchEndpoints::default()
        })
        .decide_endpoints(DecideEndpoints {
            typesafe: ts_uri.to_owned(),
            perplexity: ts_uri.to_owned(),
        })
        .without_cache()
        .build()?;
    Ok(LookupMcpServer::new(client))
}

#[tokio::test]
async fn mcp_decide_handles_inline_state_blank_page_id_and_invalid_params() {
    let ts_server = mount_typesafe_mock(2).await;
    let mcp = build_mcp_server(&ts_server.uri()).unwrap();
    let body = indoc! {"
        # API Migration Guide

        Legacy API keys expire on 2026-12-31. Migrate to OAuth 2.0 Bearer tokens.
    "};

    let inline = mcp
        .execute_decide(DecideToolParams {
            state: Some(body.to_owned()),
            page_id: None,
            questions: json!({
                "oauth": { "type": "noul", "instructions": "Does it require OAuth?" },
                "urgency": {
                    "type": "choice",
                    "criteria": { "high": "Deadline soon", "low": "No deadline" }
                }
            }),
            provider: None,
            model: None,
            timeout_secs: Some(10),
            no_paid: false,
            refresh: false,
        })
        .await
        .unwrap();
    assert_eq!(inline.is_error, Some(false));
    let inline_md = super::redact_telemetry_ms(inline.content[0].as_text().unwrap().text.as_str());
    insta::assert_snapshot!("mcp_decide_inline_markdown", inline_md);
    let inline_json = inline.structured_content.unwrap();
    assert_eq!(inline_json["answers"]["oauth"]["verdict"], json!("yes"));
    assert_eq!(inline_json["answers"]["oauth"]["unsettled"], json!(false));
    assert_eq!(inline_json["answers"]["urgency"]["unsettled"], json!(true));

    let blank_page_id = mcp
        .execute_decide(DecideToolParams {
            state: Some("Migration guide requires OAuth.".to_owned()),
            page_id: Some("   ".to_owned()),
            questions: json!(["oauth=Requires OAuth?"]),
            provider: None,
            model: None,
            timeout_secs: None,
            no_paid: false,
            refresh: false,
        })
        .await
        .unwrap();
    assert_eq!(blank_page_id.is_error, Some(false));
    assert_eq!(
        blank_page_id.structured_content.unwrap()["answers"]["oauth"]["verdict"],
        "yes"
    );

    let missing_source = mcp
        .execute_decide(DecideToolParams {
            state: None,
            page_id: None,
            questions: json!(["ok=Valid?"]),
            provider: None,
            model: None,
            timeout_secs: None,
            no_paid: false,
            refresh: false,
        })
        .await
        .unwrap_err();
    assert_eq!(
        missing_source.message,
        "provide exactly one of `state` or `page_id`"
    );
    ts_server.verify().await;
}

#[tokio::test]
async fn mcp_fetch_and_search_compose_decide_and_retain_page_id() {
    let origin = MockServer::start().await;
    let ts_server = mount_typesafe_mock(2).await;
    let body = indoc! {"
        # API Migration Guide

        Legacy API keys expire on 2026-12-31. Migrate to OAuth 2.0 Bearer tokens.
    "};
    Mock::given(method("GET"))
        .and(path("/migration"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(body.as_bytes().to_vec(), "text/markdown"),
        )
        .expect(1)
        .mount(&origin)
        .await;

    let mcp = build_mcp_server(&ts_server.uri()).unwrap();
    let fetched = mcp
        .execute_fetch(FetchToolParams {
            url: Some(format!("{}/migration", origin.uri())),
            length: Some(30),
            decide: vec![
                "oauth=Does it require OAuth?".to_owned(),
                "urgency=choice:high,low|Urgency?".to_owned(),
            ],
            ..FetchToolParams::default()
        })
        .await
        .unwrap();
    assert_eq!(fetched.is_error, Some(false));
    let fetched_md = fetched.content[0].as_text().unwrap().text.as_str();
    let fetched_json = fetched.structured_content.unwrap();
    let page_id = fetched_json["page_id"].as_str().unwrap().to_owned();
    let normalized_md = super::redact_telemetry_ms(
        &fetched_md
            .replace(&origin.uri(), "http://origin.test")
            .replace(&page_id, "<PAGE_ID>"),
    );
    insta::assert_snapshot!("mcp_fetch_with_decide_markdown", normalized_md);
    assert_eq!(fetched_json["decisions"]["oauth"]["verdict"], "yes");

    let by_page = mcp
        .execute_decide(DecideToolParams {
            state: None,
            page_id: Some(page_id),
            questions: json!(["oauth=Requires OAuth?"]),
            provider: None,
            model: None,
            timeout_secs: None,
            no_paid: false,
            refresh: false,
        })
        .await
        .unwrap();
    assert_eq!(by_page.is_error, Some(false));
    assert_eq!(
        by_page.structured_content.unwrap()["answers"]["oauth"]["verdict"],
        "yes"
    );

    let bad_provider = mcp
        .execute_search(SearchToolParams {
            query: "migration".to_owned(),
            limit: Some(5),
            include_domains: Vec::new(),
            exclude_domains: Vec::new(),
            since: None,
            search_type: None,
            additional_queries: Vec::new(),
            decisions: Vec::new(),
            decide: vec!["ok=Valid?".to_owned()],
            decide_provider: Some("unknown".to_owned()),
            provider: None,
            no_paid: true,
            refresh: false,
        })
        .await
        .unwrap_err();
    assert_eq!(
        bad_provider.message,
        "unknown decide provider `unknown` (expected one of: typesafe, perplexity)"
    );

    origin.verify().await;
    ts_server.verify().await;
}
