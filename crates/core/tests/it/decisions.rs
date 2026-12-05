//! Integration tests for `LKP-017`: typed System-1 Decisions (`noul`, `choice`,
//! `score`), shorthand and JSON parsers, calibrated `unsettled` detection,
//! short-vs-long context routing (`<= 96 KiB` `TypeSafe` -> Perplexity; `> 96
//! KiB` Perplexity -> `TypeSafe` long-context), `400 max_tokens_exceeded`
//! automatic failover, secret-free caching, Exa inline typed Decisions +
//! dilution warning, and `fetch`/`search` `--decide` composition.

use std::collections::BTreeMap;
use std::time::Duration;

use indoc::indoc;
use lookup_core::cache::{CachePolicy, CacheStatus, PaidMode, open_cache};
use lookup_core::client::{ClientBuildError, FetchCallOptions, LookupClient, SearchCallOptions};
use lookup_core::config::{Config, DecideConfig, DecideProvider, parse_config};
use lookup_core::credentials::ProviderKey;
use lookup_core::decisions::{
    DecideEndpoints, DecideError, DecideQuery, DecideRoute, DecisionAnswer, DecisionCalibration,
    DecisionQuestion, NoulVerdict, decide_cache_key, decide_cached_with_ttl, parse_decision_specs,
    parse_questions_json, run_decide,
};
use lookup_core::paid_fetch::PaidKeys;
use lookup_core::search::SearchEndpoints;
use serde_json::json;
use unixd::cache::Policy;
use wiremock::matchers::{body_partial_json, header, header_exists, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::common;

const TS_SECRET: &str = "ts-secret-test-key-017";
const PPLX_SECRET: &str = "pplx-secret-test-key-017";
const EXA_SECRET: &str = "exa-secret-test-key-017";

#[test]
fn decision_parser_handles_noul_choice_score_and_json_and_rejects_bad_inputs() {
    let specs = vec![
        "Bare yes/no question?".to_owned(),
        "auth=noul:Does this require an API key?".to_owned(),
        "status=choice:active:Maintained,archived:Read only,deprecated|Lifecycle status?".to_owned(),
        "urgency=score:Low,Medium,High|How urgent is this issue?".to_owned(),
        r#"custom={"type":"noul","instructions":"Has changelog?","criteria":{"true":"Lists releases","false":"No releases"}}"#.to_owned(),
    ];
    let parsed = parse_decision_specs(&specs).unwrap();
    assert_eq!(parsed.len(), 5);
    assert!(matches!(
        parsed.get("q1"),
        Some(DecisionQuestion::Noul {
            instructions: Some(_),
            criteria: None
        })
    ));
    assert!(matches!(
        parsed.get("auth"),
        Some(DecisionQuestion::Noul {
            instructions: Some(_),
            criteria: None,
        })
    ));
    let mut expected_choices = BTreeMap::new();
    expected_choices.insert("active".to_owned(), Some("Maintained".to_owned()));
    expected_choices.insert("archived".to_owned(), Some("Read only".to_owned()));
    expected_choices.insert("deprecated".to_owned(), None);
    assert_eq!(
        parsed.get("status"),
        Some(&DecisionQuestion::Choice {
            instructions: Some("Lifecycle status?".to_owned()),
            criteria: expected_choices,
        })
    );
    assert_eq!(
        parsed.get("urgency"),
        Some(&DecisionQuestion::Score {
            instructions: Some("How urgent is this issue?".to_owned()),
            criteria: vec!["Low".to_owned(), "Medium".to_owned(), "High".to_owned()],
        })
    );

    let from_json = parse_questions_json(
        r#"{"maintained":{"type":"noul","instructions":"Still maintained?"},"tier":{"type":"choice","criteria":{"free":null,"paid":"Requires subscription"}}}"#,
    )
    .unwrap();
    assert_eq!(from_json.len(), 2);

    // Validation errors.
    let _ = parse_decision_specs(&["dup=A?".to_owned(), "dup=B?".to_owned()]).unwrap_err();
    let _ = parse_decision_specs(&["empty=choice:|No options".to_owned()]).unwrap_err();
    let _ = parse_decision_specs(&["bad=score:|No levels".to_owned()]).unwrap_err();
    let _ = parse_questions_json("{}").unwrap_err();
}

#[test]
fn calibration_marks_borderline_noul_low_confidence_and_refusal_as_unsettled() {
    let cal = DecisionCalibration::default();
    assert_eq!(cal.noul_verdict(0.85), NoulVerdict::Yes);
    assert_eq!(cal.noul_verdict(0.15), NoulVerdict::No);
    assert_eq!(cal.noul_verdict(0.50), NoulVerdict::Unsettled);

    let settled_noul = DecisionAnswer::noul(0.92, cal);
    assert!(!settled_noul.is_unsettled());
    assert_eq!(settled_noul.summary(), "yes (p=0.92)");

    let unsettled_noul = DecisionAnswer::noul(0.46, cal);
    assert!(unsettled_noul.is_unsettled());
    assert!(unsettled_noul.summary().contains("[unsettled]"));

    let low_choice = DecisionAnswer::choice("mixed".to_owned(), 0.69, BTreeMap::new(), cal);
    assert!(low_choice.is_unsettled());

    let high_score = DecisionAnswer::score(1.80, 0.85, BTreeMap::new(), BTreeMap::new(), cal);
    assert!(!high_score.is_unsettled());

    let refusal = DecisionAnswer::refusal(None);
    assert!(refusal.is_unsettled());
    assert_eq!(refusal.summary(), "refusal [unsettled]");
}

#[tokio::test]
async fn decide_routes_short_to_typesafe_and_caches_secret_free() {
    let ts_server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/systemone"))
        .and(header("authorization", format!("Bearer {TS_SECRET}")))
        .and(body_partial_json(json!({ "model": "jev-latest" })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "model": "jev-latest",
            "usage": { "input_tokens": 120, "output_tokens": 18 },
            "answers": {
                "auth": { "type": "noul", "noul": 0.96 },
                "status": {
                    "type": "choice",
                    "choice": "active",
                    "confidence": 0.68,
                    "probabilities": { "active": 0.68, "archived": 0.32 }
                }
            }
        })))
        .expect(1)
        .mount(&ts_server)
        .await;

    let keys = PaidKeys {
        typesafe: Some(TS_SECRET.to_owned()),
        perplexity: Some(PPLX_SECRET.to_owned()),
        ..PaidKeys::default()
    };
    let endpoints = DecideEndpoints {
        typesafe: ts_server.uri(),
        perplexity: ts_server.uri(),
    };
    let cfg = DecideConfig::default();
    let dir = common::temp_dir();
    let cache = open_cache(dir.path()).unwrap();

    let short_questions = parse_decision_specs(&[
        "auth=Requires API key?".to_owned(),
        "status=choice:active,archived|Project status?".to_owned(),
    ])
    .unwrap();
    let short_query = DecideQuery {
        state: "Send Authorization: Bearer YOUR_KEY on every request.".to_owned(),
        questions: short_questions,
        model: None,
        timeout: Duration::from_secs(10),
    };
    let ttl = Policy::new(Duration::from_hours(1), Duration::from_hours(2));
    let first = decide_cached_with_ttl(
        &cache,
        &short_query,
        &cfg,
        None,
        PaidMode::Allowed,
        CachePolicy::Normal,
        ttl,
        &keys,
        &endpoints,
    )
    .await
    .unwrap();
    let second = decide_cached_with_ttl(
        &cache,
        &short_query,
        &cfg,
        None,
        PaidMode::Allowed,
        CachePolicy::Normal,
        ttl,
        &keys,
        &endpoints,
    )
    .await
    .unwrap();
    let first_t = first.telemetry.as_ref().unwrap();
    let second_t = second.telemetry.as_ref().unwrap();
    assert_eq!(first_t.cache_status, CacheStatus::Miss);
    assert_eq!(second_t.cache_status, CacheStatus::Hit);
    assert!(first_t.cost_usd.is_none());
    assert!(second_t.cost_usd.is_none());
    let mut first_body = first.clone();
    let mut second_body = second;
    first_body.telemetry = None;
    second_body.telemetry = None;
    assert_eq!(first_body, second_body);
    assert_eq!(first.provider, "typesafe");
    assert_eq!(first.route, DecideRoute::Short);
    assert_eq!(first.warnings, Vec::new());
    assert!(!first.answers.get("auth").unwrap().is_unsettled());
    assert!(first.answers.get("status").unwrap().is_unsettled());

    let key = decide_cache_key(&short_query, &cfg, None, PaidMode::Allowed).unwrap();
    for secret in [TS_SECRET, PPLX_SECRET] {
        assert!(!key.digest().contains(secret));
    }
    ts_server.verify().await;
}

#[tokio::test]
async fn decide_routes_long_to_perplexity_and_guards_no_paid_and_model_override() {
    let pplx_server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/decisions"))
        .and(header("authorization", format!("Bearer {PPLX_SECRET}")))
        .and(body_partial_json(json!({ "model": "pplx-decider-latest" })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "model": "pplx-decider-latest",
            "usage": { "input_tokens": 41_000, "output_tokens": 22 },
            "answers": {
                "auth": { "type": "noul", "noul": 0.08 }
            }
        })))
        .expect(1)
        .mount(&pplx_server)
        .await;

    let keys = PaidKeys {
        typesafe: Some(TS_SECRET.to_owned()),
        perplexity: Some(PPLX_SECRET.to_owned()),
        ..PaidKeys::default()
    };
    let endpoints = DecideEndpoints {
        typesafe: pplx_server.uri(),
        perplexity: pplx_server.uri(),
    };
    let cfg = DecideConfig::default();
    let questions = parse_decision_specs(&["auth=Requires API key?".to_owned()]).unwrap();
    let long_query = DecideQuery {
        state: "x".repeat(100_000),
        questions,
        model: None,
        timeout: Duration::from_secs(10),
    };
    let long_res = run_decide(
        &long_query,
        &cfg,
        None,
        PaidMode::Allowed,
        &keys,
        &endpoints,
    )
    .await
    .unwrap();
    assert_eq!(long_res.provider, "perplexity");
    assert_eq!(long_res.model, "pplx-decider-latest");
    assert_eq!(long_res.route, DecideRoute::Long);
    assert_eq!(
        long_res.answers.get("auth"),
        Some(&DecisionAnswer::Noul {
            probability: 0.08,
            verdict: NoulVerdict::No,
            unsettled: false,
        })
    );

    let no_paid = run_decide(
        &long_query,
        &cfg,
        None,
        PaidMode::Disabled,
        &keys,
        &endpoints,
    )
    .await
    .unwrap_err();
    assert!(matches!(no_paid, DecideError::Failed(_)));

    let model_without_provider = run_decide(
        &DecideQuery {
            model: Some("jev-latest".to_owned()),
            ..long_query
        },
        &cfg,
        None,
        PaidMode::Allowed,
        &keys,
        &endpoints,
    )
    .await
    .unwrap_err();
    assert!(matches!(
        model_without_provider,
        DecideError::InvalidInput(_)
    ));
    pplx_server.verify().await;
}

#[tokio::test]
async fn typesafe_max_tokens_400_fails_over_to_perplexity() {
    let ts_400 = MockServer::start().await;
    let pplx = MockServer::start().await;

    Mock::given(method("POST"))
        .and(path("/v1/systemone"))
        .respond_with(ResponseTemplate::new(400).set_body_json(json!({
            "detail": {
                "error_type": "max_tokens_exceeded",
                "message": "Input has 36000 tokens, exceeding max_tokens of 32768",
                "input_tokens": 36000,
                "max_tokens": 32768
            }
        })))
        .expect(1)
        .mount(&ts_400)
        .await;

    Mock::given(method("POST"))
        .and(path("/v1/decisions"))
        .and(body_partial_json(json!({ "model": "pplx-decider-latest" })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "model": "pplx-decider-latest",
            "usage": { "input_tokens": 36000, "output_tokens": 14 },
            "answers": { "ok": { "type": "noul", "noul": 0.91 } }
        })))
        .expect(1)
        .mount(&pplx)
        .await;

    let questions = parse_decision_specs(&["ok=Passes?".to_owned()]).unwrap();
    let query = DecideQuery {
        state: "dense payload under byte cutoff".to_owned(),
        questions,
        model: None,
        timeout: Duration::from_secs(10),
    };
    let both_keys = PaidKeys {
        typesafe: Some(TS_SECRET.to_owned()),
        perplexity: Some(PPLX_SECRET.to_owned()),
        ..PaidKeys::default()
    };
    let failover = run_decide(
        &query,
        &DecideConfig::default(),
        None,
        PaidMode::Allowed,
        &both_keys,
        &DecideEndpoints {
            typesafe: ts_400.uri(),
            perplexity: pplx.uri(),
        },
    )
    .await
    .unwrap();
    assert_eq!(failover.provider, "perplexity");
    assert_eq!(failover.route, DecideRoute::Long);
    assert_eq!(failover.warnings, Vec::new());
    assert!(failover.notes.iter().any(|n| n.contains("token cap")));

    ts_400.verify().await;
    pplx.verify().await;
}

#[tokio::test]
async fn typesafe_max_tokens_400_retries_with_danger_zone_warning_or_refuses_when_disabled() {
    let ts_retry = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/systemone"))
        .and(header("typesafe-danger-zone-long-context", "true"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "model": "jev-latest",
            "usage": { "input_tokens": 36000, "output_tokens": 12 },
            "answers": { "ok": { "type": "noul", "noul": 0.93 } }
        })))
        .expect(1)
        .mount(&ts_retry)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/systemone"))
        .respond_with(ResponseTemplate::new(400).set_body_json(json!({
            "detail": {
                "error_type": "max_tokens_exceeded",
                "message": "exceeding max_tokens"
            }
        })))
        .expect(1)
        .mount(&ts_retry)
        .await;

    let questions = parse_decision_specs(&["ok=Passes?".to_owned()]).unwrap();
    let query = DecideQuery {
        state: "dense payload under byte cutoff".to_owned(),
        questions: questions.clone(),
        model: None,
        timeout: Duration::from_secs(10),
    };
    let ts_only = PaidKeys {
        typesafe: Some(TS_SECRET.to_owned()),
        ..PaidKeys::default()
    };
    let endpoints = DecideEndpoints {
        typesafe: ts_retry.uri(),
        perplexity: ts_retry.uri(),
    };
    let retried = run_decide(
        &query,
        &DecideConfig::default(),
        Some(DecideProvider::Typesafe),
        PaidMode::Allowed,
        &ts_only,
        &endpoints,
    )
    .await
    .unwrap();
    assert_eq!(retried.provider, "typesafe");
    assert_eq!(retried.route, DecideRoute::Long);
    assert_eq!(retried.warnings.len(), 1);
    assert_eq!(retried.warnings[0].code, "long_context_danger_zone");

    let no_dz = DecideConfig {
        allow_typesafe_long_context: false,
        ..DecideConfig::default()
    };
    let long_query = DecideQuery {
        state: "y".repeat(100_000),
        questions,
        model: None,
        timeout: Duration::from_secs(10),
    };
    let blocked = run_decide(
        &long_query,
        &no_dz,
        Some(DecideProvider::Typesafe),
        PaidMode::Allowed,
        &ts_only,
        &endpoints,
    )
    .await
    .unwrap_err();
    assert!(blocked.to_string().contains("allow_typesafe_long_context"));
    ts_retry.verify().await;
}

#[tokio::test]
async fn client_fetch_composes_decide_over_full_page_body() {
    let origin = MockServer::start().await;
    let ts_server = MockServer::start().await;
    let page_body = indoc! {"
        # Service Changelog

        We deprecated v1 endpoints and require Bearer token authentication on v2.
    "};
    Mock::given(method("GET"))
        .and(path("/changelog"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(page_body.as_bytes().to_vec(), "text/markdown"),
        )
        .expect(1)
        .mount(&origin)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/systemone"))
        .and(header_exists("authorization"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "model": "jev-latest",
            "usage": { "input_tokens": 90, "output_tokens": 12 },
            "answers": { "auth": { "type": "noul", "noul": 0.97 } }
        })))
        .expect(1)
        .mount(&ts_server)
        .await;

    let mut cfg = Config::default();
    cfg.http.allow_private_hosts = true;
    let client = LookupClient::builder()
        .config(cfg)
        .keys(PaidKeys {
            typesafe: Some(TS_SECRET.to_owned()),
            ..PaidKeys::default()
        })
        .decide_endpoints(DecideEndpoints {
            typesafe: ts_server.uri(),
            perplexity: ts_server.uri(),
        })
        .without_cache()
        .build()
        .unwrap();

    let fetched = client
        .fetch(
            &format!("{}/changelog", origin.uri()),
            FetchCallOptions {
                decide: vec!["auth=Does v2 require authentication?".to_owned()],
                ..FetchCallOptions::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(
        fetched.decisions.get("auth"),
        Some(&DecisionAnswer::Noul {
            probability: 0.97,
            verdict: NoulVerdict::Yes,
            unsettled: false,
        })
    );
    assert!(
        fetched
            .notes
            .iter()
            .any(|n| n.contains("decided via typesafe"))
    );
    origin.verify().await;
    ts_server.verify().await;
}

fn build_search_decide_client(
    exa_uri: &str,
    ts_uri: &str,
) -> Result<LookupClient, ClientBuildError> {
    LookupClient::builder()
        .keys(PaidKeys {
            exa: Some(EXA_SECRET.to_owned()),
            typesafe: Some(TS_SECRET.to_owned()),
            ..PaidKeys::default()
        })
        .search_endpoints(SearchEndpoints {
            exa: exa_uri.to_owned(),
            perplexity: exa_uri.to_owned(),
            duckduckgo: exa_uri.to_owned(),
            ..SearchEndpoints::default()
        })
        .decide_endpoints(DecideEndpoints {
            typesafe: ts_uri.to_owned(),
            perplexity: ts_uri.to_owned(),
        })
        .without_cache()
        .build()
}

#[tokio::test]
async fn client_search_composes_decide_and_exa_emits_typed_decisions_and_dilution_warning() {
    let ts_server = MockServer::start().await;
    let exa_server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/systemone"))
        .and(header_exists("authorization"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "model": "jev-latest",
            "usage": { "input_tokens": 90, "output_tokens": 12 },
            "answers": { "auth": { "type": "noul", "noul": 0.97 } }
        })))
        .expect(1)
        .mount(&ts_server)
        .await;
    Mock::given(method("POST"))
        .and(path("/search"))
        .and(header("x-api-key", EXA_SECRET))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "results": [{
                "title": "Service Changelog",
                "url": "https://example.com/changelog",
                "highlights": ["v1 endpoints deprecated; v2 requires Bearer auth."]
            }],
            "decisions": {
                "answers": {
                    "tier": {
                        "type": "choice",
                        "choice": "deprecated",
                        "confidence": 0.91,
                        "probabilities": { "active": 0.09, "deprecated": 0.91 }
                    },
                    "severity": {
                        "type": "score",
                        "score": 1.65,
                        "confidence": 0.82,
                        "legend": { "0": "Low", "1": "Medium", "2": "High" },
                        "probabilities": { "0": 0.05, "1": 0.25, "2": 0.70 }
                    },
                    "unknown": { "type": "refusal" }
                }
            }
        })))
        .expect(1)
        .mount(&exa_server)
        .await;

    let client = build_search_decide_client(&exa_server.uri(), &ts_server.uri()).unwrap();
    let mut search_opts = SearchCallOptions::new("service changelog");
    search_opts.limit = 8;
    search_opts.decisions = vec![
        "tier=choice:active,deprecated|Status?".to_owned(),
        "severity=score:Low,Medium,High|Impact?".to_owned(),
    ];
    search_opts.decide = vec!["auth=Does v2 require authentication?".to_owned()];
    let searched = client.search(search_opts).await.unwrap();
    assert!(
        searched
            .notes
            .iter()
            .any(|n| n.contains("exa decision dilution warning"))
    );
    assert!(matches!(
        searched.decisions.get("tier"),
        Some(DecisionAnswer::Choice { choice, confidence: _, unsettled: false, probabilities: _ })
            if choice == "deprecated"
    ));
    assert!(matches!(
        searched.decisions.get("severity"),
        Some(DecisionAnswer::Score {
            score: _,
            confidence: _,
            unsettled: false,
            legend: _,
            probabilities: _,
        })
    ));
    assert!(matches!(
        searched.decisions.get("unknown"),
        Some(DecisionAnswer::Refusal {
            reason: _,
            unsettled: true
        })
    ));
    assert!(matches!(
        searched.decisions.get("auth"),
        Some(DecisionAnswer::Noul {
            probability: _,
            verdict: NoulVerdict::Yes,
            unsettled: false
        })
    ));
    ts_server.verify().await;
    exa_server.verify().await;
}

#[tokio::test]
async fn search_rejects_duplicate_decision_keys_and_prefixes_unnamed_post_search_specs() {
    let unnamed_ts = MockServer::start().await;
    let unnamed_exa = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/search"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "results": [{
                "title": "Docs",
                "url": "https://docs.example/v2",
                "highlights": ["OAuth."]
            }],
            "decisions": {
                "answers": { "q1": { "type": "noul", "noul": 0.94 } }
            }
        })))
        .expect(1)
        .mount(&unnamed_exa)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/systemone"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "model": "jev-1.14.0",
            "usage": { "input_tokens": 50, "output_tokens": 10 },
            "answers": {
                "decide_q1": { "type": "noul", "noul": 0.08 },
                "future": { "type": "future_widget", "raw": true }
            }
        })))
        .expect(1)
        .mount(&unnamed_ts)
        .await;

    let client = build_search_decide_client(&unnamed_exa.uri(), &unnamed_ts.uri()).unwrap();

    let mut dup_opts = SearchCallOptions::new("service changelog");
    dup_opts.decisions = vec!["dup=Is v2 active?".to_owned()];
    dup_opts.decide = vec!["dup=Does v2 require auth?".to_owned()];
    let dup_err = client.search(dup_opts).await.unwrap_err();
    assert!(
        dup_err
            .to_string()
            .contains("duplicate decision name `dup`")
    );

    let mut unnamed_opts = SearchCallOptions::new("oauth docs");
    unnamed_opts.decisions = vec!["Is OAuth required?".to_owned()];
    unnamed_opts.decide = vec!["Is it deprecated?".to_owned()];
    let unnamed_res = client.search(unnamed_opts).await.unwrap();
    assert!(matches!(
        unnamed_res.decisions.get("q1"),
        Some(DecisionAnswer::Noul {
            probability: _,
            verdict: NoulVerdict::Yes,
            unsettled: _
        })
    ));
    assert!(matches!(
        unnamed_res.decisions.get("decide_q1"),
        Some(DecisionAnswer::Noul {
            probability: _,
            verdict: NoulVerdict::No,
            unsettled: _
        })
    ));
    assert!(matches!(
        unnamed_res.decisions.get("future"),
        Some(DecisionAnswer::Refusal {
            reason: _,
            unsettled: true
        })
    ));
    unnamed_exa.verify().await;
    unnamed_ts.verify().await;
}

#[test]
fn config_parses_decide_section_and_typesafe_provider_key() {
    let parsed = parse_config(indoc! {r#"
        [decide]
        short_order = ["perplexity", "typesafe"]
        long_order = ["perplexity"]
        long_context_bytes = 65536
        typesafe_model = "jev-0001"
        perplexity_short_model = "pplx-decider-flash-0001"
        perplexity_long_model = "pplx-decider-0001"
        allow_typesafe_long_context = false
        noul_unsettled_low = 0.20
        noul_unsettled_high = 0.80
        min_confidence = 0.80
        exa_dilution_limit = 3
    "#})
    .unwrap();
    assert_eq!(parsed.decide.long_context_bytes, 65_536);
    assert!(!parsed.decide.allow_typesafe_long_context);
    assert_eq!(parsed.decide.exa_dilution_limit, 3);
    assert_eq!(
        "typesafe".parse::<ProviderKey>().unwrap(),
        ProviderKey::Typesafe
    );
}

#[test]
fn decision_question_and_answer_serde_roundtrip_and_reject_invalid_tags() {
    let q_noul: DecisionQuestion =
        serde_json::from_str(r#"{"type":"noul","instructions":"Active?"}"#).unwrap();
    assert!(matches!(
        q_noul,
        DecisionQuestion::Noul {
            instructions: _,
            criteria: _
        }
    ));

    let q_choice: DecisionQuestion =
        serde_json::from_str(r#"{"type":"choice","criteria":{"a":null,"b":"preferred"}}"#).unwrap();
    assert!(matches!(
        q_choice,
        DecisionQuestion::Choice {
            instructions: _,
            criteria: _
        }
    ));

    let q_score: DecisionQuestion =
        serde_json::from_str(r#"{"type":"score","criteria":["low","high"]}"#).unwrap();
    assert!(matches!(
        q_score,
        DecisionQuestion::Score {
            instructions: _,
            criteria: _
        }
    ));

    for bad_q in [
        r#"{"instructions":"missing type"}"#,
        r#"{"type":123}"#,
        r#"{"type":"bogus"}"#,
    ] {
        let _ = serde_json::from_str::<DecisionQuestion>(bad_q).unwrap_err();
    }

    let a_noul: DecisionAnswer = serde_json::from_str(
        r#"{"type":"noul","probability":0.9,"verdict":"yes","unsettled":false}"#,
    )
    .unwrap();
    assert!(matches!(
        a_noul,
        DecisionAnswer::Noul {
            probability: _,
            verdict: _,
            unsettled: _
        }
    ));

    let a_choice: DecisionAnswer = serde_json::from_str(
        r#"{"type":"choice","choice":"b","confidence":0.9,"unsettled":false}"#,
    )
    .unwrap();
    assert!(matches!(
        a_choice,
        DecisionAnswer::Choice {
            choice: _,
            confidence: _,
            unsettled: _,
            probabilities: _
        }
    ));

    let a_score: DecisionAnswer =
        serde_json::from_str(r#"{"type":"score","score":0.8,"confidence":0.9,"unsettled":false}"#)
            .unwrap();
    assert!(matches!(
        a_score,
        DecisionAnswer::Score {
            score: _,
            confidence: _,
            unsettled: _,
            legend: _,
            probabilities: _
        }
    ));

    let a_refusal: DecisionAnswer =
        serde_json::from_str(r#"{"type":"refusal","reason":"out of scope","unsettled":true}"#)
            .unwrap();
    assert!(matches!(
        a_refusal,
        DecisionAnswer::Refusal {
            reason: _,
            unsettled: _
        }
    ));

    for bad_a in [r#"{"unsettled":true}"#, r#"{"type":"bogus"}"#] {
        let _ = serde_json::from_str::<DecisionAnswer>(bad_a).unwrap_err();
    }
}
