//! Replay tests for Firecrawl `POST /scrape` and API-key redaction on error
//! responses.

use std::fmt::{Debug, Display};

use lookup_firecrawl_api::types::ScrapeAndExtractFromUrlResponse;
use lookup_firecrawl_api::{ApiKey, Client, Error, InvalidApiKey, types};
use reqwest::Client as HttpClient;
use rstest::rstest;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const KEY: &str = "fc-test-secret-key-456789";

#[derive(Clone, Copy)]
enum RedactSurface {
    Display,
    DebugError,
    DebugClient,
}

impl RedactSurface {
    fn render<E>(self, error: &Error<E>, client: &Client) -> String
    where
        Error<E>: Display + Debug,
    {
        match self {
            Self::Display => error.to_string(),
            Self::DebugError => format!("{error:?}"),
            Self::DebugClient => format!("{client:?}"),
        }
    }
}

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
        HttpClient::new(),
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
    let ScrapeAndExtractFromUrlResponse::ScrapeResponse(scrape) = response else {
        panic!("expected ScrapeResponse, got {response:?}");
    };
    assert_eq!(scrape.success, Some(true));
    assert!(
        scrape
            .data
            .unwrap()
            .markdown
            .unwrap()
            .starts_with("# Firecrawl Page\n")
    );

    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests[0].url.path(), "/scrape");
    assert_eq!(requests[0].url.query(), None);
    assert!(!String::from_utf8_lossy(&requests[0].body).contains(KEY));
}

#[rstest]
#[tokio::test]
async fn a_payment_error_leaves_the_key_out(
    #[values(
        RedactSurface::Display,
        RedactSurface::DebugError,
        RedactSurface::DebugClient
    )]
    surface: RedactSurface,
) {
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
    let text = surface.render(&error, &client);
    assert!(!text.contains(KEY), "the key leaked into {text}");
}

#[rstest]
#[tokio::test]
async fn bad_request_400_decodes_and_redacts_key(
    #[values(
        RedactSurface::Display,
        RedactSurface::DebugError,
        RedactSurface::DebugClient
    )]
    surface: RedactSurface,
) {
    let server = replaying("/scrape", 400, include_str!("fixtures/error-400.json")).await;
    let client_400 = client(&server).unwrap();
    let error_400 = client_400
        .scrape_and_extract_from_url()
        .body_map(|body| body.url("https://example.com/page"))
        .send()
        .await
        .unwrap_err();
    let Error::ErrorResponse(response_400) = &error_400 else {
        panic!("expected Firecrawl error envelope, got {error_400:?}");
    };
    assert_eq!(response_400.status(), 400);
    assert_eq!(response_400.code.as_deref(), Some("BAD_REQUEST"));
    let text = surface.render(&error_400, &client_400);
    assert!(!text.contains(KEY), "the key leaked into {text}");
}

#[rstest]
#[tokio::test]
async fn unauthorized_401_decodes_and_redacts_key(
    #[values(
        RedactSurface::Display,
        RedactSurface::DebugError,
        RedactSurface::DebugClient
    )]
    surface: RedactSurface,
) {
    let server_401 = replaying("/scrape", 401, include_str!("fixtures/error-401.json")).await;
    let client_401 = client(&server_401).unwrap();
    let error_401 = client_401
        .scrape_and_extract_from_url()
        .body_map(|body| body.url("https://example.com/page"))
        .send()
        .await
        .unwrap_err();
    let text = surface.render(&error_401, &client_401);
    assert!(!text.contains(KEY), "the key leaked into {text}");
    let Error::UnexpectedResponse(response_401) = error_401 else {
        panic!("expected UnexpectedResponse for undocumented 401, got {error_401:?}");
    };
    assert_eq!(response_401.status(), 401);
    let body_401: types::ScrapeErrorResponse = response_401.json().await.unwrap();
    assert_eq!(body_401.success, Some(false));
    assert_eq!(body_401.code, None);
    assert_eq!(
        body_401.error.as_deref(),
        Some("Unauthorized: Invalid token")
    );
}
