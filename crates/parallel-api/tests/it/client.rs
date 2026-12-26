//! Replay tests for Parallel `/v1/search`, `/v1/extract`, `x-api-key`
//! authentication, forward-compatible warning types, error decoding, and key
//! redaction.

use std::fmt::{Debug, Display};

use jiff::civil::Date;
use lookup_parallel_api::client::{
    ExtractV1ExtractPostParams, V1SearchV1SearchPostError, V1SearchV1SearchPostParams,
};
use lookup_parallel_api::types::{
    AdvancedExtractSettings, AdvancedExtractSettingsFullContent, AdvancedSearchSettings,
    FetchPolicy, SourcePolicy, V1ExtractRequest, V1SearchRequest, V1SearchRequestMode0,
};
use lookup_parallel_api::{ApiKey, Client, Error, InvalidApiKey};
use reqwest::Client as HttpClient;
use rstest::rstest;
use serde_json::json;
use wiremock::matchers::{body_json, header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const KEY: &str = "parallel-test-secret-key-987654";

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

fn client(server: &MockServer) -> Result<Client, InvalidApiKey> {
    Ok(Client::new_with_client(
        server.uri(),
        HttpClient::new(),
        ApiKey::new(KEY)?,
    ))
}

#[tokio::test]
async fn search_sends_minimal_body_with_x_api_key_and_decodes_results_and_warnings() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/search"))
        .and(header("x-api-key", KEY))
        .and(body_json(json!({
            "objective": "Acme 2.4 release notes",
            "search_queries": ["Acme 2.4 release notes"],
            "mode": "fast",
            "advanced_settings": {
                "max_results": 5,
                "source_policy": {
                    "include_domains": ["acme.test"],
                    "exclude_domains": ["spam.example"],
                    "after_date": "2026-11-01"
                },
                "fetch_policy": {
                    "max_age_seconds": 600
                }
            }
        })))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw(include_str!("fixtures/search.json"), "application/json"),
        )
        .mount(&server)
        .await;

    let response = client(&server)
        .unwrap()
        .v1_search_v1_search_post(V1SearchV1SearchPostParams {
            body: V1SearchRequest {
                objective: Some("Acme 2.4 release notes".to_owned()),
                search_queries: vec!["Acme 2.4 release notes".to_owned()],
                mode: Some(V1SearchRequestMode0::Fast),
                advanced_settings: Some(AdvancedSearchSettings {
                    max_results: Some(5),
                    source_policy: Some(SourcePolicy {
                        include_domains: Some(vec!["acme.test".to_owned()]),
                        exclude_domains: Some(vec!["spam.example".to_owned()]),
                        after_date: Some("2026-11-01".parse::<Date>().unwrap()),
                    }),
                    fetch_policy: Some(FetchPolicy {
                        max_age_seconds: Some(600),
                        ..FetchPolicy::default()
                    }),
                    ..AdvancedSearchSettings::default()
                }),
                ..V1SearchRequest::default()
            },
        })
        .send()
        .await
        .unwrap()
        .into_value();

    assert_eq!(response.results.len(), 2);
    assert_eq!(
        response.results[0].title.as_deref(),
        Some("Announcing Acme 2.4.0 | Acme Blog")
    );
    assert_eq!(
        response.results[0].publish_date.as_deref(),
        Some("2026-11-12")
    );
    assert_eq!(response.results[1].publish_date, None);
    let warnings = response.warnings.unwrap();
    assert_eq!(warnings.len(), 1);
    assert_eq!(warnings[0].type_.as_str(), "future_warning_kind");
}

#[tokio::test]
async fn extract_requests_full_content_and_decodes_markdown_and_excerpts() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/extract"))
        .and(header("x-api-key", KEY))
        .and(body_json(json!({
            "urls": ["https://forum.acme.test/item?id=42000001"],
            "objective": "Summarize workspace lint feedback",
            "advanced_settings": {
                "full_content": true
            }
        })))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw(include_str!("fixtures/extract.json"), "application/json"),
        )
        .mount(&server)
        .await;

    let response = client(&server)
        .unwrap()
        .extract_v1_extract_post(ExtractV1ExtractPostParams {
            body: V1ExtractRequest {
                urls: vec!["https://forum.acme.test/item?id=42000001".to_owned()],
                objective: Some("Summarize workspace lint feedback".to_owned()),
                advanced_settings: Some(AdvancedExtractSettings {
                    full_content: Some(AdvancedExtractSettingsFullContent::Boolean(Box::new(true))),
                    ..AdvancedExtractSettings::default()
                }),
                ..V1ExtractRequest::default()
            },
        })
        .send()
        .await
        .unwrap()
        .into_value();

    assert!(response.errors.is_empty());
    assert_eq!(response.results.len(), 1);
    let item = &response.results[0];
    assert!(
        item.full_content
            .as_deref()
            .unwrap()
            .contains("bob: Same here")
    );
    assert_eq!(item.excerpts.len(), 1);
}

#[rstest]
#[tokio::test]
async fn validation_error_422_exposes_typed_body_and_redacts_key(
    #[values(
        RedactSurface::Display,
        RedactSurface::DebugError,
        RedactSurface::DebugClient
    )]
    surface: RedactSurface,
) {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/search"))
        .and(header("x-api-key", KEY))
        .respond_with(
            ResponseTemplate::new(422)
                .set_body_raw(include_str!("fixtures/error.json"), "application/json"),
        )
        .mount(&server)
        .await;

    let client = client(&server).unwrap();
    let error = client
        .v1_search_v1_search_post(V1SearchV1SearchPostParams {
            body: V1SearchRequest {
                search_queries: vec!["rust".to_owned()],
                ..V1SearchRequest::default()
            },
        })
        .send()
        .await
        .unwrap_err();

    let Error::Declared(response) = &error else {
        panic!("expected Parallel declared error, got {error:?}");
    };
    assert_eq!(response.status(), 422);
    let V1SearchV1SearchPostError::UnprocessableEntity(payload) = response.value() else {
        panic!("expected UnprocessableEntity, got {:?}", response.value());
    };
    assert_eq!(payload.error.ref_id.as_str(), "err_0123456789abcdef");
    let text = surface.render(&error, &client);
    assert!(!text.contains(KEY), "the key leaked into {text}");
}

#[tokio::test]
async fn extract_partial_error_decodes_results_and_errors() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/extract"))
        .and(header("x-api-key", KEY))
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            include_str!("fixtures/extract-partial-error.json"),
            "application/json",
        ))
        .mount(&server)
        .await;

    let response = client(&server)
        .unwrap()
        .extract_v1_extract_post(ExtractV1ExtractPostParams {
            body: V1ExtractRequest {
                urls: vec![
                    "https://forum.acme.test/item?id=42000001".to_owned(),
                    "https://nonexistent.invalid/missing-page".to_owned(),
                ],
                ..V1ExtractRequest::default()
            },
        })
        .send()
        .await
        .unwrap()
        .into_value();

    assert_eq!(response.results.len(), 1);
    assert_eq!(response.errors.len(), 1);
    assert_eq!(response.errors[0].error_type, "connect_error");
    assert_eq!(response.errors[0].http_status_code, None);
    assert_eq!(response.errors[0].content, None);
}

#[rstest]
#[tokio::test]
async fn auth_error_401_decodes_code_and_message_and_redacts_key(
    #[values(
        RedactSurface::Display,
        RedactSurface::DebugError,
        RedactSurface::DebugClient
    )]
    surface: RedactSurface,
) {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/search"))
        .and(header("x-api-key", KEY))
        .respond_with(
            ResponseTemplate::new(401)
                .set_body_raw(include_str!("fixtures/error-401.json"), "application/json"),
        )
        .mount(&server)
        .await;

    let client = client(&server).unwrap();
    let error = client
        .v1_search_v1_search_post(V1SearchV1SearchPostParams {
            body: V1SearchRequest {
                search_queries: vec!["rust".to_owned()],
                ..V1SearchRequest::default()
            },
        })
        .send()
        .await
        .unwrap_err();

    let Error::Declared(response) = &error else {
        panic!("expected Parallel declared error, got {error:?}");
    };
    assert_eq!(response.status(), 401);
    let V1SearchV1SearchPostError::Unauthorized(payload) = response.value() else {
        panic!("expected Unauthorized, got {:?}", response.value());
    };
    assert_eq!(payload.code, 16);
    assert_eq!(payload.message.as_str(), "Invalid API key (C.1)");
    let text = surface.render(&error, &client);
    assert!(!text.contains(KEY), "the key leaked into {text}");
}
