//! Replay tests for Firecrawl `POST /scrape` and API-key redaction on error
//! responses.

use lookup_firecrawl_api::{ApiKey, Client, Error, InvalidApiKey, types};
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const KEY: &str = "fc-test-secret-key-456789";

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
async fn scrape_deserializes_recorded_markdown_response() {
    let server = replaying("/scrape", 200, include_str!("fixtures/scrape.json")).await;
    let response = client(&server)
        .unwrap()
        .scrape_and_extract_from_url()
        .body_map(|body| body.url("https://example.com/page"))
        .send()
        .await
        .unwrap()
        .into_inner();
    let types::ScrapeAndExtractFromUrlResponse::ScrapeResponse(scrape) = response else {
        panic!("expected ScrapeResponse, got {response:?}");
    };
    assert_eq!(scrape.success, Some(true));
    assert!(
        scrape
            .data
            .unwrap()
            .markdown
            .unwrap()
            .contains("Firecrawl Page")
    );

    let requests = server.received_requests().await.unwrap();
    assert!(!requests[0].url.as_str().contains(KEY));
    assert!(!String::from_utf8_lossy(&requests[0].body).contains(KEY));
}

#[tokio::test]
async fn a_payment_error_leaves_the_key_out() {
    let body = r#"{"success":false,"error":"Insufficient credits","code":"insufficient_credits"}"#;
    let server = replaying("/scrape", 402, body).await;
    let client = client(&server).unwrap();
    let error = client
        .scrape_and_extract_from_url()
        .body_map(|body| body.url("https://example.com/page"))
        .send()
        .await
        .unwrap_err();

    let Error::ErrorResponse(response) = &error else {
        panic!("expected Firecrawl error envelope, got {error:?}");
    };
    assert_eq!(response.status(), 402);
    assert_eq!(response.code.as_deref(), Some("insufficient_credits"));
    for text in [
        error.to_string(),
        format!("{error:?}"),
        format!("{client:?}"),
    ] {
        assert!(!text.contains(KEY), "the key leaked into {text}");
    }
}

#[tokio::test]
async fn bad_request_400_and_unauthorized_401_decode_and_redact_key() {
    for (status, fixture, expected_code) in [
        (
            400,
            include_str!("fixtures/error-400.json"),
            Some("BAD_REQUEST"),
        ),
        (401, include_str!("fixtures/error-401.json"), None),
    ] {
        let server = replaying("/scrape", status, fixture).await;
        let client = client(&server).unwrap();
        let error = client
            .scrape_and_extract_from_url()
            .body_map(|body| body.url("https://example.com/page"))
            .send()
            .await
            .unwrap_err();

        let Error::ErrorResponse(response) = &error else {
            panic!("expected Firecrawl error envelope, got {error:?}");
        };
        assert_eq!(response.status(), status);
        assert_eq!(response.code.as_deref(), expected_code);
        for text in [
            error.to_string(),
            format!("{error:?}"),
            format!("{client:?}"),
        ] {
            assert!(!text.contains(KEY), "the key leaked into {text}");
        }
    }
}
