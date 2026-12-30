//! Cited web answers across Perplexity Agent API (`POST /v1/agent`) and Exa
//! `/answer` (`LKP-006`).
//!
//! Default provider order is `perplexity` (configured `effort` or `profile`,
//! defaulting to `fast`), then `exa` (`/answer` with `text: false`).

use std::{
    error::Error,
    fmt,
    time::{Duration, Instant},
};

use lookup_exa_api::{
    ApiKey as ExaKey, Client as ExaClient,
    client::AnswerParams,
    types::{AnswerRequest, AnswerResponseAnswer},
};
use lookup_perplexity_api::{
    ApiKey as PerplexityKey, Client as PerplexityClient, Error as PerplexityError,
    client::CreateAgentParams,
    types::{
        Input, OutputItem, ProfileReference, ProfileReferenceType, ResponsesRequest,
        ResponsesResponse,
    },
};
use reqwest::{Client, StatusCode, header::RETRY_AFTER};
use serde::{Deserialize, Serialize};
use tokio::time;
use unixd::cache::{Cache, Error as CacheError, Key, Policy};

use super::{
    provider_cache_part,
    research::{ParallelResponseRequest, run_parallel_response},
};
use crate::{
    cache::{
        CACHE_SCHEMA_VERSION, CachePolicy, CacheSpec, CacheStatus, CacheableResult, CallTelemetry,
        PaidMode, cached_request,
    },
    config::{
        AnswerProvider, DEFAULT_ANSWER_RETRY_429_MAX_RETRIES, DEFAULT_ANSWER_RETRY_429_MAX_WAIT,
        PerplexityTarget, walk_providers,
    },
    http::parse_retry_after_raw,
    paid_fetch::{PaidKeys, build_paid_client, redact_secret},
    render::join_paragraphs,
};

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
    /// Base URL for Parallel `/v1/responses`.
    pub parallel: String,
}

impl Default for AnswerEndpoints {
    fn default() -> Self {
        Self {
            perplexity: lookup_perplexity_api::BASE_URL.to_owned(),
            exa: lookup_exa_api::BASE_URL.to_owned(),
            parallel: lookup_parallel_api::BASE_URL.to_owned(),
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
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct AnswerSource {
    /// Source title.
    pub title: String,
    /// Source URL.
    pub url: String,
}

/// Structured result of `lookup answer`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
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

impl Error for AnswerError {}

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
            success.output.notes.splice(0..0, success.notes);
            Ok(success.output)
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
        AnswerProvider::Parallel => {
            let key = keys.require("PARALLEL_API_KEY")?;
            answer_parallel(&endpoints.parallel, key, request).await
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
            if id.trim().is_empty() {
                return Err(format!("invalid Perplexity profile ID `{id}`"));
            }
            Some(ProfileReference {
                id: id.clone(),
                type_: ProfileReferenceType::Custom,
                version: None,
            })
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
            OutputItem::Message(msg) => {
                for part in msg.content {
                    if !part.text.trim().is_empty() {
                        text_parts.push(part.text);
                    }
                }
            }
            OutputItem::SearchResults(search_item) => {
                for result in search_item.results.into_iter().flatten() {
                    sources.push(AnswerSource {
                        title: result.title,
                        url: result.url,
                    });
                }
            }
            OutputItem::ImageSearchResults(_)
            | OutputItem::FetchUrlResults(_)
            | OutputItem::FinanceResults(_)
            | OutputItem::PeopleSearchResults(_)
            | OutputItem::FunctionCall(_)
            | OutputItem::SandboxResults(_)
            | OutputItem::SandboxWriteFile(_)
            | OutputItem::SandboxReadFile(_)
            | OutputItem::ShareFile(_)
            | OutputItem::SkillLoaded(_)
            | OutputItem::McpListTools(_)
            | OutputItem::McpCall(_)
            | OutputItem::McpApprovalRequest(_)
            | OutputItem::ToolSearchOutput(_)
            | OutputItem::Program(_)
            | OutputItem::ProgramOutput(_)
            | OutputItem::FileSearchCall(_)
            | OutputItem::Unknown(_) => {}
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
    profile_ref: Option<&ProfileReference>,
) -> Result<ResponsesResponse, String> {
    let started = Instant::now();
    let attempts = send_perplexity_agent_attempts(client, key, request, profile_ref, started);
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
    profile_ref: Option<&ProfileReference>,
    started: Instant,
) -> Result<ResponsesResponse, String> {
    let mut waited = Duration::ZERO;
    let mut attempt = 0_usize;
    loop {
        let (effort, profile) = match (&request.perplexity_target, profile_ref) {
            (PerplexityTarget::Effort(level), _) => (Some(level.as_str().to_owned()), None),
            (PerplexityTarget::Profile(_), Some(prof)) => (None, Some(prof.clone())),
            (PerplexityTarget::Profile(_), None) => (None, None),
        };
        let send_result = client
            .create_agent(CreateAgentParams {
                body: ResponsesRequest {
                    input: Input::Text(Box::new(request.question.clone())),
                    effort,
                    profile,
                    background: None,
                    include: None,
                    instructions: None,
                    language_preference: None,
                    max_output_tokens: None,
                    max_steps: None,
                    metadata: None,
                    model: None,
                    models: None,
                    multi_agent: None,
                    previous_response_id: None,
                    prompt_cache_key: None,
                    prompt_cache_options: None,
                    reasoning: None,
                    response_format: None,
                    safety_identifier: None,
                    skills: None,
                    store: None,
                    stream: None,
                    temperature: None,
                    tool_choice: None,
                    tools: None,
                    top_p: None,
                    truncation: None,
                    user: None,
                },
            })
            .send()
            .await;
        match send_result {
            Ok(resp) => return Ok(resp.into_value()),
            Err(err) => {
                let remaining = request.timeout.saturating_sub(started.elapsed());
                if let Some(delay) =
                    next_429_delay(&err, attempt, waited, remaining, request.retry_429)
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
    remaining: Duration,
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
    (delay < remaining).then_some(delay)
}

fn perplexity_429_delay<E>(err: &PerplexityError<E>) -> Option<Duration> {
    match err {
        PerplexityError::Declared(resp) if resp.status() == StatusCode::TOO_MANY_REQUESTS => Some(
            parse_retry_after_raw(resp.headers().get(RETRY_AFTER))
                .unwrap_or(Duration::from_secs(1)),
        ),
        PerplexityError::UnexpectedStatus(resp)
            if resp.status() == StatusCode::TOO_MANY_REQUESTS =>
        {
            Some(
                parse_retry_after_raw(resp.headers().get(RETRY_AFTER))
                    .unwrap_or(Duration::from_secs(1)),
            )
        }
        PerplexityError::Request(_)
        | PerplexityError::Declared(_)
        | PerplexityError::UnexpectedStatus(_)
        | PerplexityError::BodyRead(_)
        | PerplexityError::Decode(_)
        | PerplexityError::HeaderDecode(_)
        | PerplexityError::BodyTooLarge(_)
        | PerplexityError::DegradedPage(_)
        | PerplexityError::UnsendablePath {
            parameter: _,
            rendered: _,
        } => None,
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
        .answer(AnswerParams {
            body: AnswerRequest {
                query: request.question.clone(),
                text: Some(false),
                ..AnswerRequest::default()
            },
        })
        .send()
        .await
        .map_err(|err| redact_secret(&err.to_string(), key))?
        .into_value();
    let cost_usd = response.cost_dollars.and_then(|cost| cost.total);
    let answer = match response.answer {
        AnswerResponseAnswer::Text(text) => *text,
        AnswerResponseAnswer::JsonValueMap(map) => serde_json::to_string(&map).unwrap_or_default(),
        AnswerResponseAnswer::Unknown(raw) => serde_json::to_string(&raw).unwrap_or_default(),
    };
    if answer.trim().is_empty() {
        return Err("Exa answer returned an empty response".to_owned());
    }
    let sources = response
        .citations
        .unwrap_or_default()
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

async fn answer_parallel(
    base_url: &str,
    key: &str,
    request: &AnswerQuery,
) -> Result<AnswerResult, String> {
    let par_req =
        ParallelResponseRequest::new(request.question.clone()).with_timeout(request.timeout);
    let response = run_parallel_response(base_url, key, &par_req)
        .await
        .map_err(|err| err.to_string())?;
    if response.status != "completed" {
        return Err(format!(
            "Parallel response ended with status `{}`",
            response.status
        ));
    }
    if response.content.trim().is_empty() {
        return Err("Parallel response returned an empty answer".to_owned());
    }
    let sources = response
        .citations
        .into_iter()
        .map(|cite| AnswerSource {
            title: cite
                .title
                .filter(|t| !t.trim().is_empty())
                .unwrap_or_else(|| cite.url.clone()),
            url: cite.url,
        })
        .collect();
    Ok(AnswerResult {
        question: request.question.clone(),
        method: "parallel-response".to_owned(),
        answer: response.content,
        sources,
        notes: Vec::new(),
        telemetry: None,
    })
}

#[cfg(test)]
mod tests;
