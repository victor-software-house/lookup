//! Firecrawl v2 async `/batch/scrape` and `/extract` polling adapters.
//!
//! Uses generated typed `lookup-firecrawl-api` operations over a
//! non-redirecting HTTP client, honors `[firecrawl].batch_poll_interval` and
//! `[firecrawl].batch_timeout`, redacts API keys from all error paths, and
//! restricts keyless fallback strictly to calls where no `FIRECRAWL_API_KEY`
//! is configured.

use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

use bok::With;
#[expect(
    deprecated,
    reason = "Firecrawl v2 /extract remains exposed in the vendored OpenAPI spec until its successor stabilizes"
)]
use lookup_firecrawl_api::client::{ExtractDataParams, GetExtractStatusParams};
use lookup_firecrawl_api::{
    client::{CancelBatchScrapeParams, GetBatchScrapeStatusParams, ScrapeAndExtractFromUrlsParams},
    types::{
        BatchScrapeStatusResponseObj, BatchScrapeStatusResponseObjDataItem, ExtractDataBody,
        ExtractStatusResponseStatus, ScrapeAndExtractFromUrlsBody,
    },
};
use reqwest::{
    Client,
    header::{ACCEPT, AUTHORIZATION, HeaderValue},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error as ThisError;
use tokio::time::{sleep, timeout};
use url::Url;

use super::{build_paid_client, redact_secret};
use crate::{
    config::FirecrawlConfig,
    http::read_bounded_utf8,
    providers::firecrawl_search::{KEYLESS_FALLBACK_NOTE, KeylessPolicy, build_firecrawl_client},
};

/// Maximum Firecrawl batch scrape pagination pages followed per job.
const MAX_BATCH_PAGINATION_PAGES: usize = 20;

/// Maximum bytes read for one Firecrawl batch pagination response (8 MiB).
const MAX_BATCH_PAGE_BYTES: usize = 8 * 1024 * 1024;

/// Bounded wait for best-effort remote cancellation after timeout.
const CANCEL_TIMEOUT: Duration = Duration::from_secs(3);

/// Input for [`batch_scrape_firecrawl`].
#[derive(Clone, Debug, PartialEq, Eq, With)]
pub struct FirecrawlBatchScrapeRequest {
    /// Target URLs to scrape in one Firecrawl batch job.
    #[bok(iter)]
    pub urls: Vec<String>,
    /// Per-request HTTP timeout for submit and poll calls.
    pub timeout: Duration,
}

impl FirecrawlBatchScrapeRequest {
    /// Creates a batch scrape request for `urls`.
    #[must_use]
    pub const fn new(urls: Vec<String>) -> Self {
        Self {
            urls,
            timeout: Duration::from_secs(20),
        }
    }
}

/// One page returned from a Firecrawl `/batch/scrape` job.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct FirecrawlBatchPage {
    /// Original or final page URL reported by Firecrawl.
    pub url: String,
    /// Extracted Markdown content.
    pub markdown: String,
    /// Optional HTTP status code reported by Firecrawl metadata.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_code: Option<i64>,
}

/// Result of a completed Firecrawl `/batch/scrape` job.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct FirecrawlBatchScrapeResult {
    /// Remote Firecrawl batch job identifier.
    pub job_id: String,
    /// Scraped pages returned by Firecrawl.
    pub pages: Vec<FirecrawlBatchPage>,
    /// Invalid URLs reported by Firecrawl at submission time.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub invalid_urls: Vec<String>,
    /// Credits consumed when reported by Firecrawl.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credits_used: Option<i64>,
    /// Diagnostic notes (for example keyless fallback usage).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

/// Input for [`extract_firecrawl`].
#[derive(Clone, Debug, PartialEq, Eq, With)]
pub struct FirecrawlExtractRequest {
    /// Target URLs or URL globs to extract structured data from.
    #[bok(iter)]
    pub urls: Vec<String>,
    /// Natural-language extraction prompt.
    #[bok(into)]
    pub prompt: Option<String>,
    /// Optional JSON Schema object describing the extracted structure.
    pub schema: Option<BTreeMap<String, Value>>,
    /// Per-request HTTP timeout for submit and poll calls.
    pub timeout: Duration,
}

impl FirecrawlExtractRequest {
    /// Creates an extraction request for `urls`.
    #[must_use]
    pub const fn new(urls: Vec<String>) -> Self {
        Self {
            urls,
            prompt: None,
            schema: None,
            timeout: Duration::from_secs(20),
        }
    }

    /// Parses a JSON object string into a Firecrawl extract schema map.
    ///
    /// # Errors
    ///
    /// Returns [`FirecrawlBatchError::InvalidInput`] if `raw` is not valid
    /// JSON or is not a JSON object.
    pub fn parse_schema_json(raw: &str) -> Result<BTreeMap<String, Value>, FirecrawlBatchError> {
        let parsed: Value =
            serde_json::from_str(raw).map_err(|err| FirecrawlBatchError::InvalidSchemaJson {
                detail: err.to_string(),
            })?;
        let Some(obj) = parsed.as_object() else {
            return Err(FirecrawlBatchError::InvalidInput(
                "extract schema must be a JSON object".to_owned(),
            ));
        };
        Ok(obj.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
    }
}

/// Result of a completed Firecrawl `/extract` job.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct FirecrawlExtractResult {
    /// Remote Firecrawl extract job identifier.
    pub job_id: String,
    /// Structured JSON fields extracted from the target URLs.
    pub extracted: BTreeMap<String, Value>,
    /// Tokens consumed when reported by Firecrawl.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens_used: Option<i64>,
    /// Diagnostic notes (for example keyless fallback usage).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

/// Failure executing a Firecrawl `/batch/scrape` or `/extract` job.
#[derive(Clone, Debug, PartialEq, Eq, ThisError)]
pub enum FirecrawlBatchError {
    /// Input parameters were invalid (empty URLs or missing prompt/schema).
    #[error("invalid Firecrawl batch request: {0}")]
    InvalidInput(String),
    /// Caller-supplied extract schema was not valid JSON.
    #[error("invalid JSON schema: {detail}")]
    InvalidSchemaJson {
        /// Underlying JSON parser detail.
        detail: String,
    },
    /// Firecrawl credentials or HTTP client initialization failed.
    #[error("Firecrawl client error: {0}")]
    Client(String),
    /// Submitting or polling the remote job failed.
    #[error("Firecrawl job `{operation}` failed: {detail}")]
    Upstream {
        /// Operation label (`batch_scrape` or `extract`).
        operation: &'static str,
        /// Redacted upstream error detail.
        detail: String,
    },
    /// Polling exceeded `[firecrawl].batch_timeout`.
    #[error("Firecrawl job `{job_id}` timed out after {}s", timeout.as_secs())]
    TimedOut {
        /// Remote job identifier.
        job_id: String,
        /// Configured polling budget.
        timeout: Duration,
    },
}

/// Submits and polls a Firecrawl v2 `/batch/scrape` job until completion or
/// timeout.
///
/// # Errors
///
/// Returns [`FirecrawlBatchError`] when `request.urls` is empty, credentials
/// are unavailable, the upstream job fails, or `config.batch_timeout` expires.
pub async fn batch_scrape_firecrawl(
    base_url: &str,
    api_key: Option<&str>,
    request: &FirecrawlBatchScrapeRequest,
    config: &FirecrawlConfig,
) -> Result<FirecrawlBatchScrapeResult, FirecrawlBatchError> {
    if request.urls.is_empty() {
        return Err(FirecrawlBatchError::InvalidInput(
            "at least one URL is required for batch scrape".to_owned(),
        ));
    }
    let http = build_paid_client(request.timeout)
        .map_err(|err| FirecrawlBatchError::Client(err.to_string()))?;
    batch_scrape_firecrawl_with_client(&http, base_url, api_key, request, config).await
}

pub(crate) async fn batch_scrape_firecrawl_with_client(
    http: &Client,
    base_url: &str,
    api_key: Option<&str>,
    request: &FirecrawlBatchScrapeRequest,
    config: &FirecrawlConfig,
) -> Result<FirecrawlBatchScrapeResult, FirecrawlBatchError> {
    let secret = api_key.unwrap_or("");
    let (client, used_keyless) =
        build_firecrawl_client(http, base_url, api_key, KeylessPolicy::from_config(config))
            .map_err(FirecrawlBatchError::Client)?;

    let body = ScrapeAndExtractFromUrlsBody {
        urls: request.urls.clone(),
        ..ScrapeAndExtractFromUrlsBody::default()
    };
    let submitted = client
        .scrape_and_extract_from_urls(ScrapeAndExtractFromUrlsParams { body })
        .send()
        .await
        .map_err(|err| FirecrawlBatchError::Upstream {
            operation: "batch_scrape",
            detail: redact_secret(&err.to_string(), secret),
        })?
        .into_value();

    let job_id = submitted
        .id
        .filter(|id| !id.trim().is_empty())
        .ok_or_else(|| FirecrawlBatchError::Upstream {
            operation: "batch_scrape",
            detail: "Firecrawl returned no batch job id".to_owned(),
        })?;
    let invalid_urls = submitted.invalid_ur_ls.unwrap_or_default();
    let deadline = Instant::now() + config.batch_timeout;

    loop {
        let status = client
            .get_batch_scrape_status(GetBatchScrapeStatusParams { id: job_id.clone() })
            .send()
            .await
            .map_err(|err| FirecrawlBatchError::Upstream {
                operation: "batch_scrape",
                detail: redact_secret(&err.to_string(), secret),
            })?
            .into_value();

        let state = status.status.as_deref().unwrap_or("");
        match state.to_ascii_lowercase().as_str() {
            "completed" => {
                let credits_used = status.credits_used;
                let mut pages = extract_batch_pages(status.data);
                let mut next_url = status.next;
                let mut notes = Vec::new();
                if used_keyless {
                    notes.push(KEYLESS_FALLBACK_NOTE.to_owned());
                }
                let extra_pages = follow_batch_pagination(
                    http,
                    base_url,
                    api_key,
                    next_url.take(),
                    deadline,
                    &mut notes,
                )
                .await;
                pages.extend(extra_pages);
                return Ok(FirecrawlBatchScrapeResult {
                    job_id,
                    pages,
                    invalid_urls,
                    credits_used,
                    notes,
                });
            }
            "failed" | "cancelled" => {
                return Err(FirecrawlBatchError::Upstream {
                    operation: "batch_scrape",
                    detail: format!("job `{job_id}` ended with status `{state}`"),
                });
            }
            _ if Instant::now() >= deadline => {
                let _ = timeout(
                    CANCEL_TIMEOUT,
                    client
                        .cancel_batch_scrape(CancelBatchScrapeParams { id: job_id.clone() })
                        .send(),
                )
                .await;
                return Err(FirecrawlBatchError::TimedOut {
                    job_id,
                    timeout: config.batch_timeout,
                });
            }
            _ => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                sleep(config.batch_poll_interval.min(remaining)).await;
            }
        }
    }
}

fn extract_batch_pages(
    data: Option<Vec<BatchScrapeStatusResponseObjDataItem>>,
) -> Vec<FirecrawlBatchPage> {
    data.unwrap_or_default()
        .into_iter()
        .filter_map(|entry| {
            let markdown = entry.markdown.filter(|m| !m.trim().is_empty())?;
            let (url, status_code) = entry.metadata.map_or_else(
                || (String::new(), None),
                |meta| {
                    let resolved = meta.source_url.or(meta.url).unwrap_or_default();
                    (resolved, meta.status_code)
                },
            );
            Some(FirecrawlBatchPage {
                url,
                markdown,
                status_code,
            })
        })
        .collect()
}

async fn follow_batch_pagination(
    http: &Client,
    base_url: &str,
    api_key: Option<&str>,
    mut next_url: Option<String>,
    deadline: Instant,
    notes: &mut Vec<String>,
) -> Vec<FirecrawlBatchPage> {
    let Ok(base_origin) = Url::parse(base_url).map(|u| u.origin()) else {
        return Vec::new();
    };
    let secret = api_key.unwrap_or("");
    let mut collected = Vec::new();
    let mut fetched_pages = 0_usize;

    while let Some(raw_next) = next_url.take() {
        let trimmed = raw_next.trim();
        if trimmed.is_empty() {
            break;
        }
        if fetched_pages >= MAX_BATCH_PAGINATION_PAGES {
            notes.push(format!(
                "stopped Firecrawl batch pagination after {MAX_BATCH_PAGINATION_PAGES} extra pages"
            ));
            break;
        }
        let Ok(parsed_next) = Url::parse(trimmed) else {
            notes.push("stopped Firecrawl batch pagination: invalid next URL".to_owned());
            break;
        };
        if parsed_next.origin() != base_origin {
            notes.push("skipped cross-origin Firecrawl batch pagination link".to_owned());
            break;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            notes.push("stopped Firecrawl batch pagination: deadline reached".to_owned());
            break;
        }
        let mut req = http
            .get(parsed_next)
            .timeout(remaining)
            .header(ACCEPT, "application/json");
        if let Some(tok) = api_key.map(str::trim).filter(|s| !s.is_empty())
            && let Ok(auth) = HeaderValue::from_str(&format!("Bearer {tok}"))
        {
            req = req.header(AUTHORIZATION, auth);
        }
        let response = match timeout(remaining, req.send()).await {
            Ok(Ok(resp)) => resp,
            Ok(Err(err)) => {
                notes.push(format!(
                    "stopped Firecrawl batch pagination: {}",
                    redact_secret(&err.to_string(), secret)
                ));
                break;
            }
            Err(_elapsed) => {
                notes.push("stopped Firecrawl batch pagination: timed out".to_owned());
                break;
            }
        };
        let status = response.status();
        let body = match read_bounded_utf8(response, deadline, MAX_BATCH_PAGE_BYTES).await {
            Ok((text, _)) => text,
            Err(err) => {
                notes.push(format!(
                    "stopped Firecrawl batch pagination: {}",
                    redact_secret(&err.to_string(), secret)
                ));
                break;
            }
        };
        if !status.is_success() {
            notes.push(format!(
                "stopped Firecrawl batch pagination: HTTP {}",
                status.as_u16()
            ));
            break;
        }
        let page_resp: BatchScrapeStatusResponseObj = match serde_json::from_str(&body) {
            Ok(parsed) => parsed,
            Err(err) => {
                notes.push(format!(
                    "stopped Firecrawl batch pagination: invalid JSON ({err})"
                ));
                break;
            }
        };
        collected.extend(extract_batch_pages(page_resp.data));
        next_url = page_resp.next;
        fetched_pages += 1;
    }

    collected
}

/// Submits and polls a Firecrawl v2 `/extract` job until completion or
/// timeout.
///
/// # Errors
///
/// Returns [`FirecrawlBatchError`] when `request.urls` is empty, neither
/// `prompt` nor `schema` is set, credentials are unavailable, the upstream job
/// fails, or `config.batch_timeout` expires.
#[expect(
    deprecated,
    reason = "Firecrawl v2 /extract remains exposed in the vendored OpenAPI spec until its successor stabilizes"
)]
pub async fn extract_firecrawl(
    base_url: &str,
    api_key: Option<&str>,
    request: &FirecrawlExtractRequest,
    config: &FirecrawlConfig,
) -> Result<FirecrawlExtractResult, FirecrawlBatchError> {
    if request.urls.is_empty() {
        return Err(FirecrawlBatchError::InvalidInput(
            "at least one URL is required for extract".to_owned(),
        ));
    }
    if request
        .prompt
        .as_deref()
        .is_none_or(|p| p.trim().is_empty())
        && request.schema.is_none()
    {
        return Err(FirecrawlBatchError::InvalidInput(
            "extract requires either a non-empty `prompt` or a JSON `schema`".to_owned(),
        ));
    }
    let http = build_paid_client(request.timeout)
        .map_err(|err| FirecrawlBatchError::Client(err.to_string()))?;
    let secret = api_key.unwrap_or("");
    let (client, used_keyless) =
        build_firecrawl_client(&http, base_url, api_key, KeylessPolicy::from_config(config))
            .map_err(FirecrawlBatchError::Client)?;

    let mut body = ExtractDataBody {
        urls: request.urls.clone(),
        ..ExtractDataBody::default()
    };
    body.prompt.clone_from(&request.prompt);
    body.schema.clone_from(&request.schema);
    let submitted = client
        .extract_data(ExtractDataParams { body })
        .send()
        .await
        .map_err(|err| FirecrawlBatchError::Upstream {
            operation: "extract",
            detail: redact_secret(&err.to_string(), secret),
        })?
        .into_value();

    let job_id = submitted
        .id
        .filter(|id| !id.trim().is_empty())
        .ok_or_else(|| FirecrawlBatchError::Upstream {
            operation: "extract",
            detail: "Firecrawl returned no extract job id".to_owned(),
        })?;
    let deadline = Instant::now() + config.batch_timeout;

    loop {
        let status = client
            .get_extract_status(GetExtractStatusParams { id: job_id.clone() })
            .send()
            .await
            .map_err(|err| FirecrawlBatchError::Upstream {
                operation: "extract",
                detail: redact_secret(&err.to_string(), secret),
            })?
            .into_value();

        match status.status {
            Some(ExtractStatusResponseStatus::Completed) => {
                let mut notes = Vec::new();
                if used_keyless {
                    notes.push(KEYLESS_FALLBACK_NOTE.to_owned());
                }
                return Ok(FirecrawlExtractResult {
                    job_id,
                    extracted: status.data.unwrap_or_default(),
                    tokens_used: status.tokens_used,
                    notes,
                });
            }
            Some(ExtractStatusResponseStatus::Failed | ExtractStatusResponseStatus::Cancelled) => {
                return Err(FirecrawlBatchError::Upstream {
                    operation: "extract",
                    detail: format!(
                        "job `{job_id}` ended with status `{}`",
                        status
                            .status
                            .as_ref()
                            .map_or("failed", ExtractStatusResponseStatus::as_str)
                    ),
                });
            }
            Some(
                ExtractStatusResponseStatus::Processing | ExtractStatusResponseStatus::Unknown(_),
            )
            | None => {}
        }

        if Instant::now() >= deadline {
            return Err(FirecrawlBatchError::TimedOut {
                job_id,
                timeout: config.batch_timeout,
            });
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        sleep(config.batch_poll_interval.min(remaining)).await;
    }
}
