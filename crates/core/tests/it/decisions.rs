//! Integration tests for `LKP-017`: typed System-1 Decisions (`noul`, `choice`,
//! `score`), shorthand and JSON parsers, calibrated `unsettled` detection,
//! short-vs-long context routing (`<= 96 KiB` `TypeSafe` -> Perplexity; `> 96
//! KiB` Perplexity -> `TypeSafe` long-context), `400 max_tokens_exceeded`
//! automatic failover, secret-free caching, Exa inline typed Decisions +
//! dilution warning, and `fetch`/`search` `--decide` composition.

use std::collections::BTreeMap;
use std::time::Duration;

use indoc::indoc;
use lookup_core::cache::{CachePolicy, PaidMode, open_cache};
use lookup_core::client::{DecideCallOptions, FetchCallOptions, LookupClient, SearchCallOptions};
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
use tempfile::TempDir;
use unixd::cache::Policy;
use wiremock::matchers::{body_partial_json, header, header_exists, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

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
    assert!(parse_decision_specs(&["dup=A?".to_owned(), "dup=B?".to_owned()]).is_err());
    assert!(parse_decision_specs(&["empty=choice:|No options".to_owned()]).is_err());
    assert!(parse_decision_specs(&["bad=score:|No levels".to_owned()]).is_err());
    assert!(parse_questions_json("{}").is_err());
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
async fn decide_routes_short_to_typesafe_long_to_perplexity_and_caches_secret_free() {
    let ts_server = MockServer::start().await;
    let pplx_server = MockServer::start().await;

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
        typesafe: ts_server.uri(),
        perplexity: pplx_server.uri(),
    };
    let cfg = DecideConfig::default();
    let dir = TempDir::new().unwrap();
    let cache = open_cache(dir.path()).unwrap();

    // Short state (`<= 96 KiB`) routes to TypeSafe `jev-latest` and hits cache
    // on the second call.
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
    assert_eq!(first, second);
    assert_eq!(first.provider, "typesafe");
    assert_eq!(first.route, DecideRoute::Short);
    assert!(first.warnings.is_empty());
    assert!(!first.answers.get("auth").unwrap().is_unsettled());
    assert!(first.answers.get("status").unwrap().is_unsettled());

    let key = decide_cache_key(&short_query, &cfg, None, PaidMode::Allowed).unwrap();
    assert!(!key.digest().contains(TS_SECRET));
    assert!(!key.digest().contains(PPLX_SECRET));

    // Long state (`> 96 KiB`) routes to Perplexity `pplx-decider-latest`.
    let long_questions = parse_decision_specs(&["auth=Requires API key?".to_owned()]).unwrap();
    let long_query = DecideQuery {
        state: "x".repeat(100_000),
        questions: long_questions,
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

    // `--no-paid` rejects cleanly.
    let no_paid = run_decide(
        &short_query,
        &cfg,
        None,
        PaidMode::Disabled,
        &keys,
        &endpoints,
    )
    .await
    .unwrap_err();
    assert!(matches!(no_paid, DecideError::Failed(_)));

    // `--model` without explicit `--provider` rejects up front so auto-routed
    // failover never sends one provider's model name to another provider.
    let model_without_provider = run_decide(
        &DecideQuery {
            model: Some("jev-latest".to_owned()),
            ..short_query.clone()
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

    ts_server.verify().await;
    pplx_server.verify().await;
}

#[tokio::test]
async fn typesafe_max_tokens_400_fails_over_to_perplexity_or_retries_with_danger_zone_warning() {
    // Case 1: Both keys set -> short-route TypeSafe 400 `max_tokens_exceeded`
    // fails over to Perplexity `pplx-decider-latest` cleanly.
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
        questions: questions.clone(),
        model: None,
        timeout: Duration::from_secs(10),
    };
    let cfg = DecideConfig::default();
    let both_keys = PaidKeys {
        typesafe: Some(TS_SECRET.to_owned()),
        perplexity: Some(PPLX_SECRET.to_owned()),
        ..PaidKeys::default()
    };
    let failover = run_decide(
        &query,
        &cfg,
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
    assert!(failover.warnings.is_empty());
    assert!(failover.notes.iter().any(|n| n.contains("token cap")));

    // Case 2: Only TypeSafe key set -> retries with
    // `TypeSafe-Danger-Zone-Long-Context: true` and emits
    // `long_context_danger_zone` warning.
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

    let ts_only = PaidKeys {
        typesafe: Some(TS_SECRET.to_owned()),
        ..PaidKeys::default()
    };
    let retried = run_decide(
        &query,
        &cfg,
        Some(DecideProvider::Typesafe),
        PaidMode::Allowed,
        &ts_only,
        &DecideEndpoints {
            typesafe: ts_retry.uri(),
            perplexity: ts_retry.uri(),
        },
    )
    .await
    .unwrap();
    assert_eq!(retried.provider, "typesafe");
    assert_eq!(retried.route, DecideRoute::Long);
    assert_eq!(retried.warnings.len(), 1);
    assert_eq!(retried.warnings[0].code, "long_context_danger_zone");

    // Case 3: When `allow_typesafe_long_context = false`, long-route TypeSafe
    // refuses cleanly without sending the danger-zone header.
    let mut no_dz = DecideConfig::default();
    no_dz.allow_typesafe_long_context = false;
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
        &DecideEndpoints {
            typesafe: ts_retry.uri(),
            perplexity: ts_retry.uri(),
        },
    )
    .await
    .unwrap_err();
    assert!(blocked.to_string().contains("allow_typesafe_long_context"));

    ts_400.verify().await;
    pplx.verify().await;
    ts_retry.verify().await;
}

#[tokio::test]
async fn client_fetch_and_search_compose_decide_and_exa_emits_typed_decisions_and_dilution_warning()
{
    let origin = MockServer::start().await;
    let ts_server = MockServer::start().await;
    let exa_server = MockServer::start().await;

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
            "answers": {
                "auth": { "type": "noul", "noul": 0.97 }
            }
        })))
        .expect(2)
        .mount(&ts_server)
        .await;

    Mock::given(method("POST"))
        .and(path("/search"))
        .and(header("x-api-key", EXA_SECRET))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "results": [
                {
                    "title": "Service Changelog",
                    "url": "https://example.com/changelog",
                    "highlights": ["v1 endpoints deprecated; v2 requires Bearer auth."]
                }
            ],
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

    let mut cfg = Config::default();
    cfg.http.allow_private_hosts = true;
    let client = LookupClient::builder()
        .config(cfg)
        .keys(PaidKeys {
            exa: Some(EXA_SECRET.to_owned()),
            typesafe: Some(TS_SECRET.to_owned()),
            ..PaidKeys::default()
        })
        .search_endpoints(SearchEndpoints {
            exa: exa_server.uri(),
            perplexity: exa_server.uri(),
            duckduckgo: exa_server.uri(),
        })
        .decide_endpoints(DecideEndpoints {
            typesafe: ts_server.uri(),
            perplexity: ts_server.uri(),
        })
        .without_cache()
        .build()
        .unwrap();

    // 1. `fetch` with `--decide` attaches calibrated decisions against full
    //    body.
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

    // 2. `search` with Exa inline typed `choice`/`score` + `limit > 5` emits
    //    dilution warning, AND composes post-search `--decide`.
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
        Some(DecisionAnswer::Choice {
            choice,
            confidence: _,
            unsettled: false,
            probabilities: _,
        }) if choice == "deprecated"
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
            unsettled: true,
        })
    ));
    assert!(matches!(
        searched.decisions.get("auth"),
        Some(DecisionAnswer::Noul {
            probability: _,
            verdict: NoulVerdict::Yes,
            unsettled: false,
        })
    ));

    // 3. Explicit duplicate decision keys across inline `decisions` and
    //    post-search `decide` fail fast before any provider call.
    let mut dup_opts = SearchCallOptions::new("service changelog");
    dup_opts.decisions = vec!["dup=Is v2 active?".to_owned()];
    dup_opts.decide = vec!["dup=Does v2 require auth?".to_owned()];
    let dup_err = client.search(dup_opts).await.unwrap_err();
    assert!(
        dup_err
            .to_string()
            .contains("duplicate decision name `dup`"),
        "unexpected error: {dup_err}"
    );

    // 4. Unnamed specs in both inline `decisions` and post-search `decide`
    //    auto-prefix post-search keys as `decide_q1` so they never overwrite.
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
                "answers": {
                    "q1": { "type": "noul", "noul": 0.94 }
                }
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
    let unnamed_client = LookupClient::builder()
        .keys(PaidKeys {
            exa: Some(EXA_SECRET.to_owned()),
            typesafe: Some(TS_SECRET.to_owned()),
            ..PaidKeys::default()
        })
        .search_endpoints(SearchEndpoints {
            exa: unnamed_exa.uri(),
            perplexity: unnamed_exa.uri(),
            duckduckgo: unnamed_exa.uri(),
        })
        .decide_endpoints(DecideEndpoints {
            typesafe: unnamed_ts.uri(),
            perplexity: unnamed_ts.uri(),
        })
        .without_cache()
        .build()
        .unwrap();
    let mut unnamed_opts = SearchCallOptions::new("oauth docs");
    unnamed_opts.decisions = vec!["Is OAuth required?".to_owned()];
    unnamed_opts.decide = vec!["Is it deprecated?".to_owned()];
    let unnamed_res = unnamed_client.search(unnamed_opts).await.unwrap();
    assert!(matches!(
        unnamed_res.decisions.get("q1"),
        Some(DecisionAnswer::Noul {
            probability: _,
            verdict: NoulVerdict::Yes,
            unsettled: _,
        })
    ));
    assert!(matches!(
        unnamed_res.decisions.get("decide_q1"),
        Some(DecisionAnswer::Noul {
            probability: _,
            verdict: NoulVerdict::No,
            unsettled: _,
        })
    ));
    assert!(matches!(
        unnamed_res.decisions.get("future"),
        Some(DecisionAnswer::Refusal {
            reason: _,
            unsettled: true,
        })
    ));
    unnamed_exa.verify().await;
    unnamed_ts.verify().await;

    // 5. `[decide]` TOML config parsing and `ProviderKey::Typesafe`.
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

    origin.verify().await;
    ts_server.verify().await;
    exa_server.verify().await;
}
