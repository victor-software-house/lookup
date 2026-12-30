//! Exa `/search` provider implementation (`lite`, `auto`, `deep`, Decisions,
//! warnings, and notices).

use std::{collections::BTreeMap, str::FromStr};

use bok::{EnumStr, With};
use jiff::{Timestamp, civil::Date as CivilDate};
use lookup_exa_api::{
    ApiKey as ExaKey, Client as ExaClient,
    client::SearchParams,
    types::{
        AnswerResponseAnswer, ContentsOptions, ContentsOptionsHighlights0, DecisionAnswerOutput,
        DecisionChoiceQuestion, DecisionNoulQuestion, DecisionNoulQuestionCriteria,
        DecisionQuestion as ExaDecisionQuestion, DecisionScoreQuestion, DecisionsInput,
        OutputSchemaObject, SearchDecisionsOutput, SearchRequest, SearchRequestCategory0,
        SearchRequestOutputSchema0, SearchRequestType, SearchResponse, SearchSynthesisOutputOutput,
    },
};
use reqwest::Client;
use serde_json::Value;

use super::{
    ParseProviderError,
    search::{
        SearchHit, SearchQuery, SearchResult, SearchSynthesis, SynthesisCitation,
        SynthesisGrounding, resolved_exa_search_mode, validate_additional_queries,
    },
};
use crate::{
    cache::CallTelemetry,
    config::ExaSearchMode,
    decisions::{
        DecisionAnswer, DecisionCalibration, DecisionQuestion, NoulCriteria, parse_decision_specs,
    },
    paid_fetch::redact_secret,
};

/// Conservative client-side maximum total property definitions allowed inside
/// an Exa `outputSchema` tree (upstream rejects over 10 with undocumented
/// nested counting semantics).
pub const MAX_EXA_OUTPUT_SCHEMA_PROPERTIES: usize = 8;

/// Conservative client-side maximum nesting depth allowed inside an Exa
/// `outputSchema` tree.
pub const MAX_EXA_OUTPUT_SCHEMA_DEPTH: usize = 5;

const ALLOWED_EXA_SCHEMA_KEYS: &[&str] = &[
    "type",
    "properties",
    "required",
    "additionalProperties",
    "items",
    "description",
    "enum",
];

/// Exa-specific crawl-date and system-prompt `/search` filters.
#[derive(Clone, Debug, Default, PartialEq, Eq, With)]
pub struct ExaSearchFilters {
    /// Inclusive lower bound on Exa crawl date (`YYYY-MM-DD`).
    pub crawled_since: Option<String>,
    /// Inclusive upper bound on Exa crawl date (`YYYY-MM-DD`).
    pub crawled_until: Option<String>,
    /// Optional system prompt steering Exa deep/agentic search synthesis.
    pub system_prompt: Option<String>,
}

impl ExaSearchFilters {
    /// Returns the first Exa-only filter flag set on `self`, if any.
    #[must_use]
    pub fn first_exclusive_flag(&self) -> Option<&'static str> {
        let has_prompt = self
            .system_prompt
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());
        [
            (self.crawled_since.is_some(), "--crawled-since"),
            (self.crawled_until.is_some(), "--crawled-until"),
            (has_prompt, "--system-prompt"),
        ]
        .into_iter()
        .find_map(|(set, flag)| set.then_some(flag))
    }

    /// Encodes active Exa filters into a deterministic cache-key part.
    #[must_use]
    pub fn cache_part(&self) -> String {
        let since = self.crawled_since.as_deref().unwrap_or("");
        let until = self.crawled_until.as_deref().unwrap_or("");
        let prompt = self.system_prompt.as_deref().map_or("", str::trim);
        format!("cs={since};cu={until};sp={prompt}")
    }
}

/// Exa `/search` content category filter.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, EnumStr)]
#[bok(
    rename_all = "kebab-case",
    copy,
    trim,
    case_insensitive,
    no_from_str,
    serde
)]
pub enum ExaCategory {
    /// Company pages and corporate sites.
    Company,
    /// Academic papers and formal publications.
    Publication,
    /// News articles.
    News,
    /// Personal blogs and sites.
    PersonalSite,
    /// Financial filings and earnings reports.
    FinancialReport,
    /// People profiles and biographies.
    People,
}

impl FromStr for ExaCategory {
    type Err = ParseProviderError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse_str(s).ok_or_else(|| ParseProviderError {
            command: "exa.category",
            rejected: s.trim().to_ascii_lowercase(),
            allowed: "company, publication, news, personal-site, financial-report, people",
        })
    }
}

impl ExaCategory {
    const fn to_api(self) -> SearchRequestCategory0 {
        match self {
            Self::Company => SearchRequestCategory0::Company,
            Self::Publication => SearchRequestCategory0::Publication,
            Self::News => SearchRequestCategory0::News,
            Self::PersonalSite => SearchRequestCategory0::PersonalSite,
            Self::FinancialReport => SearchRequestCategory0::FinancialReport,
            Self::People => SearchRequestCategory0::People,
        }
    }
}

/// Validates a caller-supplied JSON `outputSchema` against `lookup`'s
/// conservative Exa client guard (root object schema, at most 8 total property
/// definitions, max nesting depth 5, and only supported schema keywords —
/// rejecting `format` and other unsupported keys).
///
/// # Errors
///
/// Returns a descriptive error string when the JSON is malformed or violates
/// any schema guard rule.
pub fn validate_exa_output_schema(raw: &str) -> Result<OutputSchemaObject, String> {
    let trimmed = raw.trim();
    (!trimmed.is_empty())
        .then_some(())
        .ok_or_else(|| "Exa `--output-schema` must not be empty".to_owned())?;
    let parsed: Value = serde_json::from_str(trimmed)
        .map_err(|err| format!("invalid Exa `--output-schema` JSON: {err}"))?;
    let root = parsed
        .as_object()
        .ok_or_else(|| "Exa `--output-schema` must be a JSON object".to_owned())?;
    (root.get("type").and_then(Value::as_str) == Some("object"))
        .then_some(())
        .ok_or_else(|| r#"Exa `--output-schema` root must set `"type": "object"`"#.to_owned())?;
    let mut total_props = 0usize;
    validate_schema_node(&parsed, 1, &mut total_props)?;
    serde_json::from_value::<OutputSchemaObject>(parsed)
        .map_err(|err| format!("invalid Exa `--output-schema` shape: {err}"))
}

fn validate_schema_node(node: &Value, depth: usize, total_props: &mut usize) -> Result<(), String> {
    if depth > MAX_EXA_OUTPUT_SCHEMA_DEPTH {
        return Err(format!(
            "Exa `--output-schema` exceeds maximum nesting depth of {MAX_EXA_OUTPUT_SCHEMA_DEPTH}"
        ));
    }
    let Some(obj) = node.as_object() else {
        return Err("Exa `--output-schema` nodes must be JSON objects".to_owned());
    };
    for key in obj.keys() {
        if !ALLOWED_EXA_SCHEMA_KEYS.contains(&key.as_str()) {
            return Err(format!(
                "Exa `--output-schema` does not allow keyword `{key}` (allowed: {})",
                ALLOWED_EXA_SCHEMA_KEYS.join(", ")
            ));
        }
    }
    if let Some(props_val) = obj.get("properties") {
        let Some(props) = props_val.as_object() else {
            return Err("Exa `--output-schema` `properties` must be a JSON object".to_owned());
        };
        *total_props = total_props.saturating_add(props.len());
        if *total_props > MAX_EXA_OUTPUT_SCHEMA_PROPERTIES {
            return Err(format!(
                "Exa `--output-schema` exceeds maximum of {MAX_EXA_OUTPUT_SCHEMA_PROPERTIES} total properties (got {total_props})"
            ));
        }
        for child in props.values() {
            validate_schema_node(child, depth + 1, total_props)?;
        }
    }
    if let Some(items) = obj.get("items") {
        validate_schema_node(items, depth + 1, total_props)?;
    }
    Ok(())
}

pub(crate) async fn search_exa(
    http: &Client,
    base_url: &str,
    key: &str,
    request: &SearchQuery,
    since_date: Option<CivilDate>,
    until_date: Option<CivilDate>,
) -> Result<SearchResult, String> {
    let api_key = ExaKey::new(key).map_err(|err| err.to_string())?;
    let client = ExaClient::new_with_client(base_url, http.clone(), api_key);
    let (effective_mode, routing_note) = resolved_exa_search_mode(request);
    let mode = match effective_mode {
        ExaSearchMode::Instant => SearchRequestType::Instant,
        ExaSearchMode::Fast => SearchRequestType::Fast,
        ExaSearchMode::Lite => SearchRequestType::Lite,
        ExaSearchMode::Auto => SearchRequestType::Auto,
        ExaSearchMode::DeepLite => SearchRequestType::DeepLite,
        ExaSearchMode::Deep => SearchRequestType::Deep,
        ExaSearchMode::DeepReasoning => SearchRequestType::DeepReasoning,
    };
    let extra_queries =
        validate_additional_queries(&request.additional_queries).map_err(|err| err.to_string())?;
    let num = request.limit.clamp(1, 20);
    let start_ts = parse_exa_timestamp(since_date, "00:00:00Z", "--since")?;
    let end_ts = parse_exa_timestamp(until_date, "23:59:59Z", "--until")?;
    let start_crawl_date = parse_optional_crawl_ts(
        request.exa_filters.crawled_since.as_deref(),
        "00:00:00Z",
        "--crawled-since",
    )?;
    let end_crawl_date = parse_optional_crawl_ts(
        request.exa_filters.crawled_until.as_deref(),
        "23:59:59Z",
        "--crawled-until",
    )?;
    let system_prompt = request
        .exa_filters
        .system_prompt
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let contents = ContentsOptions {
        highlights: Some(ContentsOptionsHighlights0::Boolean(Box::new(true))),
        ..ContentsOptions::default()
    };
    let decisions_input = build_exa_decisions(&request.decisions)?;
    let output_schema = match request.exa_output_schema.as_deref() {
        Some(raw) => Some(SearchRequestOutputSchema0::Object(Box::new(
            validate_exa_output_schema(raw)?,
        ))),
        None => request
            .synthesize
            .then(|| SearchRequestOutputSchema0::Text(Box::default())),
    };

    let response = client
        .search(SearchParams {
            body: SearchRequest {
                query: request.query.clone(),
                type_: Some(mode),
                category: request.exa_category.map(ExaCategory::to_api),
                num_results: Some(num),
                contents: Some(contents),
                additional_queries: (!extra_queries.is_empty()).then_some(extra_queries),
                include_domains: (!request.include_domains.is_empty())
                    .then(|| request.include_domains.clone()),
                exclude_domains: (!request.exclude_domains.is_empty())
                    .then(|| request.exclude_domains.clone()),
                start_published_date: start_ts,
                end_published_date: end_ts,
                start_crawl_date,
                end_crawl_date,
                system_prompt,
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

fn parse_exa_timestamp(
    date: Option<CivilDate>,
    suffix: &str,
    flag: &str,
) -> Result<Option<Timestamp>, String> {
    date.map(|d| {
        format!("{d}T{suffix}")
            .parse::<Timestamp>()
            .map_err(|err| format!("failed to format `{flag}` timestamp: {err}"))
    })
    .transpose()
}

fn parse_optional_crawl_ts(
    raw: Option<&str>,
    suffix: &str,
    flag: &str,
) -> Result<Option<Timestamp>, String> {
    let Some(text) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let date = text
        .parse::<CivilDate>()
        .map_err(|err| format!("invalid `{flag}` date `{text}` (expected YYYY-MM-DD): {err}"))?;
    parse_exa_timestamp(Some(date), suffix, flag)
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
    let wants_synthesis = request.synthesize || request.exa_output_schema.is_some();
    if wants_synthesis && synthesis.is_none() {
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
    let method = if wants_synthesis {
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
