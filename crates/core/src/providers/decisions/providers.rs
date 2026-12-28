//! Decider provider adapters (`TypeSafe` System One and Perplexity Decisions)
//! and empirically calibrated short-vs-long context routing.

use std::collections::BTreeMap;

use lookup_perplexity_api::client::DecisionsV1DecisionsPostParams;
use lookup_perplexity_api::types::{
    Answer as PplxAnswer, ChoiceQuestion as PplxChoiceQuestion, DecisionsRequest,
    NoulCriteria as PplxNoulCriteria, NoulQuestion as PplxNoulQuestion, Question as PplxQuestion,
    ScoreAnswerLegendValue as PplxLegendValue, ScoreQuestion as PplxScoreQuestion,
};
use lookup_perplexity_api::{ApiKey as PerplexityKey, Client as PerplexityClient};
use lookup_typesafe_api::client::{SystemoneV1SystemonePostError, SystemoneV1SystemonePostParams};
use lookup_typesafe_api::types::{
    Answer as TsAnswer, ChoiceQuestion as TsChoiceQuestion, HttpBadRequestErrorDetail,
    NoulCriteria as TsNoulCriteria, NoulQuestion as TsNoulQuestion, Question as TsQuestion,
    ScoreAnswerLegendValue as TsLegendValue, ScoreQuestion as TsScoreQuestion, SystemOneRequest,
    SystemoneV1SystemonePostTypeSafeDangerZoneImages,
};
use lookup_typesafe_api::{
    ApiKey as TypesafeKey, Client as TypesafeClient, Error as TypesafeError,
};
use reqwest::Client;
use serde_json::Value;

use super::parallel::call_parallel;
use super::{
    DecideEndpoints, DecideError, DecideQuery, DecideResult, DecideRoute, DecideUsage,
    DecisionAnswer, DecisionCalibration, DecisionQuestion, DecisionWarning, validate_question,
};
use crate::cache::PaidMode;
use crate::config::{DecideConfig, DecideProvider};
use crate::paid_fetch::{PaidKeys, build_paid_client, redact_secret};

const LONG_CONTEXT_WARNING_CODE: &str = "long_context_danger_zone";
const LONG_CONTEXT_WARNING_MSG: &str = "TypeSafe evaluated this request with `TypeSafe-Danger-Zone-Long-Context: true` (upstream marks long-context accuracy experimental)";

#[derive(Clone, Copy, PartialEq, Eq)]
enum LongContextHeader {
    Default,
    DangerZone,
}

enum TypesafeFailure {
    MaxTokensExceeded(String),
    Other(String),
}

pub(super) struct ProviderCallContext<'a> {
    pub(super) http: &'a Client,
    pub(super) query: &'a DecideQuery,
    pub(super) config: &'a DecideConfig,
    pub(super) calibration: DecisionCalibration,
    pub(super) keys: &'a PaidKeys,
    pub(super) endpoints: &'a DecideEndpoints,
}

/// Evaluates `request.questions` against `request.state` in one batched
/// provider request, applying short-vs-long context routing and automatic
/// `400 max_tokens_exceeded` failover.
///
/// # Errors
///
/// Returns [`DecideError::InvalidInput`] on empty state or invalid questions,
/// or [`DecideError::Failed`] when `--no-paid` blocks all providers or every
/// candidate fails.
pub async fn run_decide(
    request: &DecideQuery,
    config: &DecideConfig,
    only: Option<DecideProvider>,
    paid: PaidMode,
    keys: &PaidKeys,
    endpoints: &DecideEndpoints,
) -> Result<DecideResult, DecideError> {
    validate_query(request)?;
    if request.model.is_some() && only.is_none() {
        return Err(DecideError::InvalidInput(
            "`--model` requires an explicit `--provider` (`typesafe`, `perplexity`, or `parallel`)"
                .to_owned(),
        ));
    }
    let http = build_paid_client(request.timeout).map_err(|err| DecideError::HttpClientInit {
        detail: err.to_string(),
    })?;
    let ctx = ProviderCallContext {
        http: &http,
        query: request,
        config,
        calibration: DecisionCalibration::from_config(config),
        keys,
        endpoints,
    };
    let initial_route = if request.state.len() > config.long_context_bytes {
        DecideRoute::Long
    } else {
        DecideRoute::Short
    };

    if let Some(provider) = only {
        return run_explicit_provider(&ctx, provider, initial_route, paid).await;
    }
    run_auto_routed(&ctx, initial_route, paid).await
}

fn validate_query(request: &DecideQuery) -> Result<(), DecideError> {
    if request.state.trim().is_empty() {
        return Err(DecideError::InvalidInput(
            "decision input state must not be empty".to_owned(),
        ));
    }
    if request.questions.is_empty() {
        return Err(DecideError::InvalidInput(
            "provide at least one decision question".to_owned(),
        ));
    }
    for (name, question) in &request.questions {
        validate_question(name, question).map_err(DecideError::InvalidInput)?;
    }
    Ok(())
}

async fn run_explicit_provider(
    ctx: &ProviderCallContext<'_>,
    provider: DecideProvider,
    route: DecideRoute,
    paid: PaidMode,
) -> Result<DecideResult, DecideError> {
    if paid == PaidMode::Disabled {
        return Err(DecideError::PaidDisabled {
            provider: provider.as_str(),
        });
    }
    if !ctx.keys.has(provider.env_var()) {
        return Err(DecideError::MissingApiKey {
            provider: provider.as_str(),
            env_var: provider.env_var(),
        });
    }
    match provider {
        DecideProvider::Typesafe => run_explicit_typesafe(ctx, route).await,
        DecideProvider::Perplexity => {
            call_perplexity(ctx, route)
                .await
                .map_err(|detail| DecideError::ProviderFailed {
                    provider: "perplexity",
                    detail,
                })
        }
        DecideProvider::Parallel => {
            call_parallel(ctx, route)
                .await
                .map_err(|detail| DecideError::ProviderFailed {
                    provider: "parallel",
                    detail,
                })
        }
    }
}

async fn run_explicit_typesafe(
    ctx: &ProviderCallContext<'_>,
    route: DecideRoute,
) -> Result<DecideResult, DecideError> {
    if route == DecideRoute::Long {
        if !ctx.config.allow_typesafe_long_context {
            return Err(DecideError::Failed(
                "typesafe: input exceeds `decide.long_context_bytes` and `decide.allow_typesafe_long_context` is false".to_owned(),
            ));
        }
        return call_typesafe(ctx, DecideRoute::Long, LongContextHeader::DangerZone)
            .await
            .map_err(|err| DecideError::ProviderFailed {
                provider: "typesafe",
                detail: typesafe_err_msg(err),
            });
    }
    match call_typesafe(ctx, DecideRoute::Short, LongContextHeader::Default).await {
        Ok(result) => Ok(result),
        Err(TypesafeFailure::MaxTokensExceeded(detail)) => {
            if !ctx.config.allow_typesafe_long_context {
                return Err(DecideError::LongContextDisabled { detail });
            }
            let mut result = call_typesafe(ctx, DecideRoute::Long, LongContextHeader::DangerZone)
                .await
                .map_err(|err| DecideError::ProviderFailed {
                    provider: "typesafe",
                    detail: typesafe_err_msg(err),
                })?;
            result.notes.insert(
                0,
                "typesafe hit default token limit; retried with long-context opt-in".to_owned(),
            );
            Ok(result)
        }
        Err(TypesafeFailure::Other(detail)) => Err(DecideError::ProviderFailed {
            provider: "typesafe",
            detail,
        }),
    }
}

enum AutoTypesafeStep {
    Done(Box<DecideResult>),
    TokenCap { note: String, error: String },
    Skipped { note: String, error: String },
}

async fn try_auto_typesafe(
    ctx: &ProviderCallContext<'_>,
    initial_route: DecideRoute,
) -> AutoTypesafeStep {
    if initial_route == DecideRoute::Long {
        if !ctx.config.allow_typesafe_long_context {
            let reason =
                "skipped typesafe: `decide.allow_typesafe_long_context` is false".to_owned();
            return AutoTypesafeStep::Skipped {
                note: reason.clone(),
                error: reason,
            };
        }
        return match call_typesafe(ctx, DecideRoute::Long, LongContextHeader::DangerZone).await {
            Ok(res) => AutoTypesafeStep::Done(Box::new(res)),
            Err(err) => {
                let msg = typesafe_err_msg(err);
                AutoTypesafeStep::Skipped {
                    note: format!("skipped typesafe: {msg}"),
                    error: format!("typesafe: {msg}"),
                }
            }
        };
    }
    match call_typesafe(ctx, DecideRoute::Short, LongContextHeader::Default).await {
        Ok(res) => AutoTypesafeStep::Done(Box::new(res)),
        Err(TypesafeFailure::MaxTokensExceeded(msg)) => AutoTypesafeStep::TokenCap {
            note: format!(
                "typesafe hit default token cap ({msg}); failing over to long-context route"
            ),
            error: format!("typesafe: {msg}"),
        },
        Err(TypesafeFailure::Other(msg)) => AutoTypesafeStep::Skipped {
            note: format!("skipped typesafe: {msg}"),
            error: format!("typesafe: {msg}"),
        },
    }
}

async fn run_auto_routed(
    ctx: &ProviderCallContext<'_>,
    initial_route: DecideRoute,
    paid: PaidMode,
) -> Result<DecideResult, DecideError> {
    if paid == PaidMode::Disabled {
        return Err(DecideError::Failed(
            "decisions require a paid decider provider and `--no-paid` is set".to_owned(),
        ));
    }
    let order = match initial_route {
        DecideRoute::Short => &ctx.config.short_order,
        DecideRoute::Long => &ctx.config.long_order,
    };
    let mut notes = Vec::new();
    let mut last_error: Option<String> = None;
    let mut typesafe_hit_token_cap = false;

    for &provider in order {
        if !ctx.keys.has(provider.env_var()) {
            let reason = format!("skipped {}: `{}` is not set", provider, provider.env_var());
            last_error = Some(reason.clone());
            notes.push(reason);
            continue;
        }
        match provider {
            DecideProvider::Typesafe => match try_auto_typesafe(ctx, initial_route).await {
                AutoTypesafeStep::Done(mut res) => {
                    res.notes.splice(0..0, notes);
                    return Ok(*res);
                }
                AutoTypesafeStep::TokenCap { note, error } => {
                    typesafe_hit_token_cap = true;
                    notes.push(note);
                    last_error = Some(error);
                }
                AutoTypesafeStep::Skipped { note, error } => {
                    notes.push(note);
                    last_error = Some(error);
                }
            },
            DecideProvider::Perplexity => {
                let effective_route =
                    if typesafe_hit_token_cap { DecideRoute::Long } else { initial_route };
                match call_perplexity(ctx, effective_route).await {
                    Ok(mut res) => {
                        res.notes.splice(0..0, notes);
                        return Ok(res);
                    }
                    Err(msg) => {
                        notes.push(format!("skipped perplexity: {msg}"));
                        last_error = Some(format!("perplexity: {msg}"));
                    }
                }
            }
            DecideProvider::Parallel => {
                let effective_route =
                    if typesafe_hit_token_cap { DecideRoute::Long } else { initial_route };
                match call_parallel(ctx, effective_route).await {
                    Ok(mut res) => {
                        res.notes.splice(0..0, notes);
                        return Ok(res);
                    }
                    Err(msg) => {
                        notes.push(format!("skipped parallel: {msg}"));
                        last_error = Some(format!("parallel: {msg}"));
                    }
                }
            }
        }
    }

    if typesafe_hit_token_cap
        && ctx.config.allow_typesafe_long_context
        && ctx.keys.has(DecideProvider::Typesafe.env_var())
    {
        match call_typesafe(ctx, DecideRoute::Long, LongContextHeader::DangerZone).await {
            Ok(mut res) => {
                res.notes.splice(0..0, notes);
                return Ok(res);
            }
            Err(err) => {
                let msg = typesafe_err_msg(err);
                notes.push(format!("typesafe long-context retry failed: {msg}"));
                last_error = Some(format!("typesafe: {msg}"));
            }
        }
    }

    let detail = if notes.is_empty() {
        last_error.unwrap_or_else(|| "no decide providers configured".to_owned())
    } else {
        notes.join("; ")
    };
    Err(DecideError::Failed(detail))
}

async fn call_typesafe(
    ctx: &ProviderCallContext<'_>,
    route: DecideRoute,
    long_context: LongContextHeader,
) -> Result<DecideResult, TypesafeFailure> {
    let key = ctx
        .keys
        .require(DecideProvider::Typesafe.env_var())
        .map_err(TypesafeFailure::Other)?;
    let api_key = TypesafeKey::new(key).map_err(|err| TypesafeFailure::Other(err.to_string()))?;
    let client =
        TypesafeClient::new_with_client(&ctx.endpoints.typesafe, ctx.http.clone(), api_key);
    let model = ctx
        .query
        .model
        .clone()
        .unwrap_or_else(|| ctx.config.typesafe_model.clone());
    let questions = build_typesafe_questions(&ctx.query.questions);

    let long_context_header = (long_context == LongContextHeader::DangerZone)
        .then_some(SystemoneV1SystemonePostTypeSafeDangerZoneImages::True);
    let response = client
        .systemone_v1_systemone_post(SystemoneV1SystemonePostParams {
            model: None,
            type_safe_danger_zone_images: None,
            type_safe_danger_zone_long_context: long_context_header,
            body: SystemOneRequest {
                assets: None,
                model: Some(model),
                state: TsLegendValue::Text(Box::new(ctx.query.state.clone())),
                questions,
            },
        })
        .send()
        .await
        .map_err(|err| classify_typesafe_error(&err, key))?
        .into_value();

    let answers: BTreeMap<String, DecisionAnswer> = response
        .answers
        .into_iter()
        .map(|(name, raw)| (name, decode_typesafe_answer(raw, ctx.calibration)))
        .collect();
    let warnings = if long_context == LongContextHeader::DangerZone {
        vec![DecisionWarning {
            code: LONG_CONTEXT_WARNING_CODE.to_owned(),
            message: LONG_CONTEXT_WARNING_MSG.to_owned(),
        }]
    } else {
        Vec::new()
    };
    Ok(DecideResult {
        provider: DecideProvider::Typesafe.as_str().to_owned(),
        model: response.model,
        route,
        state_bytes: ctx.query.state.len(),
        answers,
        usage: Some(DecideUsage {
            input_tokens: u64::try_from(response.usage.input_tokens).unwrap_or(0),
            output_tokens: u64::try_from(response.usage.output_tokens).unwrap_or(0),
        }),
        warnings,
        notes: Vec::new(),
        telemetry: None,
    })
}

fn classify_typesafe_error(
    err: &TypesafeError<SystemoneV1SystemonePostError>,
    key: &str,
) -> TypesafeFailure {
    if let TypesafeError::Declared(resp) = err
        && resp.status().as_u16() == 400
        && let SystemoneV1SystemonePostError::BadRequest(bad) = resp.value()
        && let HttpBadRequestErrorDetail::AnyMap(map) = &bad.detail
        && map
            .get("error_type")
            .and_then(Value::as_str)
            .is_some_and(|kind| kind == "max_tokens_exceeded")
    {
        let message = map
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("max_tokens_exceeded");
        return TypesafeFailure::MaxTokensExceeded(redact_secret(message, key));
    }
    TypesafeFailure::Other(redact_secret(&err.to_string(), key))
}

fn typesafe_err_msg(failure: TypesafeFailure) -> String {
    match failure {
        TypesafeFailure::MaxTokensExceeded(msg) | TypesafeFailure::Other(msg) => msg,
    }
}

fn build_typesafe_questions(
    questions: &BTreeMap<String, DecisionQuestion>,
) -> BTreeMap<String, TsQuestion> {
    questions
        .iter()
        .map(|(name, question)| {
            let wire = match question {
                DecisionQuestion::Noul {
                    instructions,
                    criteria,
                } => TsQuestion::Noul(Box::new(TsNoulQuestion {
                    instructions: instructions
                        .clone()
                        .map(|text| TsLegendValue::Text(Box::new(text))),
                    criteria: criteria.as_ref().map(|c| TsNoulCriteria {
                        true_: c
                            .true_criteria
                            .clone()
                            .map(|text| TsLegendValue::Text(Box::new(text))),
                        false_: c
                            .false_criteria
                            .clone()
                            .map(|text| TsLegendValue::Text(Box::new(text))),
                    }),
                })),
                DecisionQuestion::Choice {
                    instructions,
                    criteria,
                } => TsQuestion::Choice(Box::new(TsChoiceQuestion {
                    instructions: instructions
                        .clone()
                        .map(|text| TsLegendValue::Text(Box::new(text))),
                    criteria: criteria
                        .iter()
                        .map(|(k, v)| {
                            (
                                k.clone(),
                                v.clone().map(|text| TsLegendValue::Text(Box::new(text))),
                            )
                        })
                        .collect(),
                })),
                DecisionQuestion::Score {
                    instructions,
                    criteria,
                } => TsQuestion::Score(Box::new(TsScoreQuestion {
                    instructions: instructions
                        .clone()
                        .map(|text| TsLegendValue::Text(Box::new(text))),
                    criteria: criteria
                        .iter()
                        .cloned()
                        .map(|text| TsLegendValue::Text(Box::new(text)))
                        .collect(),
                })),
            };
            (name.clone(), wire)
        })
        .collect()
}

fn render_ts_legend(val: TsLegendValue) -> String {
    match val {
        TsLegendValue::Text(text) => *text,
        TsLegendValue::AnyMap(map) => Value::Object(map.into_iter().collect()).to_string(),
        TsLegendValue::AnyList(arr) => Value::Array(*arr).to_string(),
        TsLegendValue::Unknown(raw) => raw.to_string(),
    }
}

fn decode_typesafe_answer(answer: TsAnswer, calibration: DecisionCalibration) -> DecisionAnswer {
    match answer {
        TsAnswer::Noul(v) => DecisionAnswer::noul(v.noul, calibration),
        TsAnswer::Choice(v) => {
            DecisionAnswer::choice(v.choice, v.confidence, v.probabilities, calibration)
        }
        TsAnswer::Score(v) => {
            let legend = v
                .legend
                .into_iter()
                .map(|(k, val)| (k, render_ts_legend(val)))
                .collect();
            DecisionAnswer::score(v.score, v.confidence, legend, v.probabilities, calibration)
        }
        TsAnswer::Box_(_) => DecisionAnswer::refusal(Some(
            "box answers are not supported in text mode".to_owned(),
        )),
        TsAnswer::Unknown(_) => {
            DecisionAnswer::refusal(Some("unsupported TypeSafe answer type".to_owned()))
        }
    }
}

async fn call_perplexity(
    ctx: &ProviderCallContext<'_>,
    route: DecideRoute,
) -> Result<DecideResult, String> {
    let key = ctx.keys.require(DecideProvider::Perplexity.env_var())?;
    let api_key = PerplexityKey::new(key).map_err(|err| err.to_string())?;
    let client =
        PerplexityClient::new_with_client(&ctx.endpoints.perplexity, ctx.http.clone(), api_key);
    let model = ctx.query.model.clone().unwrap_or_else(|| match route {
        DecideRoute::Short => ctx.config.perplexity_short_model.clone(),
        DecideRoute::Long => ctx.config.perplexity_long_model.clone(),
    });
    let questions = build_perplexity_questions(&ctx.query.questions);

    let response = client
        .decisions_v1_decisions_post(DecisionsV1DecisionsPostParams {
            body: DecisionsRequest {
                model,
                state: PplxLegendValue::Text(Box::new(ctx.query.state.clone())),
                questions,
                max_staleness: None,
                mode: None,
            },
        })
        .send()
        .await
        .map_err(|err| redact_secret(&err.to_string(), key))?
        .into_value();

    let answers: BTreeMap<String, DecisionAnswer> = response
        .answers
        .into_iter()
        .map(|(name, raw)| (name, decode_perplexity_answer(raw, ctx.calibration)))
        .collect();
    Ok(DecideResult {
        provider: DecideProvider::Perplexity.as_str().to_owned(),
        model: response.model,
        route,
        state_bytes: ctx.query.state.len(),
        answers,
        usage: Some(DecideUsage {
            input_tokens: u64::try_from(response.usage.input_tokens).unwrap_or(0),
            output_tokens: u64::try_from(response.usage.output_tokens).unwrap_or(0),
        }),
        warnings: Vec::new(),
        notes: Vec::new(),
        telemetry: None,
    })
}

fn build_perplexity_questions(
    questions: &BTreeMap<String, DecisionQuestion>,
) -> BTreeMap<String, PplxQuestion> {
    questions
        .iter()
        .map(|(name, question)| {
            let wire = match question {
                DecisionQuestion::Noul {
                    instructions,
                    criteria,
                } => PplxQuestion::Noul(Box::new(PplxNoulQuestion {
                    instructions: instructions
                        .clone()
                        .map(|text| PplxLegendValue::Text(Box::new(text))),
                    criteria: criteria.as_ref().map(|c| PplxNoulCriteria {
                        true_: c
                            .true_criteria
                            .clone()
                            .map(|text| PplxLegendValue::Text(Box::new(text))),
                        false_: c
                            .false_criteria
                            .clone()
                            .map(|text| PplxLegendValue::Text(Box::new(text))),
                    }),
                })),
                DecisionQuestion::Choice {
                    instructions,
                    criteria,
                } => PplxQuestion::Choice(Box::new(PplxChoiceQuestion {
                    instructions: instructions
                        .clone()
                        .map(|text| PplxLegendValue::Text(Box::new(text))),
                    criteria: criteria
                        .iter()
                        .map(|(k, v)| {
                            (
                                k.clone(),
                                v.clone().map(|text| PplxLegendValue::Text(Box::new(text))),
                            )
                        })
                        .collect(),
                })),
                DecisionQuestion::Score {
                    instructions,
                    criteria,
                } => PplxQuestion::Score(Box::new(PplxScoreQuestion {
                    instructions: instructions
                        .clone()
                        .map(|text| PplxLegendValue::Text(Box::new(text))),
                    criteria: criteria
                        .iter()
                        .cloned()
                        .map(|text| PplxLegendValue::Text(Box::new(text)))
                        .collect(),
                })),
            };
            (name.clone(), wire)
        })
        .collect()
}

fn decode_perplexity_answer(
    answer: PplxAnswer,
    calibration: DecisionCalibration,
) -> DecisionAnswer {
    match answer {
        PplxAnswer::Noul(v) => DecisionAnswer::noul(v.noul, calibration),
        PplxAnswer::Choice(v) => {
            DecisionAnswer::choice(v.choice, v.confidence, v.probabilities, calibration)
        }
        PplxAnswer::Score(v) => {
            let legend = v
                .legend
                .into_iter()
                .map(|(k, val)| {
                    let rendered = match val {
                        PplxLegendValue::Text(s) => *s,
                        PplxLegendValue::AnyMap(map) => {
                            Value::Object(map.into_iter().collect()).to_string()
                        }
                        PplxLegendValue::AnyList(arr) => Value::Array(*arr).to_string(),
                        PplxLegendValue::Unknown(raw) => raw.to_string(),
                    };
                    (k, rendered)
                })
                .collect();
            DecisionAnswer::score(v.score, v.confidence, legend, v.probabilities, calibration)
        }
        PplxAnswer::Locate(_) => DecisionAnswer::refusal(Some(
            "locate answers are not supported in text mode".to_owned(),
        )),
        PplxAnswer::Unknown(_) => {
            DecisionAnswer::refusal(Some("unsupported Perplexity answer type".to_owned()))
        }
    }
}

#[cfg(test)]
mod tests;
