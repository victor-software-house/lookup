//! Cited web answers across Perplexity Agent API (`POST /v1/agent`) and Exa
//! `/answer` (`LKP-006`).
//!
//! Default provider order is `perplexity` (configured `effort` or `profile`,
//! defaulting to `fast`), then `exa` (`/answer` with `text: false`).

use std::time::Duration;
use std::{error, fmt};

use exa_api::{ApiKey as ExaKey, Client as ExaClient, types as exa_types};
use perplexity_api::types::error::ConversionError as PerplexityConversionError;
use perplexity_api::{ApiKey as PerplexityKey, Client as PerplexityClient, types as pplx_types};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use tokio::task;
use unixd::cache::{Cache, Error as CacheError, Key, Lookup, Policy};

use crate::cache::{CACHE_SCHEMA_VERSION, CachePolicy, PaidMode};
use crate::config::{AnswerProvider, PerplexityTarget, walk_providers};
use crate::paid_fetch::{PaidKeys, build_paid_client};

/// Freshness horizon for `lookup answer` responses (1 day).
pub const ANSWER_FRESH: Duration = Duration::from_hours(24);

/// Stale-if-error horizon for `lookup answer` responses (7 days).
pub const ANSWER_STALE: Duration = Duration::from_hours(7 * 24);

/// Base URLs for answer providers (production defaults or local test servers).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AnswerEndpoints {
    /// Base URL for Perplexity `/v1/agent`.
    pub perplexity: String,
    /// Base URL for Exa `/answer`.
    pub exa: String,
}

impl Default for AnswerEndpoints {
    fn default() -> Self {
        Self {
            perplexity: perplexity_api::BASE_URL.to_owned(),
            exa: exa_api::BASE_URL.to_owned(),
        }
    }
}

/// Parameters for one `lookup answer` call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AnswerQuery {
    /// Natural-language question to answer.
    pub question: String,
    /// Perplexity Agent effort level or saved profile identifier.
    pub perplexity_target: PerplexityTarget,
    /// Request timeout.
    pub timeout: Duration,
}

/// One source citation returned beside an answer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnswerSource {
    /// Source title.
    pub title: String,
    /// Source URL.
    pub url: String,
}

/// Structured result of `lookup answer`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnswerResult {
    /// Original question.
    pub question: String,
    /// Provider that answered the question.
    pub method: String,
    /// Synthesized answer prose.
    pub answer: String,
    /// Cited sources supporting the answer.
    pub sources: Vec<AnswerSource>,
    /// Diagnostic notes (skipped providers).
    pub notes: Vec<String>,
}

/// Why `lookup answer` failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AnswerError(pub String);

impl fmt::Display for AnswerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl error::Error for AnswerError {}

/// Builds the deterministic `unixd-cache` key for an `answer` call.
///
/// Never includes API keys or output formats.
///
/// # Errors
///
/// Returns [`CacheError`] only if a duplicate part name were ever added.
pub fn answer_cache_key(
    request: &AnswerQuery,
    order: &[AnswerProvider],
    paid: PaidMode,
    only: Option<AnswerProvider>,
) -> Result<Key, CacheError> {
    let target_part = match &request.perplexity_target {
        PerplexityTarget::Effort(level) => format!("effort:{}", level.as_str()),
        PerplexityTarget::Profile(id) => format!("profile:{id}"),
    };
    let provider_part = match only {
        Some(provider) => provider.as_str().to_owned(),
        None => {
            let names: Vec<&str> = order.iter().copied().map(AnswerProvider::as_str).collect();
            format!("order:{}", names.join(","))
        }
    };
    let paid_part = match paid {
        PaidMode::Allowed => "default",
        PaidMode::Disabled => "free",
    };
    Ok(Key::builder("answer")
        .part("schema", CACHE_SCHEMA_VERSION.to_string())?
        .part("question", request.question.trim())?
        .part("target", target_part)?
        .part("paid", paid_part)?
        .part("only", provider_part)?
        .build())
}

/// Runs `lookup answer` with `unixd-cache` support (1-day fresh, 7-day stale).
///
/// # Errors
///
/// Returns [`AnswerError`] when the question is blank or every provider is
/// skipped or fails.
#[expect(
    clippy::too_many_arguments,
    reason = "explicit inputs keep keys, endpoints, cache, and provider order injectable for tests"
)]
pub async fn answer_cached(
    cache: &Cache,
    request: &AnswerQuery,
    order: &[AnswerProvider],
    only: Option<AnswerProvider>,
    paid: PaidMode,
    policy: CachePolicy,
    keys: &PaidKeys,
    endpoints: &AnswerEndpoints,
) -> Result<AnswerResult, AnswerError> {
    if policy == CachePolicy::Bypass {
        return run_answer(request, order, only, paid, keys, endpoints).await;
    }

    let Ok(key) = answer_cache_key(request, order, paid, only) else {
        return run_answer(request, order, only, paid, keys, endpoints).await;
    };

    if policy == CachePolicy::Normal {
        let lookup_cache = cache.clone();
        let lookup_key = key.clone();
        if let Ok(Ok(Lookup::Fresh(cached))) =
            task::spawn_blocking(move || lookup_cache.lookup::<AnswerResult>(&lookup_key)).await
        {
            return Ok(cached.value);
        }
    }

    let lock_cache = cache.clone();
    let lock_key = key.clone();
    let Ok(Ok(lock)) = task::spawn_blocking(move || lock_cache.lock(&lock_key)).await else {
        return run_answer(request, order, only, paid, keys, endpoints).await;
    };

    let Ok((lock, under_lock)) = task::spawn_blocking(move || {
        let state = lock.lookup::<AnswerResult>();
        (lock, state)
    })
    .await
    else {
        return run_answer(request, order, only, paid, keys, endpoints).await;
    };

    let stale_candidate = match under_lock {
        Ok(Lookup::Fresh(cached)) if policy == CachePolicy::Normal => return Ok(cached.value),
        Ok(Lookup::Fresh(cached) | Lookup::Stale(cached)) => Some(cached.value),
        Ok(Lookup::Miss) | Err(_) => None,
    };

    match run_answer(request, order, only, paid, keys, endpoints).await {
        Ok(result) => {
            let to_store = result.clone();
            let _ = task::spawn_blocking(move || {
                let _ = lock.store(&to_store, Policy::new(ANSWER_FRESH, ANSWER_STALE));
            })
            .await;
            Ok(result)
        }
        Err(error) => {
            if let Some(mut stale) = stale_candidate {
                stale
                    .notes
                    .push("served stale cache entry after answer failure".to_owned());
                return Ok(stale);
            }
            Err(error)
        }
    }
}

/// Runs `lookup answer` directly without cache lookup.
///
/// # Errors
///
/// Returns [`AnswerError`] if the question is empty, `--no-paid` blocks all
/// providers, or every provider fails.
pub async fn run_answer(
    request: &AnswerQuery,
    order: &[AnswerProvider],
    only: Option<AnswerProvider>,
    paid: PaidMode,
    keys: &PaidKeys,
    endpoints: &AnswerEndpoints,
) -> Result<AnswerResult, AnswerError> {
    if request.question.trim().is_empty() {
        return Err(AnswerError("question must not be empty".to_owned()));
    }
    let client = build_paid_client(request.timeout)
        .map_err(|err| AnswerError(format!("HTTP client init failed: {err}")))?;

    let walk = walk_providers(
        order,
        only,
        paid,
        |var| has_key(keys, var),
        |provider| call_answer_provider(&client, provider, request, keys, endpoints),
    )
    .await;

    match walk {
        Ok(mut success) => {
            success.value.notes.splice(0..0, success.notes);
            Ok(success.value)
        }
        Err(walk_err) => {
            let detail = if walk_err.notes.is_empty() {
                walk_err.message
            } else {
                walk_err.notes.join("; ")
            };
            Err(AnswerError(detail))
        }
    }
}

fn has_key(keys: &PaidKeys, var: &str) -> bool {
    match var {
        "PERPLEXITY_API_KEY" => keys.perplexity.as_deref().is_some_and(|v| !v.is_empty()),
        "EXA_API_KEY" => keys.exa.as_deref().is_some_and(|v| !v.is_empty()),
        _ => false,
    }
}

async fn call_answer_provider(
    client: &Client,
    provider: AnswerProvider,
    request: &AnswerQuery,
    keys: &PaidKeys,
    endpoints: &AnswerEndpoints,
) -> Result<AnswerResult, String> {
    match provider {
        AnswerProvider::Perplexity => {
            let key = keys
                .perplexity
                .as_deref()
                .filter(|v| !v.is_empty())
                .ok_or_else(|| "`PERPLEXITY_API_KEY` is not set".to_owned())?;
            answer_perplexity(client, &endpoints.perplexity, key, request).await
        }
        AnswerProvider::Exa => {
            let key = keys
                .exa
                .as_deref()
                .filter(|v| !v.is_empty())
                .ok_or_else(|| "`EXA_API_KEY` is not set".to_owned())?;
            answer_exa(client, &endpoints.exa, key, request).await
        }
    }
}

async fn answer_perplexity(
    http: &Client,
    base_url: &str,
    key: &str,
    request: &AnswerQuery,
) -> Result<AnswerResult, String> {
    let api_key = PerplexityKey::new(key).map_err(|err| err.to_string())?;
    let client = PerplexityClient::new_with_client(base_url, http.clone(), api_key);
    let profile_ref = match &request.perplexity_target {
        PerplexityTarget::Effort(_) => None,
        PerplexityTarget::Profile(id) => {
            let parsed_id: pplx_types::ProfileReferenceId = id
                .parse()
                .map_err(|err| format!("invalid Perplexity profile ID `{id}`: {err}"))?;
            let built: pplx_types::ProfileReference = pplx_types::ProfileReference::builder()
                .id(parsed_id)
                .type_(pplx_types::ProfileReferenceType::Custom)
                .try_into()
                .map_err(|err: PerplexityConversionError| err.to_string())?;
            Some(built)
        }
    };

    let response = client
        .create_agent()
        .body_map(|mut body| {
            body = body.input(pplx_types::Input::StringInput(request.question.clone()));
            match (&request.perplexity_target, profile_ref) {
                (PerplexityTarget::Effort(level), _) => {
                    body = body.effort(Some(level.as_str().to_owned()));
                }
                (PerplexityTarget::Profile(_), Some(profile)) => {
                    body = body.profile(Some(profile));
                }
                (PerplexityTarget::Profile(_), None) => {}
            }
            body
        })
        .send()
        .await
        .map_err(|err| redact(&err.to_string(), key))?
        .into_inner();

    let mut text_parts = Vec::new();
    let mut sources = Vec::new();
    for item in response.output {
        match item {
            pplx_types::OutputItem::MessageOutputItem(msg) => {
                for part in msg.content {
                    if !part.text.trim().is_empty() {
                        text_parts.push(part.text);
                    }
                }
            }
            pplx_types::OutputItem::SearchResultsOutputItem(search_item) => {
                for result in search_item.results {
                    sources.push(AnswerSource {
                        title: result.title,
                        url: result.url,
                    });
                }
            }
            pplx_types::OutputItem::ImageSearchResultsOutputItem(_)
            | pplx_types::OutputItem::FetchUrlResultsOutputItem(_)
            | pplx_types::OutputItem::FinanceResultsOutputItem(_)
            | pplx_types::OutputItem::PeopleSearchResultsOutputItem(_)
            | pplx_types::OutputItem::FunctionCallOutputItem(_)
            | pplx_types::OutputItem::SandboxResultsOutputItem(_)
            | pplx_types::OutputItem::SandboxWriteFileOutputItem(_)
            | pplx_types::OutputItem::SandboxReadFileOutputItem(_)
            | pplx_types::OutputItem::ShareFileOutputItem(_)
            | pplx_types::OutputItem::SkillLoadedOutputItem(_)
            | pplx_types::OutputItem::McpListToolsOutputItem(_)
            | pplx_types::OutputItem::McpCallOutputItem(_)
            | pplx_types::OutputItem::McpApprovalRequestOutputItem(_)
            | pplx_types::OutputItem::ToolSearchOutputItem(_)
            | pplx_types::OutputItem::ProgramOutputItem(_)
            | pplx_types::OutputItem::ProgramResultOutputItem(_) => {}
        }
    }
    let answer = join_paragraphs(&text_parts);
    if answer.trim().is_empty() {
        return Err("Perplexity Agent returned an empty answer".to_owned());
    }
    Ok(AnswerResult {
        question: request.question.clone(),
        method: "perplexity-agent".to_owned(),
        answer,
        sources,
        notes: Vec::new(),
    })
}

async fn answer_exa(
    http: &Client,
    base_url: &str,
    key: &str,
    request: &AnswerQuery,
) -> Result<AnswerResult, String> {
    let api_key = ExaKey::new(key).map_err(|err| err.to_string())?;
    let client = ExaClient::new_with_client(base_url, http.clone(), api_key);
    let response = client
        .answer()
        .body_map(|body| body.query(request.question.clone()).text(false))
        .send()
        .await
        .map_err(|err| redact(&err.to_string(), key))?
        .into_inner();
    let answer = match response.answer {
        exa_types::AnswerResponseAnswer::String(text) => text,
        exa_types::AnswerResponseAnswer::Object(map) => {
            serde_json::to_string(&map).unwrap_or_default()
        }
    };
    if answer.trim().is_empty() {
        return Err("Exa answer returned an empty response".to_owned());
    }
    let sources = response
        .citations
        .into_iter()
        .map(|item| AnswerSource {
            title: item.title,
            url: item.url,
        })
        .collect();
    Ok(AnswerResult {
        question: request.question.clone(),
        method: "exa-answer".to_owned(),
        answer,
        sources,
        notes: Vec::new(),
    })
}

fn join_paragraphs(parts: &[String]) -> String {
    let mut out = String::new();
    for (idx, part) in parts.iter().enumerate() {
        if idx > 0 {
            out.push('\n');
            out.push('\n');
        }
        out.push_str(part);
    }
    out
}

fn redact(text: &str, secret: &str) -> String {
    if secret.is_empty() {
        text.to_owned()
    } else {
        text.replace(secret, "<redacted>")
    }
}
