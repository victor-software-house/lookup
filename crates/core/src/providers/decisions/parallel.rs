//! Parallel Grounded Decisions (`POST /v1/decisions`) adapter returning
//! calibrated [`DecisionAnswer`] values, token usage, and grounding citations.

use std::collections::BTreeMap;

use lookup_parallel_api::client::GroundedDecisionsV1DecisionsPostParams;
use lookup_parallel_api::types::{
    DecisionState, GroundedChoiceQuestion, GroundedDecisionRequest, GroundedDecisionRequestMode,
    GroundedDecisionRequestQuestionsValue, GroundedDecisionResponseAnswersValue,
    GroundedNoulCriteria, GroundedNoulQuestion, GroundedScoreQuestion,
};
use lookup_parallel_api::{ApiKey as ParallelKey, Client as ParallelClient};

use super::providers::ProviderCallContext;
use super::{DecideResult, DecideRoute, DecideUsage, DecisionAnswer, DecisionCalibration};
use crate::config::DecideProvider;
use crate::decisions::{DecisionQuestion, NoulCriteria};
use crate::paid_fetch::redact_secret;

pub(super) async fn call_parallel(
    ctx: &ProviderCallContext<'_>,
    route: DecideRoute,
) -> Result<DecideResult, String> {
    let key = ctx.keys.require(DecideProvider::Parallel.env_var())?;
    let api_key = ParallelKey::new(key).map_err(|err| err.to_string())?;
    let client =
        ParallelClient::new_with_client(&ctx.endpoints.parallel, ctx.http.clone(), api_key);
    let model = ctx
        .query
        .model
        .clone()
        .unwrap_or_else(|| ctx.config.parallel_model.clone());
    let mode = if model.eq_ignore_ascii_case("fast") {
        GroundedDecisionRequestMode::Fast
    } else {
        GroundedDecisionRequestMode::Unknown(model)
    };
    let questions = build_parallel_questions(&ctx.query.questions)?;

    let response = client
        .grounded_decisions_v1_decisions_post(GroundedDecisionsV1DecisionsPostParams {
            body: GroundedDecisionRequest {
                state: Some(DecisionState::Text(Box::new(ctx.query.state.clone()))),
                mode: Some(mode),
                questions,
                advanced_settings: None,
            },
        })
        .send()
        .await
        .map_err(|err| redact_secret(&err.to_string(), key))?
        .into_value();

    let answers: BTreeMap<String, DecisionAnswer> = response
        .answers
        .into_iter()
        .map(|(name, raw)| (name, decode_parallel_answer(raw, ctx.calibration)))
        .collect();
    let notes = response
        .citations
        .into_iter()
        .map(|cite| match cite.title {
            Some(title) if !title.trim().is_empty() => format!("citation: {title} ({})", cite.url),
            Some(_) | None => format!("citation: {}", cite.url),
        })
        .collect();
    Ok(DecideResult {
        provider: DecideProvider::Parallel.as_str().to_owned(),
        model: response.mode.as_str().to_owned(),
        route,
        state_bytes: ctx.query.state.len(),
        answers,
        usage: Some(DecideUsage {
            input_tokens: u64::try_from(response.usage.input_tokens).unwrap_or(0),
            output_tokens: u64::try_from(response.usage.output_tokens).unwrap_or(0),
        }),
        warnings: Vec::new(),
        notes,
        telemetry: None,
    })
}

fn build_parallel_questions(
    questions: &BTreeMap<String, DecisionQuestion>,
) -> Result<BTreeMap<String, GroundedDecisionRequestQuestionsValue>, String> {
    let mut out = BTreeMap::new();
    for (name, question) in questions {
        let wire = match question {
            DecisionQuestion::Noul {
                instructions,
                criteria,
            } => build_noul_question(name, instructions.as_deref(), criteria.as_ref())?,
            DecisionQuestion::Choice {
                instructions,
                criteria,
            } => build_choice_question(name, instructions.as_deref(), criteria)?,
            DecisionQuestion::Score {
                instructions,
                criteria,
            } => build_score_question(name, instructions.as_deref(), criteria)?,
        };
        out.insert(name.clone(), wire);
    }
    Ok(out)
}

fn build_noul_question(
    name: &str,
    instructions: Option<&str>,
    criteria: Option<&NoulCriteria>,
) -> Result<GroundedDecisionRequestQuestionsValue, String> {
    let prompt = instructions
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            format!("Parallel noul decision `{name}` requires non-empty `instructions`")
        })?;
    let wire_criteria = match criteria {
        Some(c) => {
            let t = c
                .true_criteria
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    format!(
                        "Parallel noul decision `{name}` criteria requires both `true` and `false`"
                    )
                })?;
            let f = c
                .false_criteria
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    format!(
                        "Parallel noul decision `{name}` criteria requires both `true` and `false`"
                    )
                })?;
            Some(GroundedNoulCriteria {
                true_: t.to_owned(),
                false_: f.to_owned(),
            })
        }
        None => None,
    };
    Ok(GroundedDecisionRequestQuestionsValue::Noul(Box::new(
        GroundedNoulQuestion {
            instructions: prompt.to_owned(),
            criteria: wire_criteria,
        },
    )))
}

fn build_choice_question(
    name: &str,
    instructions: Option<&str>,
    criteria: &BTreeMap<String, Option<String>>,
) -> Result<GroundedDecisionRequestQuestionsValue, String> {
    if criteria.len() < 2 {
        return Err(format!(
            "Parallel choice decision `{name}` requires at least 2 choices"
        ));
    }
    let prompt = instructions
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Select the best matching option.");
    let map = criteria
        .iter()
        .map(|(k, v)| (k.clone(), v.clone().unwrap_or_else(|| k.clone())))
        .collect();
    Ok(GroundedDecisionRequestQuestionsValue::Choice(Box::new(
        GroundedChoiceQuestion {
            instructions: prompt.to_owned(),
            criteria: map,
        },
    )))
}

fn build_score_question(
    name: &str,
    instructions: Option<&str>,
    criteria: &[String],
) -> Result<GroundedDecisionRequestQuestionsValue, String> {
    if criteria.len() < 2 {
        return Err(format!(
            "Parallel score decision `{name}` requires at least 2 rubric levels"
        ));
    }
    let prompt = instructions
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Rate against the ordered rubric.");
    Ok(GroundedDecisionRequestQuestionsValue::Score(Box::new(
        GroundedScoreQuestion {
            instructions: prompt.to_owned(),
            criteria: criteria.to_vec(),
        },
    )))
}

fn decode_parallel_answer(
    answer: GroundedDecisionResponseAnswersValue,
    calibration: DecisionCalibration,
) -> DecisionAnswer {
    match answer {
        GroundedDecisionResponseAnswersValue::Noul(v) => DecisionAnswer::noul(v.noul, calibration),
        GroundedDecisionResponseAnswersValue::Choice(v) => {
            let confidence = v
                .confidence
                .unwrap_or_else(|| v.probabilities.values().copied().fold(0.0_f64, f64::max));
            DecisionAnswer::choice(v.choice, confidence, v.probabilities, calibration)
        }
        GroundedDecisionResponseAnswersValue::Score(v) => {
            let confidence = v
                .confidence
                .unwrap_or_else(|| v.probabilities.values().copied().fold(0.0_f64, f64::max));
            DecisionAnswer::score(v.score, confidence, v.legend, v.probabilities, calibration)
        }
        GroundedDecisionResponseAnswersValue::Refusal(_) => DecisionAnswer::refusal(None),
        GroundedDecisionResponseAnswersValue::Unknown(_) => {
            DecisionAnswer::refusal(Some("unsupported Parallel answer type".to_owned()))
        }
    }
}
