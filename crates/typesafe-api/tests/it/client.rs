//! Replay tests for `TypeSafe` `/v1/models`, `/v1/systemone`, long-context
//! opt-in header, `400 max_tokens_exceeded` error decoding, and key redaction.

use std::collections::HashMap;
use std::fmt::{Debug, Display};

use lookup_typesafe_api::types::{
    Answer, NoulQuestion, NoulQuestionType, Question,
    SystemoneV1SystemonePostTypeSafeDangerZoneLongContext, TypeSafeErrorResponse,
};
use lookup_typesafe_api::{ApiKey, Client, Error, InvalidApiKey};
use reqwest::Client as HttpClient;
use rstest::rstest;
use serde_json::json;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const KEY: &str = "ts-test-secret-key-987654";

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
        &server.uri(),
        HttpClient::new(),
        ApiKey::new(KEY)?,
    ))
}

#[tokio::test]
async fn models_lists_available_models_with_bearer_auth() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .and(header("authorization", format!("Bearer {KEY}")))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw(include_str!("fixtures/models.json"), "application/json"),
        )
        .mount(&server)
        .await;

    let response = client(&server)
        .unwrap()
        .models_v1_v1_models_get()
        .send()
        .await
        .unwrap()
        .into_inner();
    assert_eq!(response.models.len(), 2);
    assert_eq!(response.models[0].name, "jev-latest");
}

#[tokio::test]
async fn systemone_deserializes_mixed_answers_and_sends_long_context_header() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/systemone"))
        .and(header("authorization", format!("Bearer {KEY}")))
        .and(header("typesafe-danger-zone-long-context", "true"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw(include_str!("fixtures/systemone.json"), "application/json"),
        )
        .mount(&server)
        .await;

    let mut questions = HashMap::new();
    questions.insert(
        "billing".to_owned(),
        Question::NoulQuestion(NoulQuestion {
            criteria: None,
            instructions: Some(json!("Is this message about billing?")),
            type_: NoulQuestionType::Noul,
        }),
    );

    let response = client(&server)
        .unwrap()
        .systemone_v1_systemone_post()
        .type_safe_danger_zone_long_context(
            SystemoneV1SystemonePostTypeSafeDangerZoneLongContext::True,
        )
        .body_map(|body| {
            body.model("jev-latest")
                .state(json!("I was charged twice for my subscription."))
                .questions(questions)
        })
        .send()
        .await
        .unwrap()
        .into_inner();

    assert_eq!(response.model, "jev-1.14.0");
    assert_eq!(response.usage.input_tokens, 120);
    assert!(matches!(
        response.answers.get("billing"),
        Some(Answer::NoulAnswer(n)) if (n.noul - 0.98).abs() < 1e-6
    ));
    assert!(matches!(
        response.answers.get("tone"),
        Some(Answer::ChoiceAnswer(c)) if c.choice == "calm"
    ));
    assert!(matches!(
        response.answers.get("urgency"),
        Some(Answer::ScoreAnswer(s)) if (s.score - 1.72).abs() < 1e-6
    ));
}

#[rstest]
#[tokio::test]
async fn max_tokens_exceeded_400_exposes_typed_detail_and_redacts_key(
    #[values(
        RedactSurface::Display,
        RedactSurface::DebugError,
        RedactSurface::DebugClient
    )]
    surface: RedactSurface,
) {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/systemone"))
        .and(header("authorization", format!("Bearer {KEY}")))
        .respond_with(ResponseTemplate::new(400).set_body_raw(
            include_str!("fixtures/max_tokens_exceeded.json"),
            "application/json",
        ))
        .mount(&server)
        .await;

    let mut questions = HashMap::new();
    questions.insert(
        "q".to_owned(),
        Question::NoulQuestion(NoulQuestion {
            criteria: None,
            instructions: Some(json!("Question?")),
            type_: NoulQuestionType::Noul,
        }),
    );
    let client = client(&server).unwrap();
    let error = client
        .systemone_v1_systemone_post()
        .body_map(|body| {
            body.model("jev-latest")
                .state(json!("long"))
                .questions(questions)
        })
        .send()
        .await
        .unwrap_err();

    let Error::ErrorResponse(response) = &error else {
        panic!("expected TypeSafeErrorResponse, got {error:?}");
    };
    assert_eq!(response.status(), 400);
    assert_eq!(
        response.detail.get("error_type").and_then(|v| v.as_str()),
        Some("max_tokens_exceeded")
    );
    let text = surface.render(&error, &client);
    assert!(!text.contains(KEY), "the key leaked into {text}");
}

#[rstest]
#[tokio::test]
async fn unauthorized_401_exposes_typed_detail_and_redacts_key(
    #[values(
        RedactSurface::Display,
        RedactSurface::DebugError,
        RedactSurface::DebugClient
    )]
    surface: RedactSurface,
) {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .and(header("authorization", format!("Bearer {KEY}")))
        .respond_with(
            ResponseTemplate::new(401)
                .set_body_raw(include_str!("fixtures/error-401.json"), "application/json"),
        )
        .mount(&server)
        .await;

    let client = client(&server).unwrap();
    let error = client.models_v1_v1_models_get().send().await.unwrap_err();
    let text = surface.render(&error, &client);
    assert!(!text.contains(KEY), "the key leaked into {text}");

    let Error::UnexpectedResponse(response) = error else {
        panic!("expected UnexpectedResponse for undocumented 401, got {error:?}");
    };
    assert_eq!(response.status(), 401);
    let body: TypeSafeErrorResponse = response.json().await.unwrap();
    assert_eq!(
        body.detail.get("error_type").and_then(|v| v.as_str()),
        Some("authentication_error")
    );
}

#[tokio::test]
async fn systemone_preserves_batch_when_unknown_answer_variant_appears() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/systemone"))
        .and(header("authorization", format!("Bearer {KEY}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "model": "jev-1.14.0",
            "usage": { "input_tokens": 64, "output_tokens": 12 },
            "answers": {
                "billing": { "type": "noul", "noul": 0.97 },
                "future": { "type": "future_widget", "payload": [1, 2, 3] }
            }
        })))
        .mount(&server)
        .await;

    let mut questions = HashMap::new();
    questions.insert(
        "billing".to_owned(),
        Question::NoulQuestion(NoulQuestion {
            criteria: None,
            instructions: Some(json!("Billing?")),
            type_: NoulQuestionType::Noul,
        }),
    );

    let response = client(&server)
        .unwrap()
        .systemone_v1_systemone_post()
        .body_map(|body| {
            body.model("jev-latest")
                .state(json!("Charged twice."))
                .questions(questions)
        })
        .send()
        .await
        .unwrap()
        .into_inner();

    assert!(matches!(
        response.answers.get("billing"),
        Some(Answer::NoulAnswer(n)) if (n.noul - 0.97).abs() < 1e-6
    ));
    assert!(matches!(
        response.answers.get("future"),
        Some(Answer::JsonValue(raw)) if raw["type"] == "future_widget"
    ));
}
