//! Cited web answers across Perplexity Agent API (`POST /v1/agent`) and Exa
//! `/answer` (`LKP-006`).
//!
//! Default provider order is `perplexity` (configured `effort` or `profile`,
//! defaulting to `fast`), then `exa` (`/answer` with `text: false`).

use std::time::{Duration, Instant};
use std::{error, fmt};

use lookup_exa_api::{ApiKey as ExaKey, Client as ExaClient, types as exa_types};
use lookup_perplexity_api::types::error::ConversionError as PerplexityConversionError;
use lookup_perplexity_api::{
    ApiKey as PerplexityKey, Client as PerplexityClient, Error as PerplexityError,
    types as pplx_types,
};
use reqwest::header::RETRY_AFTER;
use reqwest::{Client, StatusCode};
use serde::{Deserialize, Serialize};
use tokio::time;
use unixd::cache::{Cache, Error as CacheError, Key, Policy};

use super::provider_cache_part;
use crate::cache::{
    CACHE_SCHEMA_VERSION, CachePolicy, CacheSpec, CacheStatus, CacheableResult, CallTelemetry,
    PaidMode, cached_request,
};
use crate::config::{
    AnswerProvider, DEFAULT_ANSWER_RETRY_429_MAX_RETRIES, DEFAULT_ANSWER_RETRY_429_MAX_WAIT,
    PerplexityTarget, walk_providers,
};
use crate::http::parse_retry_after_raw;
use crate::paid_fetch::{PaidKeys, build_paid_client, redact_secret};
use crate::render::join_paragraphs;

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
            perplexity: lookup_perplexity_api::BASE_URL.to_owned(),
            exa: lookup_exa_api::BASE_URL.to_owned(),
        }
    }
}

/// Bounded HTTP 429 retry policy for `lookup answer` provider calls.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AnswerRetryPolicy {
    /// Maximum retries after an initial HTTP 429 (`0` disables retries).
    pub max_retries: usize,
    /// Total `Retry-After` sleep budget across retries (`0s` disables retries).
    pub max_wait: Duration,
}

impl Default for AnswerRetryPolicy {
    fn default() -> Self {
        Self {
            max_retries: DEFAULT_ANSWER_RETRY_429_MAX_RETRIES,
            max_wait: DEFAULT_ANSWER_RETRY_429_MAX_WAIT,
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
    /// Bounded HTTP 429 retry policy applied before falling back.
    pub retry_429: AnswerRetryPolicy,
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
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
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
    /// Per-call cache, latency, and real upstream cost telemetry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub telemetry: Option<CallTelemetry>,
}

impl CacheableResult for AnswerResult {
    fn push_note(&mut self, note: String) {
        self.notes.push(note);
    }

    fn apply_cache_outcome(&mut self, status: CacheStatus) {
        CallTelemetry::apply_cache_outcome(&mut self.telemetry, status);
    }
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
    let provider_part = provider_cache_part(order, only);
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
    answer_cached_with_ttl(
        cache,
        request,
        order,
        only,
        paid,
        policy,
        Policy::new(ANSWER_FRESH, ANSWER_STALE),
        keys,
        endpoints,
    )
    .await
}

/// Runs `lookup answer` with `unixd-cache` support using an explicit `ttl`.
///
/// # Errors
///
/// Returns [`AnswerError`] when the question is blank or every provider is
/// skipped or fails.
#[expect(
    clippy::too_many_arguments,
    reason = "explicit inputs keep keys, endpoints, cache, TTL, and provider order injectable for tests"
)]
pub async fn answer_cached_with_ttl(
    cache: &Cache,
    request: &AnswerQuery,
    order: &[AnswerProvider],
    only: Option<AnswerProvider>,
    paid: PaidMode,
    policy: CachePolicy,
    ttl: Policy,
    keys: &PaidKeys,
    endpoints: &AnswerEndpoints,
) -> Result<AnswerResult, AnswerError> {
    cached_request(
        CacheSpec {
            cache,
            policy,
            ttl,
            stale_note: "served stale cache entry after answer failure",
        },
        answer_cache_key(request, order, paid, only),
        |_| true,
        || run_answer(request, order, only, paid, keys, endpoints),
    )
    .await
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
        |var| keys.has(var),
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

async fn call_answer_provider(
    client: &Client,
    provider: AnswerProvider,
    request: &AnswerQuery,
    keys: &PaidKeys,
    endpoints: &AnswerEndpoints,
) -> Result<AnswerResult, String> {
    match provider {
        AnswerProvider::Perplexity => {
            let key = keys.require("PERPLEXITY_API_KEY")?;
            answer_perplexity(client, &endpoints.perplexity, key, request).await
        }
        AnswerProvider::Exa => {
            let key = keys.require("EXA_API_KEY")?;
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

    let response =
        send_perplexity_agent_with_retry(&client, key, request, profile_ref.as_ref()).await?;

    let cost_usd = response
        .usage
        .as_ref()
        .and_then(|usage| usage.cost.as_ref())
        .map(|cost| cost.total_cost);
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
        telemetry: CallTelemetry::from_upstream_cost(cost_usd),
    })
}

async fn send_perplexity_agent_with_retry(
    client: &PerplexityClient,
    key: &str,
    request: &AnswerQuery,
    profile_ref: Option<&pplx_types::ProfileReference>,
) -> Result<pplx_types::ResponsesResponse, String> {
    let deadline = Instant::now() + request.timeout;
    let attempts = send_perplexity_agent_attempts(client, key, request, profile_ref, deadline);
    time::timeout(request.timeout, attempts)
        .await
        .map_err(|elapsed| {
            format!(
                "Perplexity request did not finish within {:?}: {elapsed}",
                request.timeout
            )
        })?
}

async fn send_perplexity_agent_attempts(
    client: &PerplexityClient,
    key: &str,
    request: &AnswerQuery,
    profile_ref: Option<&pplx_types::ProfileReference>,
    deadline: Instant,
) -> Result<pplx_types::ResponsesResponse, String> {
    let mut waited = Duration::ZERO;
    let mut attempt = 0_usize;
    loop {
        let send_result = client
            .create_agent()
            .body_map(|mut body| {
                body = body.input(pplx_types::Input::StringInput(request.question.clone()));
                match (&request.perplexity_target, profile_ref) {
                    (PerplexityTarget::Effort(level), _) => {
                        body = body.effort(Some(level.as_str().to_owned()));
                    }
                    (PerplexityTarget::Profile(_), Some(profile)) => {
                        body = body.profile(Some(profile.clone()));
                    }
                    (PerplexityTarget::Profile(_), None) => {}
                }
                body
            })
            .send()
            .await;
        match send_result {
            Ok(resp) => return Ok(resp.into_inner()),
            Err(err) => {
                if let Some(delay) =
                    next_429_delay(&err, attempt, waited, deadline, request.retry_429)
                {
                    time::sleep(delay).await;
                    waited = waited.saturating_add(delay);
                    attempt = attempt.saturating_add(1);
                    continue;
                }
                return Err(redact_secret(&err.to_string(), key));
            }
        }
    }
}

fn next_429_delay<E>(
    err: &PerplexityError<E>,
    attempt: usize,
    waited: Duration,
    deadline: Instant,
    policy: AnswerRetryPolicy,
) -> Option<Duration> {
    if attempt >= policy.max_retries || policy.max_wait.is_zero() {
        return None;
    }
    let delay = perplexity_429_delay(err)?;
    let total_wait = waited.checked_add(delay)?;
    if total_wait > policy.max_wait {
        return None;
    }
    let remaining = deadline.checked_duration_since(Instant::now())?;
    (delay < remaining).then_some(delay)
}

fn perplexity_429_delay<E>(err: &PerplexityError<E>) -> Option<Duration> {
    match err {
        PerplexityError::ErrorResponse(resp) if resp.status() == StatusCode::TOO_MANY_REQUESTS => {
            Some(
                parse_retry_after_raw(resp.headers().get(RETRY_AFTER))
                    .unwrap_or(Duration::from_secs(1)),
            )
        }
        PerplexityError::UnexpectedResponse(resp)
            if resp.status() == StatusCode::TOO_MANY_REQUESTS =>
        {
            Some(
                parse_retry_after_raw(resp.headers().get(RETRY_AFTER))
                    .unwrap_or(Duration::from_secs(1)),
            )
        }
        PerplexityError::InvalidRequest(_)
        | PerplexityError::CommunicationError(_)
        | PerplexityError::InvalidUpgrade(_)
        | PerplexityError::ErrorResponse(_)
        | PerplexityError::ResponseBodyError(_)
        | PerplexityError::InvalidResponsePayload(..)
        | PerplexityError::UnexpectedResponse(_)
        | PerplexityError::Custom(_) => None,
    }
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
        .map_err(|err| redact_secret(&err.to_string(), key))?
        .into_inner();
    let cost_usd = response
        .cost_dollars
        .and_then(|cost| cost.total)
        .map(f64::from);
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
        telemetry: CallTelemetry::from_upstream_cost(cost_usd),
    })
}
