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
};
use crate::config::ExaSearchMode;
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
    let mode = match request.exa_mode {
        ExaSearchMode::Lite => exa_types::SearchRequestType::Lite,
        ExaSearchMode::Auto => exa_types::SearchRequestType::Auto,
        ExaSearchMode::Deep => exa_types::SearchRequestType::Deep,
    };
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

    decode_exa_search_response(request, response)
}

fn decode_exa_search_response(
    request: &SearchQuery,
    response: exa_types::SearchResponse,
) -> Result<SearchResult, String> {
    let (raw_results, raw_decisions, raw_warnings, raw_notices, synthesis) = match response {
        exa_types::SearchResponse::ResultsResponse(res) => {
            (res.results, res.decisions, res.warnings, res.notices, None)
        }
        exa_types::SearchResponse::SynthesisResponse(res) => (
            res.results,
            res.decisions,
            res.warnings,
            res.notices,
            Some(decode_exa_synthesis(res.output)),
        ),
    };
    let mut notes = Vec::new();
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
    let has_synthesis = synthesis
        .as_ref()
        .is_some_and(|syn| !syn.content.trim().is_empty());
    if raw_results.is_empty() && raw_decisions.is_none() && !has_synthesis {
        return Err("Exa returned no results".to_owned());
    }
    let decisions = format_exa_decisions(raw_decisions);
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
        format!("exa-{}-synthesis", request.exa_mode)
    } else {
        format!("exa-{}", request.exa_mode)
    };
    Ok(SearchResult {
        query: request.query.clone(),
        method,
        results: hits,
        decisions,
        synthesis,
        notes,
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

fn is_valid_decision_name(candidate: &str) -> bool {
    !candidate.is_empty()
        && candidate.len() <= 64
        && candidate
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn build_exa_decisions(raw: &[String]) -> Result<Option<exa_types::DecisionsInput>, String> {
    if raw.is_empty() {
        return Ok(None);
    }
    let mut questions = HashMap::new();
    for (idx, item) in raw.iter().enumerate() {
        let (name, prompt) = match item.split_once('=') {
            Some((lhs, rhs)) if is_valid_decision_name(lhs.trim()) && !rhs.trim().is_empty() => {
                (lhs.trim().to_owned(), rhs.trim().to_owned())
            }
            _ => (format!("q{}", idx + 1), item.trim().to_owned()),
        };
        if prompt.is_empty() {
            return Err(format!("empty `--decision` prompt for `{name}`"));
        }
        let instructions: exa_types::DecisionNoulQuestionInstructions = prompt
            .parse()
            .map_err(|err| format!("invalid `--decision` prompt: {err}"))?;
        let question: exa_types::DecisionNoulQuestion = exa_types::DecisionNoulQuestion::builder()
            .type_(exa_types::DecisionNoulQuestionType::Noul)
            .instructions(instructions)
            .try_into()
            .map_err(|err: ExaConversionError| err.to_string())?;
        if questions
            .insert(
                name.clone(),
                exa_types::DecisionQuestion::NoulQuestion(question),
            )
            .is_some()
        {
            return Err(format!("duplicate `--decision` name `{name}`"));
        }
    }
    let input: exa_types::DecisionsInput = exa_types::DecisionsInput::builder()
        .questions(questions)
        .try_into()
        .map_err(|err: ExaConversionError| err.to_string())?;
    Ok(Some(input))
}

fn format_exa_decisions(
    output: Option<exa_types::SearchDecisionsOutput>,
) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let Some(decisions) = output else {
        return out;
    };
    for (name, answer) in decisions.answers {
        let rendered = match answer {
            exa_types::DecisionAnswerOutput::NoulAnswerOutput(v) => {
                let verdict = if v.noul >= 0.5 { "yes" } else { "no" };
                format!("{verdict} (p={:.2})", v.noul)
            }
            exa_types::DecisionAnswerOutput::ChoiceAnswerOutput(v) => {
                format!("{} (confidence={:.2})", v.choice, v.confidence)
            }
            exa_types::DecisionAnswerOutput::ScoreAnswerOutput(v) => {
                format!("{:.2} (confidence={:.2})", v.score, v.confidence)
            }
            exa_types::DecisionAnswerOutput::RefusalOutput(_) => "refusal".to_owned(),
        };
        out.insert(name, rendered);
    }
    out
}
