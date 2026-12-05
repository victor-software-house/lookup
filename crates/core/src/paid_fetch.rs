//! Paid fetch fallback steps (`LKP-004`): Exa `/contents`, Perplexity
//! Context (`POST /v1/context`), and optional Firecrawl `/v2/scrape`.
//!
//! Paid steps run only after free steps 0 to 7 fail (or fall back to a
//! low-quality body), or when explicitly selected with `--provider NAME`.
//! Every paid call runs over a dedicated `reqwest::Client` built with
//! [`reqwest::redirect::Policy::none`] so API keys are never forwarded across
//! redirects, and no API key ever appears in logs, notes, errors, or cache
//! keys.

use std::collections::BTreeMap;
use std::fmt;
use std::num::NonZeroU64;
use std::time::Duration;

use lookup_exa_api::{ApiKey as ExaKey, Client as ExaClient, types as exa_types};
use lookup_firecrawl_api::{ApiKey as FirecrawlKey, Client as FirecrawlClient, types as fc_types};
use lookup_parallel_api::types::error::ConversionError as ParallelConversionError;
use lookup_parallel_api::{
    ApiKey as ParallelKey, Client as ParallelClient, types as parallel_types,
};
use lookup_perplexity_api::{
    ApiKey as PerplexityKey, Client as PerplexityClient, types as pplx_types,
};
use reqwest::redirect::Policy as RedirectPolicy;
use reqwest::{Client, StatusCode};
use url::Url;

use crate::cache::{CallTelemetry, PaidMode, classify_failure};
use crate::config::{PaidFetchProvider, walk_providers};
use crate::credentials::{SecretBroker, non_empty_env};
use crate::fetch::{
    FetchError, FetchOptions, FetchResult, FreeFetchOutcome, fetch_free_conditional, normalize_url,
};
use crate::http::{ConditionalHeaders, HttpError};

/// Base URLs for paid fetch providers (production defaults or local test
/// servers).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PaidEndpoints {
    /// Base URL for Exa `/contents`.
    pub exa: String,
    /// Base URL for Perplexity `/v1/context`.
    pub perplexity: String,
    /// Base URL for Firecrawl `/scrape`.
    pub firecrawl: String,
    /// Base URL for Parallel `/v1/extract`.
    pub parallel: String,
}

impl Default for PaidEndpoints {
    fn default() -> Self {
        Self {
            exa: lookup_exa_api::BASE_URL.to_owned(),
            perplexity: lookup_perplexity_api::BASE_URL.to_owned(),
            firecrawl: lookup_firecrawl_api::BASE_URL.to_owned(),
            parallel: lookup_parallel_api::BASE_URL.to_owned(),
        }
    }
}

/// Optional provider API keys supplied from the operator's environment.
///
/// `Debug` redacts every present key so secrets never leak into diagnostics.
#[derive(Clone, Default)]
pub struct PaidKeys {
    /// `EXA_API_KEY`.
    pub exa: Option<String>,
    /// `PERPLEXITY_API_KEY`.
    pub perplexity: Option<String>,
    /// `FIRECRAWL_API_KEY`.
    pub firecrawl: Option<String>,
    /// `TYPESAFE_API_KEY`.
    pub typesafe: Option<String>,
    /// `PARALLEL_API_KEY`.
    pub parallel: Option<String>,
}

impl PaidKeys {
    /// Reads non-empty provider API keys from the process environment.
    #[must_use]
    pub fn from_env() -> Self {
        Self {
            exa: non_empty_env("EXA_API_KEY"),
            perplexity: non_empty_env("PERPLEXITY_API_KEY"),
            firecrawl: non_empty_env("FIRECRAWL_API_KEY"),
            typesafe: non_empty_env("TYPESAFE_API_KEY"),
            parallel: non_empty_env("PARALLEL_API_KEY"),
        }
    }

    /// Returns whether the named environment variable has a non-empty key.
    #[must_use]
    pub(crate) fn has(&self, env_var: &str) -> bool {
        self.get(env_var).is_some()
    }

    /// Returns the non-empty key for `env_var` or a descriptive error.
    pub(crate) fn require(&self, env_var: &str) -> Result<&str, String> {
        self.get(env_var)
            .ok_or_else(|| format!("`{env_var}` is not set"))
    }

    fn get(&self, env_var: &str) -> Option<&str> {
        let raw = match env_var {
            "EXA_API_KEY" => self.exa.as_deref(),
            "PERPLEXITY_API_KEY" => self.perplexity.as_deref(),
            "FIRECRAWL_API_KEY" => self.firecrawl.as_deref(),
            "TYPESAFE_API_KEY" => self.typesafe.as_deref(),
            "PARALLEL_API_KEY" => self.parallel.as_deref(),
            _ => None,
        };
        raw.filter(|v| !v.is_empty())
    }

    fn has_env_var(&self, name: &str) -> bool {
        self.has(name)
    }

    fn key_for(&self, provider: PaidFetchProvider) -> Option<&str> {
        self.get(provider.env_var())
    }
}

impl fmt::Debug for PaidKeys {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PaidKeys")
            .field("exa", &self.exa.as_ref().map(|_| "<redacted>"))
            .field(
                "perplexity",
                &self.perplexity.as_ref().map(|_| "<redacted>"),
            )
            .field("firecrawl", &self.firecrawl.as_ref().map(|_| "<redacted>"))
            .field("typesafe", &self.typesafe.as_ref().map(|_| "<redacted>"))
            .field("parallel", &self.parallel.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

/// Builds the non-redirecting HTTP client shared by paid API clients so no
/// `x-api-key` or `Authorization` header can follow a redirect to another
/// host.
///
/// # Errors
///
/// Returns an error if the TLS backend fails to initialize.
pub fn build_paid_client(timeout: Duration) -> Result<Client, reqwest::Error> {
    Client::builder()
        .redirect(RedirectPolicy::none())
        .timeout(timeout)
        .user_agent(format!("lookup/{}", env!("CARGO_PKG_VERSION")))
        .build()
}

/// Options controlling paid fetch fallback behavior.
#[derive(Clone, Debug)]
pub struct PaidFetchOptions<'a> {
    /// Ordered list of paid providers tried when free steps fail.
    pub order: &'a [PaidFetchProvider],
    /// Optional explicit `--provider` override (skips free steps and fallback).
    pub only: Option<PaidFetchProvider>,
    /// Whether paid steps are permitted.
    pub paid: PaidMode,
    /// Provider API keys.
    pub keys: &'a PaidKeys,
    /// Provider base URLs.
    pub endpoints: &'a PaidEndpoints,
}

/// Executes `lookup fetch` trying free steps 0 to 7 first, then walking
/// configured paid providers only on failure, barrier, or low-quality fallback
/// (or directly when `paid_opts.only` is set).
///
/// # Errors
///
/// Returns [`FetchError`] when URL normalization fails, `--no-paid` blocks the
/// only available path, or every attempted step fails.
pub async fn fetch_with_paid(
    free_client: &Client,
    raw_url: &str,
    options: &FetchOptions,
    paid_opts: &PaidFetchOptions<'_>,
) -> Result<FetchResult, FetchError> {
    match fetch_with_paid_conditional(free_client, raw_url, options, paid_opts, None).await? {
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

/// Key material resolved eagerly (caller-supplied) or lazily (via
/// [`SecretBroker`] only if a paid provider step actually executes).
#[derive(Clone, Copy)]
pub(crate) enum LazyPaidKeys<'a> {
    Explicit(&'a PaidKeys),
    Broker(&'a SecretBroker),
}

pub(crate) struct LazyPaidFetchOptions<'a> {
    pub order: &'a [PaidFetchProvider],
    pub only: Option<PaidFetchProvider>,
    pub paid: PaidMode,
    pub keys: LazyPaidKeys<'a>,
    pub endpoints: &'a PaidEndpoints,
}

pub(crate) async fn fetch_with_paid_conditional(
    free_client: &Client,
    raw_url: &str,
    options: &FetchOptions,
    paid_opts: &PaidFetchOptions<'_>,
    conditional: Option<&ConditionalHeaders>,
) -> Result<FreeFetchOutcome, FetchError> {
    let lazy = LazyPaidFetchOptions {
        order: paid_opts.order,
        only: paid_opts.only,
        paid: paid_opts.paid,
        keys: LazyPaidKeys::Explicit(paid_opts.keys),
        endpoints: paid_opts.endpoints,
    };
    fetch_with_paid_lazy(free_client, raw_url, options, &lazy, conditional).await
}

pub(crate) async fn fetch_with_paid_lazy(
    free_client: &Client,
    raw_url: &str,
    options: &FetchOptions,
    paid_opts: &LazyPaidFetchOptions<'_>,
    conditional: Option<&ConditionalHeaders>,
) -> Result<FreeFetchOutcome, FetchError> {
    let url = normalize_url(raw_url)?;

    if let Some(provider) = paid_opts.only {
        let mut result = run_paid_walk(&url, options, paid_opts, Some(provider), None).await?;
        note_missing_highlights(options, None, &mut result);
        return Ok(FreeFetchOutcome::Fetched(result));
    }

    let highlights_failure = match try_perplexity_highlights(&url, options, paid_opts).await {
        HighlightsPrewalk::Fetched(result) => return Ok(FreeFetchOutcome::Fetched(*result)),
        HighlightsPrewalk::Failed(reason) => Some(reason),
        HighlightsPrewalk::NotApplicable => None,
    };
    let remaining_order: Vec<PaidFetchProvider> = if highlights_failure.is_some() {
        paid_opts
            .order
            .iter()
            .copied()
            .filter(|provider| *provider != PaidFetchProvider::Perplexity)
            .collect()
    } else {
        Vec::new()
    };
    let fallback_paid_opts = LazyPaidFetchOptions {
        order: if highlights_failure.is_some() { &remaining_order } else { paid_opts.order },
        only: paid_opts.only,
        paid: paid_opts.paid,
        keys: paid_opts.keys,
        endpoints: paid_opts.endpoints,
    };

    match fetch_free_conditional(free_client, url.as_str(), options, conditional).await {
        Ok(FreeFetchOutcome::NotModified {
            final_url,
            validators,
        }) => Ok(FreeFetchOutcome::NotModified {
            final_url,
            validators,
        }),
        Ok(FreeFetchOutcome::Fetched(mut result)) if !is_quality_fallback(&result) => {
            note_missing_highlights(options, highlights_failure, &mut result);
            Ok(FreeFetchOutcome::Fetched(result))
        }
        Ok(FreeFetchOutcome::Fetched(mut low_quality)) => {
            if paid_opts.paid == PaidMode::Disabled {
                note_missing_highlights(options, highlights_failure, &mut low_quality);
                return Ok(FreeFetchOutcome::Fetched(low_quality));
            }
            let mut result =
                run_paid_walk(&url, options, &fallback_paid_opts, None, Some(low_quality)).await?;
            note_missing_highlights(options, highlights_failure, &mut result);
            Ok(FreeFetchOutcome::Fetched(result))
        }
        Err(free_error) => {
            if paid_opts.paid == PaidMode::Disabled {
                return Err(free_error);
            }
            match run_paid_walk(&url, options, &fallback_paid_opts, None, None).await {
                Ok(mut paid_result) => {
                    paid_result
                        .notes
                        .insert(0, format!("free fetch failed: {free_error}"));
                    note_missing_highlights(options, highlights_failure, &mut paid_result);
                    Ok(FreeFetchOutcome::Fetched(paid_result))
                }
                Err(FetchError::PaidFailed(_)) if classify_failure(&free_error).is_some() => {
                    Err(free_error)
                }
                Err(FetchError::PaidFailed(reason)) => {
                    let detail = match highlights_failure {
                        Some(hl_err) if fallback_paid_opts.order.is_empty() => {
                            format!("{free_error}; {hl_err}")
                        }
                        Some(hl_err) => format!("{free_error}; {hl_err}; {reason}"),
                        None => format!("{free_error}; {reason}"),
                    };
                    Err(FetchError::PaidFailed(detail))
                }
                Err(other) => Err(other),
            }
        }
    }
}

enum HighlightsPrewalk {
    NotApplicable,
    Fetched(Box<FetchResult>),
    Failed(String),
}

async fn try_perplexity_highlights(
    url: &Url,
    options: &FetchOptions,
    paid_opts: &LazyPaidFetchOptions<'_>,
) -> HighlightsPrewalk {
    if !wants_highlights(options)
        || paid_opts.paid != PaidMode::Allowed
        || !paid_opts.order.contains(&PaidFetchProvider::Perplexity)
    {
        return HighlightsPrewalk::NotApplicable;
    }
    match run_paid_walk(
        url,
        options,
        paid_opts,
        Some(PaidFetchProvider::Perplexity),
        None,
    )
    .await
    {
        Ok(mut result) => {
            note_missing_highlights(options, None, &mut result);
            HighlightsPrewalk::Fetched(Box::new(result))
        }
        Err(err) => HighlightsPrewalk::Failed(format!("perplexity highlights failed: {err}")),
    }
}

const fn wants_highlights(options: &FetchOptions) -> bool {
    options.highlights_query.is_some() || options.highlights_max_tokens.is_some()
}

fn note_missing_highlights(
    options: &FetchOptions,
    highlights_failure: Option<String>,
    result: &mut FetchResult,
) {
    if let Some(failure) = highlights_failure {
        result.notes.push(failure);
    }
    if wants_highlights(options) && result.highlights.is_none() {
        result.notes.push(format!(
            "highlights unavailable: served by {}",
            result.method
        ));
    }
}

fn is_quality_fallback(result: &FetchResult) -> bool {
    result
        .notes
        .iter()
        .any(|note| note.contains("quality gate"))
}

async fn run_paid_walk(
    url: &Url,
    options: &FetchOptions,
    paid_opts: &LazyPaidFetchOptions<'_>,
    only: Option<PaidFetchProvider>,
    free_fallback: Option<FetchResult>,
) -> Result<FetchResult, FetchError> {
    let resolved_storage;
    let keys = match paid_opts.keys {
        LazyPaidKeys::Explicit(explicit) => explicit,
        LazyPaidKeys::Broker(broker) => {
            resolved_storage = broker.resolve_paid_keys().await;
            &resolved_storage
        }
    };
    let paid_client = build_paid_client(options.timeout).map_err(FetchError::ClientInit)?;
    let walk = walk_providers(
        paid_opts.order,
        only,
        paid_opts.paid,
        |var| keys.has_env_var(var),
        |provider| {
            call_paid_provider(
                &paid_client,
                provider,
                url,
                options,
                keys,
                paid_opts.endpoints,
            )
        },
    )
    .await;

    match walk {
        Ok(mut success) => {
            success.value.notes.splice(0..0, success.notes);
            Ok(success.value)
        }
        Err(walk_err) => {
            if let Some(mut fallback) = free_fallback {
                fallback.notes.extend(walk_err.notes);
                return Ok(fallback);
            }
            let detail = if walk_err.notes.is_empty() {
                walk_err.message
            } else {
                walk_err.notes.join("; ")
            };
            Err(FetchError::PaidFailed(detail))
        }
    }
}

async fn call_paid_provider(
    client: &Client,
    provider: PaidFetchProvider,
    url: &Url,
    options: &FetchOptions,
    keys: &PaidKeys,
    endpoints: &PaidEndpoints,
) -> Result<FetchResult, String> {
    let key = keys
        .key_for(provider)
        .ok_or_else(|| format!("`{}` is not set", provider.env_var()))?;
    match provider {
        PaidFetchProvider::Exa => fetch_via_exa(client, &endpoints.exa, key, url).await,
        PaidFetchProvider::Perplexity => {
            fetch_via_perplexity(
                client,
                &endpoints.perplexity,
                key,
                url,
                options.highlights_query.as_deref(),
                options.highlights_max_tokens,
            )
            .await
        }
        PaidFetchProvider::Firecrawl => {
            fetch_via_firecrawl(client, &endpoints.firecrawl, key, url).await
        }
        PaidFetchProvider::Parallel => {
            fetch_via_parallel(
                client,
                &endpoints.parallel,
                key,
                url,
                options.highlights_query.as_deref(),
                options.parallel_max_age_seconds,
            )
            .await
        }
    }
}

async fn fetch_via_exa(
    http: &Client,
    base_url: &str,
    key: &str,
    url: &Url,
) -> Result<FetchResult, String> {
    let api_key = ExaKey::new(key).map_err(|err| err.to_string())?;
    let client = ExaClient::new_with_client(base_url, http.clone(), api_key);
    let url_item: exa_types::ContentsRequestUrlsItem = url
        .as_str()
        .parse()
        .map_err(|err| format!("URL rejected by Exa contents schema: {err}"))?;
    let response = client
        .get_contents()
        .body_map(|body| {
            body.urls(vec![url_item]).text(Some(
                exa_types::ContentsRequestText::SimpleTextRetrieval(true),
            ))
        })
        .send()
        .await
        .map_err(|err| sanitize_error(&err.to_string(), key))?
        .into_inner();
    let cost_usd = response
        .cost_dollars
        .and_then(|cost| cost.total)
        .map(f64::from);
    let first = response
        .results
        .into_iter()
        .next()
        .ok_or_else(|| "Exa returned no content results".to_owned())?;
    let body = first
        .text
        .filter(|text| !text.trim().is_empty())
        .ok_or_else(|| "Exa returned an empty body".to_owned())?;
    Ok(FetchResult {
        url: url.to_string(),
        final_url: first.url,
        content_type: "text/markdown".to_owned(),
        method: "exa-contents".to_owned(),
        truncated: false,
        notes: Vec::new(),
        body,
        highlights: None,
        decisions: BTreeMap::new(),
        etag: None,
        last_modified: None,
        telemetry: CallTelemetry::from_upstream_cost(cost_usd),
    })
}

async fn fetch_via_perplexity(
    http: &Client,
    base_url: &str,
    key: &str,
    url: &Url,
    highlights_query: Option<&str>,
    highlights_max_tokens: Option<u64>,
) -> Result<FetchResult, String> {
    let api_key = PerplexityKey::new(key).map_err(|err| err.to_string())?;
    let client = PerplexityClient::new_with_client(base_url, http.clone(), api_key);
    let highlights_cfg = match highlights_query.map(str::trim).filter(|q| !q.is_empty()) {
        Some(raw_query) => {
            let query: pplx_types::ContextHighlightsQuery = raw_query
                .parse()
                .map_err(|err| format!("invalid highlights query: {err}"))?;
            let mut builder = pplx_types::ContextHighlights::builder().query(query);
            if let Some(raw_tokens) = highlights_max_tokens {
                let tokens = NonZeroU64::new(raw_tokens)
                    .ok_or_else(|| "highlights_max_tokens must be at least 1".to_owned())?;
                builder = builder.max_tokens_per_url(tokens);
            }
            let cfg: pplx_types::ContextHighlights = builder
                .try_into()
                .map_err(|err: pplx_types::error::ConversionError| err.to_string())?;
            Some(cfg)
        }
        None => None,
    };
    let response = client
        .context()
        .body_map(|mut body| {
            body = body.urls(vec![url.to_string()]);
            if let Some(cfg) = highlights_cfg {
                body = body
                    .formats(Some(vec![
                        pplx_types::ContextRequestFormatsItem::Markdown,
                        pplx_types::ContextRequestFormatsItem::Highlights,
                    ]))
                    .highlights(Some(cfg));
            }
            body
        })
        .send()
        .await
        .map_err(|err| sanitize_error(&err.to_string(), key))?
        .into_inner();
    let cost_usd = Some(response.usage.cost.total_cost);
    let first = response
        .results
        .into_iter()
        .next()
        .ok_or_else(|| "Perplexity Context returned no results".to_owned())?;
    if first.status.type_ != pplx_types::ContextStatusType::Ok {
        let msg = first
            .status
            .message
            .unwrap_or_else(|| format!("{:?}", first.status.type_));
        return Err(format!("Perplexity Context status: {msg}"));
    }
    let body = first
        .markdown
        .filter(|text| !text.trim().is_empty())
        .ok_or_else(|| "Perplexity Context returned an empty body".to_owned())?;
    let highlights = first.highlights.filter(|text| !text.trim().is_empty());
    Ok(FetchResult {
        url: url.to_string(),
        final_url: first.url,
        content_type: "text/markdown".to_owned(),
        method: "perplexity-context".to_owned(),
        truncated: false,
        notes: Vec::new(),
        body,
        highlights,
        decisions: BTreeMap::new(),
        etag: None,
        last_modified: None,
        telemetry: CallTelemetry::from_upstream_cost(cost_usd),
    })
}

async fn fetch_via_firecrawl(
    http: &Client,
    base_url: &str,
    key: &str,
    url: &Url,
) -> Result<FetchResult, String> {
    let api_key = FirecrawlKey::new(key).map_err(|err| err.to_string())?;
    let client = FirecrawlClient::new_with_client(base_url, http.clone(), api_key);
    let response = client
        .scrape_and_extract_from_url()
        .body_map(|body| body.url(url.as_str()))
        .send()
        .await
        .map_err(|err| sanitize_error(&err.to_string(), key))?
        .into_inner();
    let fc_types::ScrapeAndExtractFromUrlResponse::ScrapeResponse(scrape) = response else {
        return Err("Firecrawl returned a non-scrape response".to_owned());
    };
    let body = scrape
        .data
        .and_then(|data| data.markdown)
        .filter(|text| !text.trim().is_empty())
        .ok_or_else(|| "Firecrawl returned an empty markdown body".to_owned())?;
    Ok(FetchResult {
        url: url.to_string(),
        final_url: url.to_string(),
        content_type: "text/markdown".to_owned(),
        method: "firecrawl-scrape".to_owned(),
        truncated: false,
        notes: Vec::new(),
        body,
        highlights: None,
        decisions: BTreeMap::new(),
        etag: None,
        last_modified: None,
        telemetry: None,
    })
}

async fn fetch_via_parallel(
    http: &Client,
    base_url: &str,
    key: &str,
    url: &Url,
    highlights_query: Option<&str>,
    max_age_seconds: Option<u64>,
) -> Result<FetchResult, String> {
    let api_key = ParallelKey::new(key).map_err(|err| err.to_string())?;
    let client = ParallelClient::new_with_client(base_url, http.clone(), api_key);
    let objective = highlights_query
        .map(str::trim)
        .filter(|q| !q.is_empty())
        .map(ToOwned::to_owned);
    let fetch_policy = match max_age_seconds {
        Some(seconds) => {
            let max_age = i64::try_from(seconds)
                .map_err(|err| format!("invalid parallel.max_age_seconds: {err}"))?;
            let built: parallel_types::FetchPolicy = parallel_types::FetchPolicy::builder()
                .max_age_seconds(Some(max_age))
                .try_into()
                .map_err(|err: ParallelConversionError| err.to_string())?;
            Some(built)
        }
        None => None,
    };
    let advanced: parallel_types::AdvancedExtractSettings =
        parallel_types::AdvancedExtractSettings::builder()
            .full_content(Some(parallel_types::FullContent::Boolean(true)))
            .fetch_policy(fetch_policy)
            .try_into()
            .map_err(|err: ParallelConversionError| err.to_string())?;
    let want_highlights = objective.is_some();
    let response = client
        .extract()
        .body_map(|mut body| {
            body = body
                .urls(vec![url.to_string()])
                .advanced_settings(Some(advanced));
            if let Some(obj) = objective {
                body = body.objective(Some(obj));
            }
            body
        })
        .send()
        .await
        .map_err(|err| sanitize_error(&err.to_string(), key))?
        .into_inner();
    let mut notes = Vec::new();
    for warning in response.warnings.unwrap_or_default() {
        notes.push(format!(
            "parallel warning ({}): {}",
            warning.type_, warning.message
        ));
    }
    let Some(first) = response.results.into_iter().next() else {
        if let Some(err) = response.errors.into_iter().next() {
            let status = err
                .http_status_code
                .map_or_else(|| "no status".to_owned(), |code| format!("HTTP {code}"));
            return Err(format!(
                "Parallel Extract error ({}): {status}",
                err.error_type
            ));
        }
        return Err("Parallel Extract returned no results".to_owned());
    };
    let excerpts = first
        .excerpts
        .into_iter()
        .filter(|item| !item.trim().is_empty())
        .collect::<Vec<_>>();
    let body = first
        .full_content
        .filter(|text| !text.trim().is_empty())
        .or_else(|| (!excerpts.is_empty()).then(|| join_paragraphs(&excerpts)))
        .ok_or_else(|| "Parallel Extract returned an empty body".to_owned())?;
    let highlights = (want_highlights && !excerpts.is_empty()).then(|| join_paragraphs(&excerpts));
    Ok(FetchResult {
        url: url.to_string(),
        final_url: first.url,
        content_type: "text/markdown".to_owned(),
        method: "parallel-extract".to_owned(),
        truncated: false,
        notes,
        body,
        highlights,
        decisions: BTreeMap::new(),
        etag: None,
        last_modified: None,
        telemetry: None,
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

/// Strips any accidental echo of an API key from a third-party error string.
pub(crate) fn redact_secret(message: &str, secret: &str) -> String {
    if secret.is_empty() {
        message.to_owned()
    } else {
        message.replace(secret, "<redacted>")
    }
}

fn sanitize_error(message: &str, key: &str) -> String {
    redact_secret(message, key)
}
