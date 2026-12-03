//! Replay tests for Perplexity `/search`, `/v1/context`, `/v1/agent`, and
//! API-key redaction on error responses.

use lookup_perplexity_api::{ApiKey, Client, Error, InvalidApiKey, types};
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const KEY: &str = "pplx-test-secret-key-987654";

async fn replaying(route: &str, status: u16, body: &str) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(route))
        .and(header("authorization", format!("Bearer {KEY}")))
        .respond_with(ResponseTemplate::new(status).set_body_raw(body, "application/json"))
        .mount(&server)
        .await;
    server
}

fn client(server: &MockServer) -> Result<Client, InvalidApiKey> {
    Ok(Client::new_with_client(
        &server.uri(),
        reqwest::Client::new(),
        ApiKey::new(KEY)?,
    ))
}

#[tokio::test]
async fn search_deserializes_recorded_response_and_sends_bearer_header() {
    let server = replaying("/search", 200, include_str!("fixtures/search.json")).await;
    let query: types::QueryString = "serde-saphyr crate".parse().unwrap();
    let response = client(&server)
        .unwrap()
        .search_search_post()
        .body_map(|body| {
            body.query(types::Query::String(query))
                .search_type(types::ApiSearchRequestSearchType::Fast)
        })
        .send()
        .await
        .unwrap()
        .into_inner();
    assert_eq!(response.results.len(), 1);
    assert_eq!(
        response.results[0].url,
        "https://crates.io/crates/serde-saphyr"
    );

    let requests = server.received_requests().await.unwrap();
    assert!(!requests[0].url.as_str().contains(KEY));
    assert!(!String::from_utf8_lossy(&requests[0].body).contains(KEY));
}

#[tokio::test]
async fn context_deserializes_recorded_markdown_response() {
    let server = replaying("/v1/context", 200, include_str!("fixtures/context.json")).await;
    let response = client(&server)
        .unwrap()
        .context()
        .body_map(|body| body.urls(vec!["https://example.com/docs".to_owned()]))
        .send()
        .await
        .unwrap()
        .into_inner();
    assert_eq!(response.results.len(), 1);
    assert_eq!(
        response.results[0].status.type_,
        types::ContextStatusType::Ok
    );
    assert!(
        response.results[0]
            .markdown
            .as_deref()
            .unwrap()
            .contains("Example Docs")
    );
}

#[tokio::test]
async fn create_agent_deserializes_recorded_response() {
    let server = replaying("/v1/agent", 200, include_str!("fixtures/agent.json")).await;
    let response = client(&server)
        .unwrap()
        .create_agent()
        .body_map(|body| {
            body.effort(Some("fast".to_owned()))
                .input(types::Input::StringInput(
                    "When was RFC 9110 published?".to_owned(),
                ))
        })
        .send()
        .await
        .unwrap()
        .into_inner();
    assert_eq!(response.status, types::Status::Completed);
    assert_eq!(response.effort.as_deref(), Some("fast@2026-11-11.0"));
    assert_eq!(response.output.len(), 2);
}

#[tokio::test]
async fn an_unauthorized_error_leaves_the_key_out() {
    let body = r#"{"error":{"code":401,"message":"Invalid API key","type":"invalid_api_key"}}"#;
    let server = replaying("/search", 401, body).await;
    let client = client(&server).unwrap();
    let query: types::QueryString = "rust".parse().unwrap();
    let error = client
        .search_search_post()
        .body_map(|body| body.query(types::Query::String(query)))
        .send()
        .await
        .unwrap_err();

    let Error::ErrorResponse(response) = &error else {
        panic!("expected Perplexity error envelope, got {error:?}");
    };
    assert_eq!(response.status(), 401);
    for text in [
        error.to_string(),
        format!("{error:?}"),
        format!("{client:?}"),
    ] {
        assert!(!text.contains(KEY), "the key leaked into {text}");
    }
}
