//! Each endpoint against a local server that replays synthetic Exa fixtures,
//! and the key policy on a 401.
//!
//! The server answers only requests that carry the key in `x-api-key`, so
//! every passing test also proves the credential hook sends it.

use std::fmt::{Debug, Display};

use insta::assert_snapshot;
use lookup_exa_api::client::{AnswerParams, GetContentsParams, SearchError, SearchParams};
use lookup_exa_api::types::{AnswerRequest, ContentsRequest, SearchRequest, SearchResponse};
use lookup_exa_api::{ApiKey, Client, Error, InvalidApiKey};
use reqwest::Client as HttpClient;
use rstest::rstest;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const KEY: &str = "exa-test-key-123";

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
        .and(header("x-api-key", KEY))
        .respond_with(ResponseTemplate::new(status).set_body_raw(body, "application/json"))
        .mount(&server)
        .await;
    server
}

fn client(server: &MockServer) -> Result<Client, InvalidApiKey> {
    Ok(Client::new_with_client(
        server.uri(),
        HttpClient::new(),
        ApiKey::new(KEY)?,
    ))
}

#[tokio::test]
async fn search_returns_the_recorded_results() {
    let server = replaying("/search", 200, include_str!("fixtures/search.json")).await;
    let response = client(&server)
        .unwrap()
        .search(SearchParams {
            body: SearchRequest {
                query: "widget crate".to_owned(),
                ..SearchRequest::default()
            },
        })
        .send()
        .await
        .unwrap()
        .into_value();
    let SearchResponse::SearchResultsResponse(response) = response else {
        panic!("a search without outputSchema returns results, got {response:?}");
    };
    assert_eq!(response.results.len(), 3);

    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests[0].url.path(), "/search");
    assert_eq!(requests[0].url.query(), None);
    assert!(!String::from_utf8_lossy(&requests[0].body).contains(KEY));
}

#[tokio::test]
async fn get_contents_returns_the_recorded_page() {
    let server = replaying("/contents", 200, include_str!("fixtures/contents.json")).await;
    let response = client(&server)
        .unwrap()
        .get_contents(GetContentsParams {
            body: ContentsRequest {
                urls: Some(vec!["https://pkg.acme.test/crates/widget".to_owned()]),
                ..ContentsRequest::default()
            },
        })
        .send()
        .await
        .unwrap()
        .into_value();
    assert_eq!(response.results.unwrap().len(), 1);
    let statuses = response.statuses.unwrap();
    assert_eq!(statuses.len(), 2);
    assert_eq!(
        statuses[1].error.as_ref().and_then(|e| e.tag.as_deref()),
        Some("CRAWL_UNKNOWN_ERROR")
    );
}

#[tokio::test]
async fn search_synthesis_deserializes_deep_output_and_grounding() {
    let server = replaying(
        "/search",
        200,
        include_str!("fixtures/search-synthesis.json"),
    )
    .await;
    let response = client(&server)
        .unwrap()
        .search(SearchParams {
            body: SearchRequest {
                query: "workspace lints".to_owned(),
                ..SearchRequest::default()
            },
        })
        .send()
        .await
        .unwrap()
        .into_value();
    let SearchResponse::SearchSynthesisResponse(response) = response else {
        panic!("expected SearchSynthesisResponse, got {response:?}");
    };
    assert_eq!(response.results.len(), 3);
    assert!(!response.output.grounding.is_empty());
    assert!(response.cost_dollars.is_some());
}

#[tokio::test]
async fn search_decisions_deserializes_mixed_answers_warnings_and_notices() {
    let server = replaying(
        "/search",
        200,
        include_str!("fixtures/search-decisions.json"),
    )
    .await;
    let response = client(&server)
        .unwrap()
        .search(SearchParams {
            body: SearchRequest {
                query: "workspace lints".to_owned(),
                ..SearchRequest::default()
            },
        })
        .send()
        .await
        .unwrap()
        .into_value();
    let SearchResponse::SearchResultsResponse(response) = response else {
        panic!("expected SearchResultsResponse, got {response:?}");
    };
    let decisions = response.decisions.expect("expected decisions output");
    assert_eq!(decisions.answers.len(), 3);
    assert_eq!(response.warnings.unwrap_or_default().len(), 1);
    assert_eq!(response.notices.unwrap_or_default().len(), 1);
}

#[tokio::test]
async fn answer_returns_the_recorded_citations() {
    let server = replaying("/answer", 200, include_str!("fixtures/answer.json")).await;
    let response = client(&server)
        .unwrap()
        .answer(AnswerParams {
            body: AnswerRequest {
                query: "In which year was Spec 4201 published?".to_owned(),
                ..AnswerRequest::default()
            },
        })
        .send()
        .await
        .unwrap()
        .into_value();
    assert_eq!(response.citations.unwrap_or_default().len(), 3);
}

#[tokio::test]
async fn answer_ignores_malformed_or_duplicate_informational_headers() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/answer"))
        .and(header("x-api-key", KEY))
        .respond_with(
            ResponseTemplate::new(200)
                .append_header("x-exa-queue-ms", "not-a-number")
                .append_header("x-request-id", "req-1")
                .append_header("x-request-id", "req-2")
                .set_body_raw(include_str!("fixtures/answer.json"), "application/json"),
        )
        .mount(&server)
        .await;
    let response = client(&server)
        .unwrap()
        .answer(AnswerParams {
            body: AnswerRequest {
                query: "In which year was Spec 4201 published?".to_owned(),
                ..AnswerRequest::default()
            },
        })
        .send()
        .await
        .unwrap()
        .into_value();
    assert_eq!(response.citations.unwrap_or_default().len(), 3);
}

#[rstest]
#[tokio::test]
async fn an_unauthorized_error_leaves_the_key_out(
    #[values(
        RedactSurface::Display,
        RedactSurface::DebugError,
        RedactSurface::DebugClient
    )]
    surface: RedactSurface,
) {
    let server = replaying("/search", 401, include_str!("fixtures/error-401.json")).await;
    let client = client(&server).unwrap();
    let error = client
        .search(SearchParams {
            body: SearchRequest {
                query: "rust".to_owned(),
                ..SearchRequest::default()
            },
        })
        .send()
        .await
        .unwrap_err();

    let Error::Declared(response) = &error else {
        panic!("a 401 is Exa's error envelope, got {error:?}");
    };
    assert_eq!(response.status(), 401);
    let SearchError::Unauthorized(unauth) = response.value() else {
        panic!("expected Unauthorized variant, got {:?}", response.value());
    };
    assert_eq!(unauth.tag, "INVALID_API_KEY");
    let text = surface.render(&error, &client);
    assert!(!text.contains(KEY), "the key leaked into {text}");
}

#[test]
fn api_key_debug_redacts_and_invalid_key_display_is_stable() {
    let key = ApiKey::new(KEY).unwrap();
    assert_snapshot!(format!("{key:?}"), @"ApiKey(..)");
    let err = ApiKey::new(&format!("bad{}key", '\n')).unwrap_err();
    assert_snapshot!(
        err.to_string(),
        @"the Exa API key holds a character an HTTP header cannot carry"
    );
}
