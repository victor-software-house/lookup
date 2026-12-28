//! Replay tests for `TypeSafe` `/v1/models`, `/v1/systemone`, long-context
//! opt-in header, `400 max_tokens_exceeded` error decoding, and key redaction.

use std::collections::BTreeMap;
use std::fmt::{Debug, Display};

use lookup_typesafe_api::client::{SystemoneV1SystemonePostError, SystemoneV1SystemonePostParams};
use lookup_typesafe_api::types::{
    Answer, HttpBadRequestError, HttpBadRequestErrorDetail, NoulQuestion, Question,
    ScoreAnswerLegendValue, SystemOneRequest, SystemoneV1SystemonePostTypeSafeDangerZoneImages,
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
        server.uri(),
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
        .into_value();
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

    let mut questions = BTreeMap::new();
    questions.insert(
        "billing".to_owned(),
        Question::Noul(Box::new(NoulQuestion {
            criteria: None,
            instructions: Some(ScoreAnswerLegendValue::Text(Box::new(
                "Is this message about billing?".to_owned(),
            ))),
        })),
    );

    let response = client(&server)
        .unwrap()
        .systemone_v1_systemone_post(SystemoneV1SystemonePostParams {
            model: None,
            type_safe_danger_zone_images: None,
            type_safe_danger_zone_long_context: Some(
                SystemoneV1SystemonePostTypeSafeDangerZoneImages::True,
            ),
            body: SystemOneRequest {
                assets: None,
                model: Some("jev-latest".to_owned()),
                state: ScoreAnswerLegendValue::Text(Box::new(
                    "I was charged twice for my subscription.".to_owned(),
                )),
                questions,
            },
        })
        .send()
        .await
        .unwrap()
        .into_value();

    assert_eq!(response.model, "jev-1.14.0");
    assert_eq!(response.usage.input_tokens, 120);
    assert!(matches!(
        response.answers.get("billing"),
        Some(Answer::Noul(n)) if (n.noul - 0.98).abs() < 1e-6
    ));
    assert!(matches!(
        response.answers.get("tone"),
        Some(Answer::Choice(c)) if c.choice == "calm"
    ));
    assert!(matches!(
        response.answers.get("urgency"),
        Some(Answer::Score(s)) if (s.score - 1.72).abs() < 1e-6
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

    let mut questions = BTreeMap::new();
    questions.insert(
        "q".to_owned(),
        Question::Noul(Box::new(NoulQuestion {
            criteria: None,
            instructions: Some(ScoreAnswerLegendValue::Text(Box::new(
                "Question?".to_owned(),
            ))),
        })),
    );
    let client = client(&server).unwrap();
    let error = client
        .systemone_v1_systemone_post(SystemoneV1SystemonePostParams {
            model: None,
            type_safe_danger_zone_images: None,
            type_safe_danger_zone_long_context: None,
            body: SystemOneRequest {
                assets: None,
                model: Some("jev-latest".to_owned()),
                state: ScoreAnswerLegendValue::Text(Box::new("long".to_owned())),
                questions,
            },
        })
        .send()
        .await
        .unwrap_err();

    let Error::Declared(response) = &error else {
        panic!("expected TypeSafe declared error, got {error:?}");
    };
    assert_eq!(response.status(), 400);
    let SystemoneV1SystemonePostError::BadRequest(bad) = response.value() else {
        panic!("expected BadRequest, got {:?}", response.value());
    };
    let HttpBadRequestErrorDetail::AnyMap(map) = &bad.detail else {
        panic!("expected object detail, got {:?}", bad.detail);
    };
    assert_eq!(
        map.get("error_type").and_then(|v| v.as_str()),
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

    let Error::UnexpectedStatus(response) = error else {
        panic!("expected UnexpectedStatus for undocumented 401, got {error:?}");
    };
    assert_eq!(response.status(), 401);
    let body: HttpBadRequestError = response.json().await.unwrap();
    let HttpBadRequestErrorDetail::AnyMap(map) = body.detail else {
        panic!("expected object detail, got {:?}", body.detail);
    };
    assert_eq!(
        map.get("error_type").and_then(|v| v.as_str()),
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

    let mut questions = BTreeMap::new();
    questions.insert(
        "billing".to_owned(),
        Question::Noul(Box::new(NoulQuestion {
            criteria: None,
            instructions: Some(ScoreAnswerLegendValue::Text(Box::new(
                "Billing?".to_owned(),
            ))),
        })),
    );

    let response = client(&server)
        .unwrap()
        .systemone_v1_systemone_post(SystemoneV1SystemonePostParams {
            model: None,
            type_safe_danger_zone_images: None,
            type_safe_danger_zone_long_context: None,
            body: SystemOneRequest {
                assets: None,
                model: Some("jev-latest".to_owned()),
                state: ScoreAnswerLegendValue::Text(Box::new("Charged twice.".to_owned())),
                questions,
            },
        })
        .send()
        .await
        .unwrap()
        .into_value();

    assert!(matches!(
        response.answers.get("billing"),
        Some(Answer::Noul(n)) if (n.noul - 0.97).abs() < 1e-6
    ));
    assert!(matches!(
        response.answers.get("future"),
        Some(Answer::Unknown(raw)) if raw["type"] == "future_widget"
    ));
}
