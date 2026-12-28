//! Exa `/search` provider implementation (`lite`, `auto`, `deep`, Decisions,
//! warnings, and notices).

use std::collections::BTreeMap;

use jiff::Timestamp;
use jiff::civil::Date as CivilDate;
use lookup_exa_api::client::SearchParams;
use lookup_exa_api::types::{
    AnswerResponseAnswer, ContentsOptions, ContentsOptionsHighlights0, DecisionAnswerOutput,
    DecisionChoiceQuestion, DecisionNoulQuestion, DecisionNoulQuestionCriteria,
    DecisionQuestion as ExaDecisionQuestion, DecisionScoreQuestion, DecisionsInput,
    SearchDecisionsOutput, SearchRequest, SearchRequestOutputSchema0, SearchRequestType,
    SearchResponse, SearchSynthesisOutputOutput,
};
use lookup_exa_api::{ApiKey as ExaKey, Client as ExaClient};
use reqwest::Client;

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
        ExaSearchMode::Lite => SearchRequestType::Lite,
        ExaSearchMode::Auto => SearchRequestType::Auto,
        ExaSearchMode::Deep => SearchRequestType::Deep,
    };
    let extra_queries =
        validate_additional_queries(&request.additional_queries).map_err(|err| err.to_string())?;
    let num = request.limit.clamp(1, 20);
    let start_ts = match since_date {
        Some(date) => Some(
            format!("{date}T00:00:00Z")
                .parse::<Timestamp>()
                .map_err(|err| format!("failed to format `--since` timestamp: {err}"))?,
        ),
        None => None,
    };
    let contents = ContentsOptions {
        highlights: Some(ContentsOptionsHighlights0::Boolean(Box::new(true))),
        ..ContentsOptions::default()
    };
    let decisions_input = build_exa_decisions(&request.decisions)?;
    let output_schema = request
        .synthesize
        .then(|| SearchRequestOutputSchema0::Text(Box::default()));

    let response = client
        .search(SearchParams {
            body: SearchRequest {
                query: request.query.clone(),
                type_: Some(mode),
                num_results: Some(num),
                contents: Some(contents),
                additional_queries: (!extra_queries.is_empty()).then_some(extra_queries),
                include_domains: (!request.include_domains.is_empty())
                    .then(|| request.include_domains.clone()),
                exclude_domains: (!request.exclude_domains.is_empty())
                    .then(|| request.exclude_domains.clone()),
                start_published_date: start_ts,
                decisions: decisions_input,
                output_schema,
                ..SearchRequest::default()
            },
        })
        .send()
        .await
        .map_err(|err| redact_secret(&err.to_string(), key))?
        .into_value();

    decode_exa_search_response(request, effective_mode, routing_note, response)
}

fn decode_exa_search_response(
    request: &SearchQuery,
    effective_mode: ExaSearchMode,
    routing_note: Option<String>,
    response: SearchResponse,
) -> Result<SearchResult, String> {
    let (raw_results, raw_decisions, raw_warnings, raw_notices, raw_cost, synthesis) =
        match response {
            SearchResponse::SearchResultsResponse(res) => (
                res.results,
                res.decisions,
                res.warnings.unwrap_or_default(),
                res.notices.unwrap_or_default(),
                res.cost_dollars,
                None,
            ),
            SearchResponse::SearchSynthesisResponse(res) => (
                res.results,
                res.decisions,
                res.warnings.unwrap_or_default(),
                res.notices.unwrap_or_default(),
                res.cost_dollars,
                Some(decode_exa_synthesis(res.output)),
            ),
            SearchResponse::Unknown(_) => {
                return Err("Exa returned an unrecognized search response shape".to_owned());
            }
        };
    let cost_usd = raw_cost.and_then(|cost| cost.total);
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
            let highlights = item.highlights.unwrap_or_default();
            let snippet = if highlights.is_empty() {
                item.text.unwrap_or_default()
            } else {
                highlights.join(" ... ")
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
        tools: Vec::new(),
        decisions,
        synthesis,
        notes,
        telemetry: CallTelemetry::from_upstream_cost(cost_usd),
    })
}

fn decode_exa_synthesis(output: SearchSynthesisOutputOutput) -> SearchSynthesis {
    let content = match output.content {
        AnswerResponseAnswer::Text(text) => *text,
        AnswerResponseAnswer::JsonValueMap(map) => {
            serde_json::to_string_pretty(&map).unwrap_or_default()
        }
        AnswerResponseAnswer::Unknown(raw) => {
            serde_json::to_string_pretty(&raw).unwrap_or_default()
        }
    };
    let grounding = output
        .grounding
        .into_iter()
        .map(|item| SynthesisGrounding {
            field: item.field,
            confidence: item.confidence.as_str().to_owned(),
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

fn require_non_blank(value: String, label: &str) -> Result<String, String> {
    if value.trim().is_empty() {
        Err(format!("{label} must not be blank"))
    } else {
        Ok(value)
    }
}

fn build_exa_decisions(raw: &[String]) -> Result<Option<DecisionsInput>, String> {
    if raw.is_empty() {
        return Ok(None);
    }
    let parsed = parse_decision_specs(raw)?;
    let mut questions = BTreeMap::new();
    for (name, question) in parsed {
        let exa_question = to_exa_decision_question(&name, question)?;
        questions.insert(name, exa_question);
    }
    Ok(Some(DecisionsInput {
        decision_prompt: None,
        questions,
    }))
}

fn to_exa_decision_question(
    name: &str,
    question: DecisionQuestion,
) -> Result<ExaDecisionQuestion, String> {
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
) -> Result<ExaDecisionQuestion, String> {
    let prompt = instructions.ok_or_else(|| {
        format!("Exa noul `--decision` `{name}` requires non-empty `instructions`")
    })?;
    let parsed_instr =
        require_non_blank(prompt, &format!("invalid `--decision` prompt for `{name}`"))?;
    let exa_criteria = match criteria {
        Some(crit) => {
            let true_str = crit.true_criteria.ok_or_else(|| {
                format!("Exa noul `--decision` `{name}` criteria requires both `true` and `false`")
            })?;
            let false_str = crit.false_criteria.ok_or_else(|| {
                format!("Exa noul `--decision` `{name}` criteria requires both `true` and `false`")
            })?;
            Some(DecisionNoulQuestionCriteria {
                true_: require_non_blank(
                    true_str,
                    &format!("invalid `true` criteria for `{name}`"),
                )?,
                false_: require_non_blank(
                    false_str,
                    &format!("invalid `false` criteria for `{name}`"),
                )?,
            })
        }
        None => None,
    };
    Ok(ExaDecisionQuestion::Noul(Box::new(DecisionNoulQuestion {
        instructions: parsed_instr,
        criteria: exa_criteria,
    })))
}

fn to_exa_choice_question(
    name: &str,
    instructions: Option<String>,
    criteria: BTreeMap<String, Option<String>>,
) -> Result<ExaDecisionQuestion, String> {
    if criteria.len() < 2 {
        return Err(format!(
            "Exa choice `--decision` `{name}` requires at least 2 choices"
        ));
    }
    let prompt = instructions.unwrap_or_else(|| "Select the best matching option.".to_owned());
    let parsed_instr =
        require_non_blank(prompt, &format!("invalid `--decision` prompt for `{name}`"))?;
    let mut exa_criteria = BTreeMap::new();
    for (choice_label, desc) in criteria {
        let text = desc.unwrap_or_else(|| choice_label.clone());
        let val = require_non_blank(
            text,
            &format!("invalid choice `{choice_label}` for `{name}`"),
        )?;
        exa_criteria.insert(choice_label, val);
    }
    Ok(ExaDecisionQuestion::Choice(Box::new(
        DecisionChoiceQuestion {
            instructions: parsed_instr,
            criteria: exa_criteria,
        },
    )))
}

fn to_exa_score_question(
    name: &str,
    instructions: Option<String>,
    criteria: Vec<String>,
) -> Result<ExaDecisionQuestion, String> {
    if criteria.len() < 2 {
        return Err(format!(
            "Exa score `--decision` `{name}` requires at least 2 rubric levels"
        ));
    }
    let prompt = instructions.unwrap_or_else(|| "Rate against the ordered rubric.".to_owned());
    let parsed_instr =
        require_non_blank(prompt, &format!("invalid `--decision` prompt for `{name}`"))?;
    let mut exa_criteria = Vec::with_capacity(criteria.len());
    for level in criteria {
        let item = require_non_blank(level, &format!("invalid rubric level for `{name}`"))?;
        exa_criteria.push(item);
    }
    Ok(ExaDecisionQuestion::Score(Box::new(
        DecisionScoreQuestion {
            instructions: parsed_instr,
            criteria: exa_criteria,
        },
    )))
}

fn decode_exa_decisions(
    output: Option<SearchDecisionsOutput>,
    calibration: DecisionCalibration,
) -> BTreeMap<String, DecisionAnswer> {
    let Some(decisions) = output else {
        return BTreeMap::new();
    };
    decisions
        .answers
        .into_iter()
        .map(|(name, answer)| {
            let decoded = match answer {
                DecisionAnswerOutput::Noul(v) => DecisionAnswer::noul(v.noul, calibration),
                DecisionAnswerOutput::Choice(v) => {
                    DecisionAnswer::choice(v.choice, v.confidence, v.probabilities, calibration)
                }
                DecisionAnswerOutput::Score(v) => DecisionAnswer::score(
                    v.score,
                    v.confidence,
                    v.legend,
                    v.probabilities,
                    calibration,
                ),
                DecisionAnswerOutput::Refusal(_) | DecisionAnswerOutput::Unknown(_) => {
                    DecisionAnswer::refusal(None)
                }
            };
            (name, decoded)
        })
        .collect()
}
