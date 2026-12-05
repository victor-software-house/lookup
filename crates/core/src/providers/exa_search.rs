//! Exa `/search` provider implementation (`lite`, `auto`, `deep`, Decisions,
//! warnings, and notices).

use std::collections::{BTreeMap, HashMap};
use std::num::NonZeroU64;

use jiff::Timestamp;
use jiff::civil::Date as CivilDate;
use lookup_exa_api::types::error::ConversionError as ExaConversionError;
use lookup_exa_api::{ApiKey as ExaKey, Client as ExaClient, types as exa_types};
use reqwest::Client;
use serde_json::Value;

use super::search::{
    SearchHit, SearchQuery, SearchResult, SearchSynthesis, SynthesisCitation, SynthesisGrounding,
    resolved_exa_search_mode, validate_additional_queries,
};
use crate::cache::CallTelemetry;
use crate::config::ExaSearchMode;
use crate::decisions::{
    DecisionAnswer, DecisionCalibration, DecisionQuestion, NoulCriteria, parse_decision_specs,
};
use crate::paid_fetch::redact_secret;

pub(crate) async fn search_exa(
    http: &Client,
    base_url: &str,
    key: &str,
    request: &SearchQuery,
    since_date: Option<CivilDate>,
) -> Result<SearchResult, String> {
    let api_key = ExaKey::new(key).map_err(|err| err.to_string())?;
    let client = ExaClient::new_with_client(base_url, http.clone(), api_key);
    let (effective_mode, routing_note) = resolved_exa_search_mode(request);
    let mode = match effective_mode {
        ExaSearchMode::Lite => exa_types::SearchRequestType::Lite,
        ExaSearchMode::Auto => exa_types::SearchRequestType::Auto,
        ExaSearchMode::Deep => exa_types::SearchRequestType::Deep,
    };
    let extra_queries =
        validate_additional_queries(&request.additional_queries).map_err(|err| err.to_string())?;
    let num = NonZeroU64::new(request.limit.clamp(1, 20)).unwrap_or(NonZeroU64::MIN);
    let start_ts = match since_date {
        Some(date) => Some(
            format!("{date}T00:00:00Z")
                .parse::<Timestamp>()
                .map_err(|err| format!("failed to format `--since` timestamp: {err}"))?,
        ),
        None => None,
    };
    let contents = exa_types::ContentsOptions::builder()
        .highlights(Some(
            exa_types::ContentsOptionsHighlights::SimpleHighlightsRetrieval(true),
        ))
        .try_into()
        .map_err(|err: ExaConversionError| err.to_string())?;
    let decisions_input = build_exa_decisions(&request.decisions)?;
    let output_schema = if request.synthesize {
        let text_schema: exa_types::OutputSchemaText = exa_types::OutputSchemaText::builder()
            .type_(exa_types::OutputSchemaTextType::Text)
            .try_into()
            .map_err(|err: ExaConversionError| err.to_string())?;
        Some(exa_types::SearchRequestOutputSchema::Text(text_schema))
    } else {
        None
    };

    let response = client
        .search()
        .body_map(|mut body| {
            body = body
                .query(request.query.clone())
                .type_(Some(mode))
                .num_results(Some(num))
                .contents(Some(contents));
            if !extra_queries.is_empty() {
                body = body.additional_queries(Some(extra_queries));
            }
            if !request.include_domains.is_empty() {
                body = body.include_domains(Some(request.include_domains.clone()));
            }
            if !request.exclude_domains.is_empty() {
                body = body.exclude_domains(Some(request.exclude_domains.clone()));
            }
            if let Some(ts) = start_ts {
                body = body.start_published_date(Some(ts));
            }
            if let Some(decisions) = decisions_input {
                body = body.decisions(Some(decisions));
            }
            if let Some(schema) = output_schema {
                body = body.output_schema(Some(schema));
            }
            body
        })
        .send()
        .await
        .map_err(|err| redact_secret(&err.to_string(), key))?
        .into_inner();

    decode_exa_search_response(request, effective_mode, routing_note, response)
}

fn decode_exa_search_response(
    request: &SearchQuery,
    effective_mode: ExaSearchMode,
    routing_note: Option<String>,
    response: exa_types::SearchResponse,
) -> Result<SearchResult, String> {
    let (raw_results, raw_decisions, raw_warnings, raw_notices, raw_cost, synthesis) =
        match response {
            exa_types::SearchResponse::ResultsResponse(res) => (
                res.results,
                res.decisions,
                res.warnings,
                res.notices,
                res.cost_dollars,
                None,
            ),
            exa_types::SearchResponse::SynthesisResponse(res) => (
                res.results,
                res.decisions,
                res.warnings,
                res.notices,
                res.cost_dollars,
                Some(decode_exa_synthesis(res.output)),
            ),
        };
    let cost_usd = raw_cost.and_then(|cost| cost.total).map(f64::from);
    let mut notes = Vec::new();
    if let Some(note) = routing_note {
        notes.push(note);
    }
    for warning in raw_warnings {
        notes.push(format!(
            "exa warning ({}): {}",
            warning.code, warning.message
        ));
    }
    for notice in raw_notices {
        notes.push(format!("exa notice ({}): {}", notice.code, notice.message));
    }
    if request.synthesize && synthesis.is_none() {
        notes.push("exa returned ranked results without synthesis output".to_owned());
    }
    if request.decisions.len() >= 2 && request.limit <= request.exa_dilution_limit {
        let hint = if request.additional_queries.is_empty() {
            "consider raising `--limit` (10..20) and adding `--additional-query`"
        } else {
            "consider raising `--limit` (10..20)"
        };
        notes.push(format!(
            "multi-claim Exa decisions ran with limit={}; {hint} for higher multi-claim and survey recall (note: large hit pools can dilute per-claim decision confidence)",
            request.limit
        ));
    }
    if !request.decisions.is_empty() && request.limit > request.exa_dilution_limit {
        notes.push(format!(
            "exa decision dilution warning: limit={} exceeds decide.exa_dilution_limit={} (large result sets dilute Exa inline decision confidence; consider `--limit <= {}` or `lookup fetch --decide`)",
            request.limit, request.exa_dilution_limit, request.exa_dilution_limit
        ));
    }
    let has_synthesis = synthesis
        .as_ref()
        .is_some_and(|syn| !syn.content.trim().is_empty());
    if raw_results.is_empty() && raw_decisions.is_none() && !has_synthesis {
        return Err("Exa returned no results".to_owned());
    }
    let decisions = decode_exa_decisions(raw_decisions, request.calibration);
    let hits = raw_results
        .into_iter()
        .map(|item| {
            let snippet = if item.highlights.is_empty() {
                item.text.unwrap_or_default()
            } else {
                item.highlights.join(" ... ")
            };
            SearchHit {
                title: item.title,
                url: item.url,
                snippet,
                published_date: item.published_date.map(|ts| ts.to_string()),
            }
        })
        .collect();
    let method = if request.synthesize {
        format!("exa-{effective_mode}-synthesis")
    } else {
        format!("exa-{effective_mode}")
    };
    Ok(SearchResult {
        query: request.query.clone(),
        method,
        results: hits,
        decisions,
        synthesis,
        notes,
        telemetry: CallTelemetry::from_upstream_cost(cost_usd),
    })
}

fn decode_exa_synthesis(output: exa_types::SearchSynthesisOutputOutput) -> SearchSynthesis {
    let content = match output.content {
        exa_types::SearchSynthesisOutputOutputContent::String(text) => text,
        exa_types::SearchSynthesisOutputOutputContent::Object(map) => {
            let ordered: BTreeMap<String, Value> = map.into_iter().collect();
            serde_json::to_string_pretty(&ordered).unwrap_or_default()
        }
    };
    let grounding = output
        .grounding
        .into_iter()
        .map(|item| SynthesisGrounding {
            field: item.field,
            confidence: item.confidence.to_string(),
            citations: item
                .citations
                .into_iter()
                .map(|cite| SynthesisCitation {
                    title: cite.title,
                    url: cite.url,
                })
                .collect(),
        })
        .collect();
    SearchSynthesis { content, grounding }
}

pub(crate) fn validate_decisions(raw: &[String]) -> Result<(), String> {
    build_exa_decisions(raw).map(|_| ())
}

fn build_exa_decisions(raw: &[String]) -> Result<Option<exa_types::DecisionsInput>, String> {
    if raw.is_empty() {
        return Ok(None);
    }
    let parsed = parse_decision_specs(raw)?;
    let mut questions = HashMap::new();
    for (name, question) in parsed {
        let exa_question = to_exa_decision_question(&name, question)?;
        questions.insert(name, exa_question);
    }
    let input: exa_types::DecisionsInput = exa_types::DecisionsInput::builder()
        .questions(questions)
        .try_into()
        .map_err(|err: ExaConversionError| err.to_string())?;
    Ok(Some(input))
}

fn to_exa_decision_question(
    name: &str,
    question: DecisionQuestion,
) -> Result<exa_types::DecisionQuestion, String> {
    match question {
        DecisionQuestion::Noul {
            instructions,
            criteria,
        } => to_exa_noul_question(name, instructions, criteria),
        DecisionQuestion::Choice {
            instructions,
            criteria,
        } => to_exa_choice_question(name, instructions, criteria),
        DecisionQuestion::Score {
            instructions,
            criteria,
        } => to_exa_score_question(name, instructions, criteria),
    }
}

fn to_exa_noul_question(
    name: &str,
    instructions: Option<String>,
    criteria: Option<NoulCriteria>,
) -> Result<exa_types::DecisionQuestion, String> {
    let prompt = instructions.ok_or_else(|| {
        format!("Exa noul `--decision` `{name}` requires non-empty `instructions`")
    })?;
    let parsed_instr: exa_types::DecisionNoulQuestionInstructions = prompt
        .parse()
        .map_err(|err| format!("invalid `--decision` prompt for `{name}`: {err}"))?;
    let exa_criteria = match criteria {
        Some(crit) => {
            let true_str = crit.true_criteria.ok_or_else(|| {
                format!("Exa noul `--decision` `{name}` criteria requires both `true` and `false`")
            })?;
            let false_str = crit.false_criteria.ok_or_else(|| {
                format!("Exa noul `--decision` `{name}` criteria requires both `true` and `false`")
            })?;
            let built: exa_types::DecisionNoulQuestionCriteria =
                exa_types::DecisionNoulQuestionCriteria::builder()
                    .true_(
                        true_str
                            .parse::<exa_types::DecisionNoulQuestionCriteriaTrue>()
                            .map_err(|err| {
                                format!("invalid `true` criteria for `{name}`: {err}")
                            })?,
                    )
                    .false_(
                        false_str
                            .parse::<exa_types::DecisionNoulQuestionCriteriaFalse>()
                            .map_err(|err| {
                                format!("invalid `false` criteria for `{name}`: {err}")
                            })?,
                    )
                    .try_into()
                    .map_err(|err: ExaConversionError| err.to_string())?;
            Some(built)
        }
        None => None,
    };
    let built: exa_types::DecisionNoulQuestion = exa_types::DecisionNoulQuestion::builder()
        .type_(exa_types::DecisionNoulQuestionType::Noul)
        .instructions(parsed_instr)
        .criteria(exa_criteria)
        .try_into()
        .map_err(|err: ExaConversionError| err.to_string())?;
    Ok(exa_types::DecisionQuestion::NoulQuestion(built))
}

fn to_exa_choice_question(
    name: &str,
    instructions: Option<String>,
    criteria: BTreeMap<String, Option<String>>,
) -> Result<exa_types::DecisionQuestion, String> {
    if criteria.len() < 2 {
        return Err(format!(
            "Exa choice `--decision` `{name}` requires at least 2 choices"
        ));
    }
    let prompt = instructions.unwrap_or_else(|| "Select the best matching option.".to_owned());
    let parsed_instr: exa_types::DecisionChoiceQuestionInstructions = prompt
        .parse()
        .map_err(|err| format!("invalid `--decision` prompt for `{name}`: {err}"))?;
    let mut exa_criteria = HashMap::new();
    for (choice_label, desc) in criteria {
        let text = desc.unwrap_or_else(|| choice_label.clone());
        let val: exa_types::DecisionChoiceQuestionCriteriaValue = text
            .parse()
            .map_err(|err| format!("invalid choice `{choice_label}` for `{name}`: {err}"))?;
        exa_criteria.insert(choice_label, val);
    }
    let built: exa_types::DecisionChoiceQuestion = exa_types::DecisionChoiceQuestion::builder()
        .type_(exa_types::DecisionChoiceQuestionType::Choice)
        .instructions(parsed_instr)
        .criteria(exa_criteria)
        .try_into()
        .map_err(|err: ExaConversionError| err.to_string())?;
    Ok(exa_types::DecisionQuestion::ChoiceQuestion(built))
}

fn to_exa_score_question(
    name: &str,
    instructions: Option<String>,
    criteria: Vec<String>,
) -> Result<exa_types::DecisionQuestion, String> {
    if criteria.len() < 2 {
        return Err(format!(
            "Exa score `--decision` `{name}` requires at least 2 rubric levels"
        ));
    }
    let prompt = instructions.unwrap_or_else(|| "Rate against the ordered rubric.".to_owned());
    let parsed_instr: exa_types::DecisionScoreQuestionInstructions = prompt
        .parse()
        .map_err(|err| format!("invalid `--decision` prompt for `{name}`: {err}"))?;
    let mut exa_criteria = Vec::with_capacity(criteria.len());
    for level in criteria {
        let item: exa_types::DecisionScoreQuestionCriteriaItem = level
            .parse()
            .map_err(|err| format!("invalid rubric level for `{name}`: {err}"))?;
        exa_criteria.push(item);
    }
    let built: exa_types::DecisionScoreQuestion = exa_types::DecisionScoreQuestion::builder()
        .type_(exa_types::DecisionScoreQuestionType::Score)
        .instructions(parsed_instr)
        .criteria(exa_criteria)
        .try_into()
        .map_err(|err: ExaConversionError| err.to_string())?;
    Ok(exa_types::DecisionQuestion::ScoreQuestion(built))
}

fn decode_exa_decisions(
    output: Option<exa_types::SearchDecisionsOutput>,
    calibration: DecisionCalibration,
) -> BTreeMap<String, DecisionAnswer> {
    let mut out = BTreeMap::new();
    let Some(decisions) = output else {
        return out;
    };
    for (name, answer) in decisions.answers {
        let decoded = match answer {
            exa_types::DecisionAnswerOutput::NoulAnswerOutput(v) => {
                DecisionAnswer::noul(v.noul, calibration)
            }
            exa_types::DecisionAnswerOutput::ChoiceAnswerOutput(v) => DecisionAnswer::choice(
                v.choice,
                v.confidence,
                v.probabilities.into_iter().collect(),
                calibration,
            ),
            exa_types::DecisionAnswerOutput::ScoreAnswerOutput(v) => DecisionAnswer::score(
                v.score,
                v.confidence,
                v.legend.into_iter().collect(),
                v.probabilities.into_iter().collect(),
                calibration,
            ),
            exa_types::DecisionAnswerOutput::RefusalOutput(_) => DecisionAnswer::refusal(None),
        };
        out.insert(name, decoded);
    }
    out
}
