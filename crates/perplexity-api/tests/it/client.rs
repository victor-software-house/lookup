//! Replay tests for Perplexity `/search`, `/v1/context`, `/v1/agent`,
//! `/v1/decisions`, and API-key redaction on error responses.

use std::collections::BTreeMap;
use std::fmt::{Debug, Display};

use insta::assert_snapshot;
use lookup_perplexity_api::client::{
    ContextParams, CreateAgentParams, DecisionsV1DecisionsPostParams, SearchSearchPostParams,
};
use lookup_perplexity_api::types::{
    Answer, ApiChatCompletionsRequestStop, ApiSearchRequest, ApiSearchRequestSearchType,
    ContextRequest, ContextStatusType, DecisionsRequest, Input, NoulQuestion, Question,
    ResponsesRequest, ScoreAnswerLegendValue, Status,
};
use lookup_perplexity_api::{ApiKey, Client, Error, InvalidApiKey};
use reqwest::Client as HttpClient;
use rstest::rstest;
use serde_json::{Value, json};
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const KEY: &str = "pplx-test-secret-key-987654";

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
        server.uri(),
        HttpClient::new(),
        ApiKey::new(KEY)?,
    ))
}

#[tokio::test]
async fn search_deserializes_recorded_response_and_sends_bearer_header() {
    let server = replaying("/search", 200, include_str!("fixtures/search.json")).await;
    let response = client(&server)
        .unwrap()
        .search_search_post(SearchSearchPostParams {
            body: ApiSearchRequest {
                query: ApiChatCompletionsRequestStop::Text(Box::new("widget crate".to_owned())),
                search_type: Some(ApiSearchRequestSearchType::Fast),
                country: None,
                display_server_time: None,
                last_updated_after_filter: None,
                last_updated_before_filter: None,
                latitude: None,
                longitude: None,
                max_results: None,
                max_tokens_per_page: None,
                search_after_date_filter: None,
                search_before_date_filter: None,
                search_domain_filter: None,
                search_language_filter: None,
                search_recency_filter: None,
                snapshot_as_of: None,
            },
        })
        .send()
        .await
        .unwrap()
        .into_value();
    assert_eq!(response.results.len(), 3);
    assert_eq!(
        response.results[0].url,
        "https://pkg.acme.test/crates/widget"
    );
    assert!(response.results[2].date.is_none());

    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests[0].url.path(), "/search");
    assert_eq!(requests[0].url.query(), None);
    assert!(!String::from_utf8_lossy(&requests[0].body).contains(KEY));
}

#[tokio::test]
async fn context_deserializes_recorded_markdown_response() {
    let server = replaying("/v1/context", 200, include_str!("fixtures/context.json")).await;
    let response = client(&server)
        .unwrap()
        .context(ContextParams {
            body: ContextRequest {
                urls: vec!["https://example.com/docs".to_owned()],
                ..ContextRequest::default()
            },
        })
        .send()
        .await
        .unwrap()
        .into_value();
    assert_eq!(response.results.len(), 1);
    assert!(matches!(
        response.results[0].status.type_,
        ContextStatusType::Ok
    ));
    assert!(
        response.results[0]
            .markdown
            .as_deref()
            .unwrap()
            .contains("Example Docs")
    );
    let requests = server.received_requests().await.unwrap();
    let default_body: Value = serde_json::from_slice(&requests[0].body).unwrap();
    assert!(default_body.get("formats").is_none(), "{default_body}");

    // Explicit `Some(vec![])` serializes as `"formats": []` (metadata-only).
    client(&server)
        .unwrap()
        .context(ContextParams {
            body: ContextRequest {
                urls: vec!["https://example.com/docs".to_owned()],
                formats: Some(Vec::new()),
                ..ContextRequest::default()
            },
        })
        .send()
        .await
        .unwrap();
    let requests = server.received_requests().await.unwrap();
    let empty_body: Value = serde_json::from_slice(&requests[1].body).unwrap();
    assert_eq!(empty_body["formats"], json!([]));
}

#[tokio::test]
async fn context_highlights_and_mixed_status_deserialize_real_envelopes() {
    let hl_server = replaying(
        "/v1/context",
        200,
        include_str!("fixtures/context-highlights.json"),
    )
    .await;
    let hl_response = client(&hl_server)
        .unwrap()
        .context(ContextParams {
            body: ContextRequest {
                urls: vec!["https://example.com/docs".to_owned()],
                ..ContextRequest::default()
            },
        })
        .send()
        .await
        .unwrap()
        .into_value();
    let expected_hl: Value =
        serde_json::from_str(include_str!("fixtures/context-highlights.json")).unwrap();
    assert_eq!(
        hl_response.results[0].highlights.as_deref(),
        expected_hl["results"][0]["highlights"].as_str()
    );

    let mixed_server = replaying(
        "/v1/context",
        200,
        include_str!("fixtures/context-mixed-status.json"),
    )
    .await;
    let mixed = client(&mixed_server)
        .unwrap()
        .context(ContextParams {
            body: ContextRequest {
                urls: vec![
                    "https://example.com/docs".to_owned(),
                    "https://missing.invalid/does-not-exist".to_owned(),
                ],
                ..ContextRequest::default()
            },
        })
        .send()
        .await
        .unwrap()
        .into_value();
    assert_eq!(mixed.results.len(), 2);
    assert!(matches!(
        mixed.results[0].status.type_,
        ContextStatusType::Ok
    ));
    assert!(matches!(
        mixed.results[1].status.type_,
        ContextStatusType::CrawlFailed
    ));
    assert_eq!(
        mixed.results[1].status.message.as_deref(),
        Some("The page could not be fetched.")
    );
}

#[tokio::test]
async fn create_agent_deserializes_recorded_response() {
    let server = replaying("/v1/agent", 200, include_str!("fixtures/agent.json")).await;
    let response = client(&server)
        .unwrap()
        .create_agent(CreateAgentParams {
            body: ResponsesRequest {
                effort: Some("fast".to_owned()),
                input: Input::Text(Box::new("When was Spec 4201 published?".to_owned())),
                background: None,
                include: None,
                instructions: None,
                language_preference: None,
                max_output_tokens: None,
                max_steps: None,
                metadata: None,
                model: None,
                models: None,
                multi_agent: None,
                previous_response_id: None,
                profile: None,
                prompt_cache_key: None,
                prompt_cache_options: None,
                reasoning: None,
                response_format: None,
                safety_identifier: None,
                skills: None,
                store: None,
                stream: None,
                temperature: None,
                tool_choice: None,
                tools: None,
                top_p: None,
                truncation: None,
                user: None,
            },
        })
        .send()
        .await
        .unwrap()
        .into_value();
    assert!(matches!(response.status, Status::Completed));
    assert_eq!(response.effort.as_deref(), Some("fast@2026-11-11.0"));
    assert_eq!(response.output.len(), 2);
}

#[tokio::test]
async fn decisions_deserializes_mixed_noul_choice_and_score_answers() {
    let server = replaying(
        "/v1/decisions",
        200,
        include_str!("fixtures/decisions.json"),
    )
    .await;
    let mut questions = BTreeMap::new();
    questions.insert(
        "defect".to_owned(),
        Question::Noul(Box::new(NoulQuestion {
            criteria: None,
            instructions: Some(ScoreAnswerLegendValue::Text(Box::new(
                "Does the review report a product defect?".to_owned(),
            ))),
        })),
    );
    let response = client(&server)
        .unwrap()
        .decisions_v1_decisions_post(DecisionsV1DecisionsPostParams {
            body: DecisionsRequest {
                model: "pplx-decider-latest".to_owned(),
                state: ScoreAnswerLegendValue::Text(Box::new(
                    "Battery died after two weeks.".to_owned(),
                )),
                questions,
                max_staleness: None,
                mode: None,
            },
        })
        .send()
        .await
        .unwrap()
        .into_value();
    assert_eq!(response.model, "pplx-decider-v1.3");
    assert_eq!(response.usage.input_tokens, 367);
    assert_eq!(response.answers.len(), 3);
    assert!(matches!(
        response.answers.get("defect"),
        Some(Answer::Noul(n)) if (n.noul - 0.942_452_288_934_701_5).abs() < 1e-6
    ));
    assert!(matches!(
        response.answers.get("sentiment"),
        Some(Answer::Choice(c)) if c.choice == "mixed"
    ));
    assert!(matches!(
        response.answers.get("severity"),
        Some(Answer::Score(s)) if (s.score - 1.783_868_631_978_425_2).abs() < 1e-6
    ));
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
        .search_search_post(SearchSearchPostParams {
            body: ApiSearchRequest {
                query: ApiChatCompletionsRequestStop::Text(Box::new("rust".to_owned())),
                country: None,
                display_server_time: None,
                last_updated_after_filter: None,
                last_updated_before_filter: None,
                latitude: None,
                longitude: None,
                max_results: None,
                max_tokens_per_page: None,
                search_after_date_filter: None,
                search_before_date_filter: None,
                search_domain_filter: None,
                search_language_filter: None,
                search_recency_filter: None,
                search_type: None,
                snapshot_as_of: None,
            },
        })
        .send()
        .await
        .unwrap_err();

    let Error::Declared(response) = &error else {
        panic!("expected Perplexity error envelope, got {error:?}");
    };
    assert_eq!(response.status(), 401);
    let text = surface.render(&error, &client);
    assert!(!text.contains(KEY), "the key leaked into {text}");
}

#[rstest]
#[tokio::test]
async fn rate_limit_429_exposes_error_envelope_and_redacts_key(
    #[values(
        RedactSurface::Display,
        RedactSurface::DebugError,
        RedactSurface::DebugClient
    )]
    surface: RedactSurface,
) {
    let server = replaying("/v1/context", 429, include_str!("fixtures/error-429.json")).await;
    let client = client(&server).unwrap();
    let error = client
        .context(ContextParams {
            body: ContextRequest {
                urls: vec!["https://example.com/docs".to_owned()],
                ..ContextRequest::default()
            },
        })
        .send()
        .await
        .unwrap_err();

    let Error::Declared(response) = &error else {
        panic!("expected Perplexity error envelope, got {error:?}");
    };
    assert_eq!(response.status(), 429);
    let text = surface.render(&error, &client);
    assert!(!text.contains(KEY), "the key leaked into {text}");
}

#[tokio::test]
async fn decisions_tolerates_non_integer_ratelimit_header_and_html_502_body() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/decisions"))
        .and(header("authorization", format!("Bearer {KEY}")))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("x-ratelimit-limit", "1.5")
                .insert_header("x-ratelimit-remaining", "")
                .set_body_raw(include_str!("fixtures/decisions.json"), "application/json"),
        )
        .mount(&server)
        .await;
    let response = client(&server)
        .unwrap()
        .decisions_v1_decisions_post(DecisionsV1DecisionsPostParams {
            body: DecisionsRequest {
                model: "pplx-decider-latest".to_owned(),
                state: ScoreAnswerLegendValue::Text(Box::new("test".to_owned())),
                questions: BTreeMap::new(),
                max_staleness: None,
                mode: None,
            },
        })
        .send()
        .await
        .unwrap()
        .into_value();
    assert_eq!(response.model, "pplx-decider-v1.3");

    let gateway = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/decisions"))
        .and(header("authorization", format!("Bearer {KEY}")))
        .respond_with(
            ResponseTemplate::new(502)
                .set_body_raw("<html><body>502 Bad Gateway</body></html>", "text/html"),
        )
        .mount(&gateway)
        .await;
    let error = client(&gateway)
        .unwrap()
        .decisions_v1_decisions_post(DecisionsV1DecisionsPostParams {
            body: DecisionsRequest {
                model: "pplx-decider-latest".to_owned(),
                state: ScoreAnswerLegendValue::Text(Box::new("test".to_owned())),
                questions: BTreeMap::new(),
                max_staleness: None,
                mode: None,
            },
        })
        .send()
        .await
        .unwrap_err();
    let Error::Declared(declared) = &error else {
        panic!("expected declared 502 error, got {error:?}");
    };
    assert_eq!(declared.status(), 502);
}

#[test]
fn api_key_debug_redacts_and_invalid_key_display_is_stable() {
    let key = ApiKey::new(KEY).unwrap();
    assert_snapshot!(format!("{key:?}"), @"ApiKey(..)");
    let err = ApiKey::new(&format!("bad{}key", '\n')).unwrap_err();
    assert_snapshot!(
        err.to_string(),
        @"the Perplexity API key holds a character an HTTP header cannot carry"
    );
}
