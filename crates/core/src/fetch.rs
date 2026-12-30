//! Free fetch pipeline (steps 0 through 7 of `docs/design/lookup.md`) with
//! single-parse `yolowhtml` extraction, anti-bot `Barrier` fast failover,
//! raced alternate/`.md` probes, `llms-full.txt` discovery, embedded SPA JSON
//! extraction, and per-origin negative/capability caching.

pub mod crawl;
pub mod extract;
pub mod host_cache;
pub mod map;
mod probes;
pub mod sites;

use std::{
    collections::BTreeMap,
    error::Error,
    fmt,
    sync::Arc,
    time::{Duration, Instant},
};

use bok::With;
use reqwest::{Client, StatusCode};
use serde::{Deserialize, Serialize};
use url::Url;

pub use self::{
    extract::{AccessBarrier, HtmlInspection, find_alternate_markdown_links, inspect_html},
    host_cache::HostCapabilityCache,
    probes::{derive_llms_probe_urls, derive_md_probe_url},
};
use self::{
    probes::{ProbeContext, probe_llms_txt, race_markdown_probes},
    sites::SiteEndpoints,
};
use crate::{
    cache::CallTelemetry,
    config::HttpConfig,
    credentials::github::GitHubAuth,
    decisions::{DecisionAnswer, DecisionCalibration},
    http::{
        ConditionalHeaders, DEFAULT_TIMEOUT, DEFAULT_TTFB_TIMEOUT, FETCH_ACCEPT_HEADER, HttpError,
        HttpOutcome, HttpPayload, HttpRequestOptions, MAX_BODY_BYTES, MAX_RETRY_AFTER, MediaClass,
        build_fetch_client_with, get_text_with,
    },
    providers::firecrawl_search::KeylessPolicy,
    quality::{has_minimum_length, passes_quality_gate},
    ssrf::{HostPolicy, check_public_url},
};

/// Default timeout ceiling for racing alternate/`.md` probes (1.5 seconds).
pub const DEFAULT_PROBE_TIMEOUT: Duration = Duration::from_millis(1_500);

/// Options controlling one `lookup fetch` run.
#[derive(Clone, Debug, With)]
pub struct FetchOptions {
    /// Total deadline covering the fetch pipeline.
    pub timeout: Duration,
    /// Time-to-first-byte timeout before failing over to paid steps.
    pub ttfb_timeout: Duration,
    /// Timeout ceiling for racing alternate/`.md` probes.
    pub probe_timeout: Duration,
    /// Maximum HTTP 429 `Retry-After` sleep before failing fast.
    pub retry_429_max_wait: Duration,
    /// Maximum body bytes read per HTTP response.
    pub max_body_bytes: usize,
    /// Host IP policy (`PublicOnly` by default).
    pub host_policy: HostPolicy,
    /// Optional shared per-origin capability/negative probe cache.
    pub host_cache: Option<Arc<HostCapabilityCache>>,
    /// Optional query-focused highlight prompt forwarded to providers that
    /// extract query-relevant passages alongside full Markdown (such as
    /// Perplexity Context `highlights`).
    pub highlights_query: Option<String>,
    /// Optional per-URL token budget for highlight extraction.
    pub highlights_max_tokens: Option<u64>,
    /// Optional inline `noul` criteria evaluated by Perplexity `/v1/context`.
    pub context_criteria: Vec<String>,
    /// Optional `max_age_seconds` freshness ceiling sent to Perplexity
    /// `/v1/context`.
    pub perplexity_max_age_seconds: Option<u64>,
    /// Calibration thresholds for inline criteria evaluation.
    pub calibration: DecisionCalibration,
    /// Optional `fetch_policy.max_age_seconds` ceiling sent to Parallel
    /// Extract (`>= 600` seconds when set).
    pub parallel_max_age_seconds: Option<u64>,
    /// Optional shared host-scoped GitHub authenticator used by `site:github`.
    pub github_auth: Option<Arc<GitHubAuth>>,
    /// Policy governing unauthenticated Firecrawl keyless fallback when
    /// `FIRECRAWL_API_KEY` is absent.
    pub firecrawl_keyless: KeylessPolicy,
}

impl Default for FetchOptions {
    fn default() -> Self {
        Self {
            timeout: DEFAULT_TIMEOUT,
            ttfb_timeout: DEFAULT_TTFB_TIMEOUT,
            probe_timeout: DEFAULT_PROBE_TIMEOUT,
            retry_429_max_wait: MAX_RETRY_AFTER,
            max_body_bytes: MAX_BODY_BYTES,
            host_policy: HostPolicy::PublicOnly,
            host_cache: None,
            highlights_query: None,
            highlights_max_tokens: None,
            context_criteria: Vec::new(),
            perplexity_max_age_seconds: None,
            calibration: DecisionCalibration::default(),
            parallel_max_age_seconds: None,
            github_auth: None,
            firecrawl_keyless: KeylessPolicy::Disabled,
        }
    }
}

impl FetchOptions {
    /// Builds [`FetchOptions`] honoring every transport timeout, body bound,
    /// fast-429 limit, and host policy from [`HttpConfig`].
    #[must_use]
    pub fn from_http_config(
        http: &HttpConfig,
        host_cache: Option<Arc<HostCapabilityCache>>,
    ) -> Self {
        Self::default()
            .with_timeout(http.timeout)
            .with_ttfb_timeout(http.ttfb_timeout)
            .with_probe_timeout(http.probe_timeout)
            .with_retry_429_max_wait(http.retry_429_max_wait)
            .with_max_body_bytes(http.max_body_bytes)
            .with_host_policy(HostPolicy::from_http(http))
            .maybe_host_cache(host_cache)
    }
}

/// Structured result of `lookup fetch`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, With)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct FetchResult {
    /// Normalized URL originally requested.
    pub url: String,
    /// Final URL after redirects (or probe URL that served the body).
    pub final_url: String,
    /// Content type of the winning response.
    #[serde(rename = "content_type")]
    pub mime: String,
    /// Fetch step that produced [`Self::body`].
    pub method: String,
    /// Markdown or text content body.
    pub body: String,
    /// Optional query-focused highlight excerpts returned alongside
    /// [`Self::body`] (for example from Perplexity Context `highlights`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub highlights: Option<String>,
    /// Typed calibrated decision answers evaluated against the full page body
    /// when `--decide` is passed.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub decisions: BTreeMap<String, DecisionAnswer>,
    /// Whether the response body hit the byte cap and was truncated.
    pub truncated: bool,
    /// Diagnostic notes (fallback notices, skipped providers).
    pub notes: Vec<String>,
    /// Optional `ETag` validator from the primary URL response for conditional
    /// `304 Not Modified` revalidation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub etag: Option<String>,
    /// Optional `Last-Modified` validator from the primary URL response for
    /// conditional `304 Not Modified` revalidation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_modified: Option<String>,
    /// Per-call cache, latency, and real upstream cost telemetry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub telemetry: Option<CallTelemetry>,
}

impl FetchResult {
    /// Builds a [`FetchResult`] for a site handler or free pipeline step with
    /// empty optional metadata fields and `truncated = false`.
    #[must_use]
    pub(crate) fn new_site(
        url: String,
        final_url: String,
        mime: String,
        method: String,
        body: String,
    ) -> Self {
        Self {
            url,
            final_url,
            mime,
            method,
            body,
            highlights: None,
            decisions: BTreeMap::new(),
            truncated: false,
            notes: Vec::new(),
            etag: None,
            last_modified: None,
            telemetry: None,
        }
    }

    /// Returns conditional revalidation headers when this result carries a
    /// primary-URL `ETag` or `Last-Modified` validator.
    #[must_use]
    pub fn validators(&self) -> Option<ConditionalHeaders> {
        let headers = ConditionalHeaders {
            etag: self.etag.clone(),
            last_modified: self.last_modified.clone(),
        };
        (!headers.is_empty()).then_some(headers)
    }
}

/// Internal outcome of a conditional-capable free fetch.
pub(crate) enum FreeFetchOutcome {
    /// Upstream answered `304 Not Modified`.
    NotModified {
        final_url: Url,
        validators: ConditionalHeaders,
    },
    /// Free pipeline produced a full [`FetchResult`].
    Fetched(FetchResult),
}

/// Details of an anti-bot, captcha, login-wall, or WAF barrier that prevented
/// free HTML extraction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BarrierError {
    /// Classified barrier vendor (`cloudflare`, `datadome`, `generic`, ...).
    pub vendor: String,
    /// Barrier category (`challenge`, `captcha`, `login_wall`, `interstitial`,
    /// `block`).
    pub category: String,
    /// Final URL that returned the barrier page.
    pub url: Url,
}

/// Why a free fetch failed.
#[derive(Debug)]
pub enum FetchError {
    /// The input string could not be normalized into an `http`/`https` URL.
    InvalidUrl(String),
    /// The HTTP client failed to initialize.
    ClientInit(reqwest::Error),
    /// The initial GET failed.
    Http(HttpError),
    /// Anti-bot, captcha, login-wall, or WAF barrier prevented free
    /// extraction; callers with paid steps enabled fail over immediately.
    Barrier(Box<BarrierError>),
    /// Every free step failed and no partial output exceeded 100 characters.
    NoUsableContent,
    /// Paid fallback steps were skipped or failed.
    PaidFailed(String),
    /// Post-fetch decision evaluation failed or received an invalid spec.
    Decision(String),
    /// The local `unixd` daemon returned a structured RPC fault.
    Daemon {
        /// Machine-readable error code returned by the daemon.
        code: String,
        /// Human-readable error message returned by the daemon.
        message: String,
    },
}

impl fmt::Display for FetchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidUrl(input) => write!(f, "invalid URL: {input}"),
            Self::ClientInit(error) => write!(f, "failed to initialize HTTP client: {error}"),
            Self::Http(error) => write!(f, "{error}"),
            Self::Barrier(barrier) => {
                write!(
                    f,
                    "blocked by {} {} barrier at {}",
                    barrier.vendor, barrier.category, barrier.url
                )
            }
            Self::NoUsableContent => {
                f.write_str("no free fetch step produced usable content over 100 characters")
            }
            Self::PaidFailed(reason) | Self::Decision(reason) => f.write_str(reason),
            Self::Daemon { code: _, message } => f.write_str(message),
        }
    }
}

impl Error for FetchError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::ClientInit(error) => Some(error),
            Self::Http(error) => Some(error),
            Self::InvalidUrl(_)
            | Self::Barrier(_)
            | Self::NoUsableContent
            | Self::PaidFailed(_)
            | Self::Decision(_)
            | Self::Daemon {
                code: _,
                message: _,
            } => None,
        }
    }
}

/// Step 0: normalizes a user-supplied URL by repairing single-slash `http:/` /
/// `https:/` prefixes and adding `https://` when no scheme is present.
///
/// # Errors
///
/// Returns [`FetchError::InvalidUrl`] if the normalized URL is not a valid
/// `http` or `https` URL with a host.
pub fn normalize_url(raw: &str) -> Result<Url, FetchError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(FetchError::InvalidUrl(raw.to_owned()));
    }
    let repaired = repair_scheme(trimmed);
    let parsed = Url::parse(&repaired).map_err(|_err| FetchError::InvalidUrl(raw.to_owned()))?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return Err(FetchError::InvalidUrl(raw.to_owned()));
    }
    Ok(parsed)
}

fn repair_scheme(input: &str) -> String {
    let lower = input.to_ascii_lowercase();
    if lower.starts_with("https://") || lower.starts_with("http://") || input.contains("://") {
        input.to_owned()
    } else if lower.starts_with("https:/")
        && let Some(rest) = input.get("https:/".len()..)
    {
        format!("https://{rest}")
    } else if lower.starts_with("http:/")
        && let Some(rest) = input.get("http:/".len()..)
    {
        format!("http://{rest}")
    } else {
        format!("https://{input}")
    }
}

/// Executes steps 0 through 7 of the free fetch pipeline.
///
/// # Errors
///
/// Returns [`FetchError`] when URL normalization fails, the primary HTTP GET
/// fails (including unsupported binary content types), a barrier blocks
/// extraction, or no step produces usable text.
pub async fn fetch_free(raw_url: &str, options: &FetchOptions) -> Result<FetchResult, FetchError> {
    let http = HttpConfig {
        allow_private_hosts: options.host_policy == HostPolicy::AllowPrivate,
        ..HttpConfig::default()
    };
    let client = build_fetch_client_with(&http).map_err(FetchError::ClientInit)?;
    fetch_free_with_client(&client, raw_url, options).await
}

/// Executes steps 0 through 7 using a caller-supplied [`Client`].
///
/// # Errors
///
/// Returns [`FetchError`] on invalid URL, primary HTTP error, barrier block, or
/// empty result.
pub async fn fetch_free_with_client(
    client: &Client,
    raw_url: &str,
    options: &FetchOptions,
) -> Result<FetchResult, FetchError> {
    match fetch_free_conditional(client, raw_url, options, None).await? {
        FreeFetchOutcome::Fetched(result) => Ok(result),
        FreeFetchOutcome::NotModified {
            final_url,
            validators: _,
        } => Err(FetchError::Http(HttpError::Status {
            status: StatusCode::NOT_MODIFIED,
            url: final_url,
        })),
    }
}

pub(crate) async fn fetch_free_conditional(
    client: &Client,
    raw_url: &str,
    options: &FetchOptions,
    conditional: Option<&ConditionalHeaders>,
) -> Result<FreeFetchOutcome, FetchError> {
    let url = normalize_url(raw_url)?;
    check_public_url(&url, options.host_policy)
        .await
        .map_err(|err| FetchError::InvalidUrl(err.to_string()))?;
    let now = Instant::now();
    let deadline = now + options.timeout;
    let site_deadline = now + options.timeout / 2;

    // Step 1: site-specific public API handler when matched and no conditional
    // primary-page validator is being revalidated, capped at half the budget so
    // generic Steps 2-7 still have room to run on fallback.
    if conditional.is_none()
        && let Some(site_hit) = sites::fetch_site_with_deadline(
            client,
            &url,
            options,
            &SiteEndpoints::default(),
            site_deadline.min(deadline),
        )
        .await
    {
        return Ok(FreeFetchOutcome::Fetched(site_hit));
    }

    let req_opts = HttpRequestOptions::new(FETCH_ACCEPT_HEADER, deadline)
        .with_ttfb_timeout(options.ttfb_timeout)
        .with_max_body_bytes(options.max_body_bytes)
        .with_retry_429_max_wait(options.retry_429_max_wait)
        .maybe_conditional(conditional);
    let primary = match get_text_with(client, &url, &req_opts)
        .await
        .map_err(FetchError::Http)?
    {
        HttpOutcome::NotModified {
            final_url,
            validators,
        } => {
            return Ok(FreeFetchOutcome::NotModified {
                final_url,
                validators,
            });
        }
        HttpOutcome::Payload(payload) => payload,
    };

    match primary.media_class {
        MediaClass::Markdown => {
            return Ok(FreeFetchOutcome::Fetched(result_from_primary_payload(
                &url,
                primary,
                "direct-markdown",
                vec![],
            )));
        }
        MediaClass::PlainText | MediaClass::OtherText => {
            return Ok(FreeFetchOutcome::Fetched(result_from_primary_payload(
                &url,
                primary,
                "direct-text",
                vec![],
            )));
        }
        MediaClass::Binary => {
            return Err(FetchError::Http(HttpError::UnsupportedMedia {
                mime: primary.mime,
            }));
        }
        MediaClass::Html => {}
    }

    fetch_html_steps(client, &url, primary, deadline, options)
        .await
        .map(FreeFetchOutcome::Fetched)
}

async fn fetch_html_steps(
    client: &Client,
    url: &Url,
    primary: HttpPayload,
    deadline: Instant,
    options: &FetchOptions,
) -> Result<FetchResult, FetchError> {
    let inspection = inspect_html(&primary.body, &primary.final_url, primary.status.as_u16());
    let readability_passes = inspection
        .markdown
        .as_deref()
        .is_some_and(passes_quality_gate);

    if let Some(barrier) = inspection.barrier
        && !readability_passes
    {
        return Err(FetchError::Barrier(Box::new(BarrierError {
            vendor: barrier.vendor.to_owned(),
            category: barrier.kind.as_str().to_owned(),
            url: primary.final_url,
        })));
    }

    let ctx = ProbeContext {
        client,
        requested: url,
        deadline,
        options,
    };
    let mut fallback: Option<FetchResult> = None;

    let winner = if let Some(hit) = race_markdown_probes(
        &ctx,
        &primary.final_url,
        inspection.alternate_markdown_links,
        &mut fallback,
    )
    .await
    {
        Some(hit)
    } else if let Some(hit) = accept_or_record_primary(
        url,
        &primary,
        "readability",
        inspection.markdown,
        &mut fallback,
    ) {
        Some(hit)
    } else if let Some(hit) = accept_or_record_primary(
        url,
        &primary,
        "spa-json",
        inspection.spa_markdown,
        &mut fallback,
    ) {
        Some(hit)
    } else {
        probe_llms_txt(&ctx, &primary.final_url, &mut fallback).await
    };

    winner
        .or_else(|| {
            fallback.map(|mut best| {
                best.notes.push(
                    "no step passed the quality gate; returned best partial output".to_owned(),
                );
                best
            })
        })
        .ok_or(FetchError::NoUsableContent)
}

fn accept_or_record_primary(
    requested: &Url,
    primary: &HttpPayload,
    method: &str,
    markdown: Option<String>,
    fallback: &mut Option<FetchResult>,
) -> Option<FetchResult> {
    let candidate = primary_extracted_result(requested, primary, method, markdown?);
    if passes_quality_gate(&candidate.body) {
        Some(candidate)
    } else {
        record_fallback(fallback, candidate);
        None
    }
}

fn primary_extracted_result(
    requested: &Url,
    primary: &HttpPayload,
    method: &str,
    body: String,
) -> FetchResult {
    let mut res = FetchResult::new_site(
        requested.to_string(),
        primary.final_url.to_string(),
        primary.mime.clone(),
        method.to_owned(),
        body,
    )
    .maybe_etag(primary.etag.clone())
    .maybe_last_modified(primary.last_modified.clone());
    res.truncated = primary.truncated;
    res
}

fn result_from_primary_payload(
    requested: &Url,
    payload: HttpPayload,
    method: &str,
    notes: Vec<String>,
) -> FetchResult {
    let mut res = FetchResult::new_site(
        requested.to_string(),
        payload.final_url.to_string(),
        payload.mime,
        method.to_owned(),
        payload.body,
    )
    .with_notes(notes)
    .maybe_etag(payload.etag)
    .maybe_last_modified(payload.last_modified);
    res.truncated = payload.truncated;
    res
}

pub(super) fn result_from_probe_payload(
    requested: &Url,
    payload: HttpPayload,
    method: &str,
    notes: Vec<String>,
) -> FetchResult {
    let mut res = FetchResult::new_site(
        requested.to_string(),
        payload.final_url.to_string(),
        payload.mime,
        method.to_owned(),
        payload.body,
    )
    .with_notes(notes);
    res.truncated = payload.truncated;
    res
}

pub(super) fn record_fallback(slot: &mut Option<FetchResult>, candidate: FetchResult) {
    if slot.is_none() && has_minimum_length(&candidate.body) {
        *slot = Some(candidate);
    }
}
