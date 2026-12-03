//! Each endpoint against a local server that replays a recorded Exa response,
//! and the key policy on a 401.
//!
//! The server answers only requests that carry the key in `x-api-key`, so
//! every passing test also proves the hook sends it.

use lookup_exa_api::{ApiKey, Client, Error, InvalidApiKey, types};
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const KEY: &str = "exa-test-key-123";

async fn replaying(route: &str, status: u16, body: &str) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(route))
        .and(header("x-api-key", KEY))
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
async fn search_returns_the_recorded_results() {
    let server = replaying("/search", 200, include_str!("fixtures/search.json")).await;
    let response = client(&server)
        .unwrap()
        .search()
        .body_map(|body| body.query("serde-saphyr crate"))
        .send()
        .await
        .unwrap()
        .into_inner();
    let types::SearchResponse::ResultsResponse(response) = response else {
        panic!("a search without outputSchema returns results, got {response:?}");
    };
    assert_eq!(response.results.len(), 10);

    let requests = server.received_requests().await.unwrap();
    assert!(!requests[0].url.as_str().contains(KEY));
    assert!(!String::from_utf8_lossy(&requests[0].body).contains(KEY));
}

#[tokio::test]
async fn get_contents_returns_the_recorded_page() {
    let server = replaying("/contents", 200, include_str!("fixtures/contents.json")).await;
    let url: types::ContentsRequestUrlsItem = "https://crates.io/crates/serde".parse().unwrap();
    let response = client(&server)
        .unwrap()
        .get_contents()
        .body_map(|body| body.urls(vec![url]))
        .send()
        .await
        .unwrap()
        .into_inner();
    assert_eq!(response.results.len(), 1);
}

#[tokio::test]
async fn answer_returns_the_recorded_citations() {
    let server = replaying("/answer", 200, include_str!("fixtures/answer.json")).await;
    let response = client(&server)
        .unwrap()
        .answer()
        .body_map(|body| body.query("In which year was RFC 9110, HTTP Semantics, published?"))
        .send()
        .await
        .unwrap()
        .into_inner();
    assert_eq!(response.citations.len(), 8);
}

#[tokio::test]
async fn an_unauthorized_error_leaves_the_key_out() {
    let body = r#"{"requestId":"req-1","error":"Invalid API key","tag":"INVALID_API_KEY"}"#;
    let server = replaying("/search", 401, body).await;
    let client = client(&server).unwrap();
    let error = client
        .search()
        .body_map(|body| body.query("rust"))
        .send()
        .await
        .unwrap_err();

    let Error::ErrorResponse(response) = &error else {
        panic!("a 401 is Exa's error envelope, got {error:?}");
    };
    assert_eq!(response.status(), 401);
    assert_eq!(response.tag, "INVALID_API_KEY");
    for text in [
        error.to_string(),
        format!("{error:?}"),
        format!("{client:?}"),
    ] {
        assert!(!text.contains(KEY), "the key leaked into {text}");
    }
}
