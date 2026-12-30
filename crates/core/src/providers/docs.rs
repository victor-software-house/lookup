//! Multi-engine developer documentation lookup (`lookup docs`): Context7
//! (optional `CONTEXT7_API_KEY` with keyless fallback), `docs.rs` rustdoc JSON
//! (`.json.zst` via pure-Rust `ruzstd`), `DeepWiki` MCP Streamable HTTP, and
//! paid Firecrawl Alexandria developer documentation search.

mod alexandria;
mod context7;
mod deepwiki;
mod docs_rs;

use std::{fmt, str::FromStr, time::Duration};

use bok::{EnumStr, With};
use serde::{Deserialize, Serialize};
use thiserror::Error as ThisError;
use unixd::cache::{Cache, Error as CacheError, Key, Policy};

use crate::{
    cache::{
        CACHE_SCHEMA_VERSION, CachePolicy, CacheSpec, CacheStatus, CacheableResult, CallTelemetry,
        PaidMode, cached_request,
    },
    config::{
        DEFAULT_CONTEXT7_URL, DEFAULT_DEEPWIKI_MCP_URL, DEFAULT_DOCS_RS_URL, DEFAULT_INDEX_LIMIT,
        DocsConfig, MAX_INDEX_LIMIT,
    },
    credentials::{ProviderKey, SecretBroker},
    providers::{DocsProvider, ParseProviderError, ProviderSpec, provider_cache_part},
};

/// Catalogued Firecrawl Alexandria tool executed via `POST /scrape` when
/// `--alexandria-tool` is passed to `lookup docs`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, EnumStr)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[bok(
    rename_all = "kebab-case",
    copy,
    trim,
    case_insensitive,
    no_from_str,
    serde
)]
pub enum AlexandriaDocTool {
    /// `DevDocs` documentation index (`firecrawl-devdocs` / `docs/list`).
    Devdocs,
    /// `docs.rs` crate documentation index (`firecrawl-docs-rs` /
    /// `crates/list`).
    DocsRs,
    /// `pkg.go.dev` Go package docs index (`firecrawl-pkg-go-dev` /
    /// `packages/list`).
    PkgGoDev,
    /// GitHub repository release notes (`github-com` /
    /// `repositories/releases`).
    GithubReleases,
}

impl AlexandriaDocTool {
    /// Returns the catalogued `(provider, capability)` pair for Firecrawl
    /// `POST /scrape` Alexandria execution.
    #[must_use]
    pub const fn provider_capability(self) -> (&'static str, &'static str) {
        match self {
            Self::Devdocs => ("firecrawl-devdocs", "docs/list"),
            Self::DocsRs => ("firecrawl-docs-rs", "crates/list"),
            Self::PkgGoDev => ("firecrawl-pkg-go-dev", "packages/list"),
            Self::GithubReleases => ("github-com", "repositories/releases"),
        }
    }
}

impl FromStr for AlexandriaDocTool {
    type Err = ParseProviderError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse_str(s).ok_or_else(|| ParseProviderError {
            command: "docs.alexandria_tool",
            rejected: s.trim().to_ascii_lowercase(),
            allowed: "devdocs, docs-rs, pkg-go-dev, github-releases",
        })
    }
}

/// Parameters for one `lookup docs` call.
#[derive(Clone, Debug, PartialEq, Eq, With)]
pub struct DocsQuery {
    /// Library, crate, package, or repository (`owner/repo`) identifier.
    pub query: String,
    /// Optional symbol, API, or question focus within the library docs.
    pub topic: Option<String>,
    /// Optional pinned library/crate version (for example `1.0.0` or `latest`).
    pub version: Option<String>,
    /// Optional catalogued Firecrawl Alexandria tool executed via
    /// `POST /scrape` (`devdocs`, `docs-rs`, `pkg-go-dev`, `github-releases`).
    pub alexandria_tool: Option<AlexandriaDocTool>,
    /// Maximum hits to return (`1..=30`, default `10`).
    pub limit: u64,
    /// Per-provider HTTP timeout.
    pub timeout: Duration,
}

impl DocsQuery {
    /// Creates default documentation search parameters for `query`.
    #[must_use]
    pub fn new(query: impl Into<String>) -> Self {
        Self {
            query: query.into(),
            topic: None,
            version: None,
            alexandria_tool: None,
            limit: DEFAULT_INDEX_LIMIT,
            timeout: Duration::from_secs(20),
        }
    }
}

/// One structured documentation hit returned by `lookup docs`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, With)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct DocsHit {
    /// Winning documentation provider (`context7`, `docs-rs`, `deepwiki`,
    /// `alexandria`).
    pub provider: String,
    /// Library, crate, or repository name.
    pub library: String,
    /// Section, symbol, or page title.
    pub title: String,
    /// Canonical documentation URL.
    pub url: String,
    /// Documentation excerpt or signature summary.
    pub snippet: String,
    /// Optional library/crate version when reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// Optional symbol or section category (`struct`, `fn`, `trait`, `guide`,
    /// `wiki`, `docset`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
}

impl DocsHit {
    /// Constructs a [`DocsHit`] with required display fields and empty
    /// optional metadata.
    #[must_use]
    pub fn new(
        provider: impl Into<String>,
        library: impl Into<String>,
        title: impl Into<String>,
        url: impl Into<String>,
        snippet: impl Into<String>,
    ) -> Self {
        Self {
            provider: provider.into(),
            library: library.into(),
            title: title.into(),
            url: url.into(),
            snippet: snippet.into(),
            version: None,
            category: None,
        }
    }
}

/// Structured result of `lookup docs`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct DocsResult {
    /// Original library/crate/repo query.
    pub query: String,
    /// Winning documentation provider.
    pub method: String,
    /// Ranked documentation snippets.
    pub results: Vec<DocsHit>,
    /// Diagnostic notes (skipped engines, empty-hit fallthroughs, cache stale
    /// notices).
    pub notes: Vec<String>,
    /// Per-call cache, latency, and telemetry metadata.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub telemetry: Option<CallTelemetry>,
}

impl CacheableResult for DocsResult {
    fn push_note(&mut self, note: String) {
        self.notes.push(note);
    }

    fn apply_cache_outcome(&mut self, status: CacheStatus) {
        CallTelemetry::apply_cache_outcome(&mut self.telemetry, status);
    }
}

/// Base URLs for the four documentation index providers (production defaults
/// or local test servers).
#[derive(Clone, Debug, PartialEq, Eq, With)]
pub struct DocsEndpoints {
    /// Context7 REST API base URL.
    pub context7: String,
    /// `docs.rs` base URL.
    pub docs_rs: String,
    /// Official `DeepWiki` MCP Streamable HTTP endpoint.
    pub deepwiki_mcp: String,
    /// Firecrawl v2 API base URL (for `alexandria`).
    pub firecrawl: String,
}

impl Default for DocsEndpoints {
    fn default() -> Self {
        Self {
            context7: DEFAULT_CONTEXT7_URL.to_owned(),
            docs_rs: DEFAULT_DOCS_RS_URL.to_owned(),
            deepwiki_mcp: DEFAULT_DEEPWIKI_MCP_URL.to_owned(),
            firecrawl: lookup_firecrawl_api::BASE_URL.to_owned(),
        }
    }
}

impl DocsEndpoints {
    /// Derives runtime endpoints from `[docs]` configuration.
    #[must_use]
    pub fn from_config(cfg: &DocsConfig) -> Self {
        cfg.endpoints.clone()
    }

    fn cache_fingerprint(&self) -> String {
        [
            self.context7.as_str(),
            self.docs_rs.as_str(),
            self.deepwiki_mcp.as_str(),
            self.firecrawl.as_str(),
        ]
        .join("|")
    }
}

/// Optional credentials for Context7 and Firecrawl Alexandria docs search.
///
/// `Debug` redacts all secret values.
#[derive(Clone, Default)]
pub struct DocsCredentials {
    /// Optional `CONTEXT7_API_KEY` (keyless fallback runs when `None`).
    pub context7_key: Option<String>,
    /// Optional `FIRECRAWL_API_KEY` (required for paid `alexandria`).
    pub firecrawl_key: Option<String>,
}

impl fmt::Debug for DocsCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DocsCredentials")
            .field(
                "context7_key",
                &self.context7_key.as_ref().map(|_| "<redacted>"),
            )
            .field(
                "firecrawl_key",
                &self.firecrawl_key.as_ref().map(|_| "<redacted>"),
            )
            .finish()
    }
}

impl DocsCredentials {
    /// Resolves Context7 and Firecrawl credentials through `broker`.
    pub async fn resolve(broker: &SecretBroker, paid: PaidMode) -> Self {
        let (context7_key, firecrawl_key) =
            tokio::join!(broker.resolve_key(ProviderKey::Context7), async {
                if paid == PaidMode::Allowed {
                    broker.resolve_key(ProviderKey::Firecrawl).await
                } else {
                    None
                }
            },);
        Self {
            context7_key,
            firecrawl_key,
        }
    }
}

/// Structured error returned by `lookup docs`.
#[derive(Debug, ThisError)]
pub enum DocsError {
    /// Empty or whitespace-only documentation query.
    #[error("docs query must not be empty")]
    EmptyQuery,
    /// Limit outside `1..=30`.
    #[error("docs limit {limit} must be between 1 and {max}")]
    InvalidLimit {
        /// Requested limit.
        limit: u64,
        /// Maximum permitted limit.
        max: u64,
    },
    /// Every candidate provider was skipped or failed.
    #[error("{detail}")]
    Failed {
        /// Final diagnostic message.
        detail: String,
    },
}

impl DocsError {
    /// Returns `true` when stale-if-error cache fallback should serve an older
    /// entry.
    #[must_use]
    pub const fn is_failed(&self) -> bool {
        matches!(self, Self::Failed { detail: _ })
    }
}

/// Computes the deterministic `unixd-cache` key for one `lookup docs` call.
///
/// # Errors
///
/// Returns [`CacheError`] if `unixd-cache` key hashing fails.
pub fn docs_cache_key(
    request: &DocsQuery,
    order: &[DocsProvider],
    paid: PaidMode,
    only: Option<DocsProvider>,
    endpoints: &DocsEndpoints,
) -> Result<Key, CacheError> {
    let provider_part = provider_cache_part(order, only);
    let paid_part = if paid == PaidMode::Allowed { "paid" } else { "no-paid" };
    let key = Key::builder("docs")
        .part("schema", CACHE_SCHEMA_VERSION.to_string())?
        .part("provider", provider_part)?
        .part("paid", paid_part)?
        .part("endpoints", endpoints.cache_fingerprint())?
        .part("topic", request.topic.as_deref().unwrap_or(""))?
        .part("version", request.version.as_deref().unwrap_or(""))?
        .part("limit", request.limit.to_string())?
        .part(
            "alexandria_tool",
            request
                .alexandria_tool
                .map_or("", AlexandriaDocTool::as_str),
        )?
        .part("query", request.query.trim())?
        .build();
    Ok(key)
}

/// Context bundled for one `lookup docs` execution.
#[derive(Clone, Debug)]
pub struct DocsRunContext<'a> {
    /// Ordered providers to walk when [`Self::only`] is `None`.
    pub order: &'a [DocsProvider],
    /// Optional single explicit provider (disables fallback).
    pub only: Option<DocsProvider>,
    /// Paid provider policy (affects `alexandria`).
    pub paid: PaidMode,
    /// Effective HTTP `User-Agent` header value.
    pub user_agent: &'a str,
    /// Optional Context7 and Firecrawl credentials.
    pub credentials: &'a DocsCredentials,
    /// Documentation endpoint base URLs.
    pub endpoints: &'a DocsEndpoints,
}

/// Runs `lookup docs` through `unixd-cache` with stale-if-error fallback.
///
/// # Errors
///
/// Returns [`DocsError`] on invalid input or when every candidate provider
/// fails.
pub async fn run_docs_search_cached(
    cache: &Cache,
    request: &DocsQuery,
    policy: CachePolicy,
    ttl: Policy,
    ctx: &DocsRunContext<'_>,
) -> Result<DocsResult, DocsError> {
    cached_request(
        CacheSpec {
            cache,
            policy,
            ttl,
            stale_note: "served stale cache entry after docs lookup failure",
        },
        docs_cache_key(request, ctx.order, ctx.paid, ctx.only, ctx.endpoints),
        DocsError::is_failed,
        || run_docs_search(request, ctx),
    )
    .await
}

/// Runs `lookup docs` directly without reading or writing the disk cache.
///
/// # Errors
///
/// Returns [`DocsError`] on empty query, invalid limit, or when every enabled
/// engine fails or returns no hits.
pub async fn run_docs_search(
    request: &DocsQuery,
    ctx: &DocsRunContext<'_>,
) -> Result<DocsResult, DocsError> {
    (!request.query.trim().is_empty())
        .then_some(())
        .ok_or(DocsError::EmptyQuery)?;
    (1..=MAX_INDEX_LIMIT)
        .contains(&request.limit)
        .then_some(())
        .ok_or(DocsError::InvalidLimit {
            limit: request.limit,
            max: MAX_INDEX_LIMIT,
        })?;

    let effective_only = resolve_effective_docs_provider(request, ctx)?;

    if let Some(provider) = effective_only {
        if ctx.paid == PaidMode::Disabled && provider.is_paid() {
            return Err(DocsError::Failed {
                detail: format!(
                    "provider `{}` requires paid access and `--no-paid` is set",
                    provider.name()
                ),
            });
        }
        let hits = run_single_docs_provider(provider, request, ctx)
            .await
            .map_err(|detail| DocsError::Failed {
                detail: format!("{}: {detail}", provider.name()),
            })?;
        return Ok(DocsResult {
            query: request.query.clone(),
            method: provider.name().to_owned(),
            results: hits,
            notes: Vec::new(),
            telemetry: None,
        });
    }

    let mut notes = Vec::new();
    let mut last_error: Option<String> = None;
    let mut empty_success: Option<DocsProvider> = None;

    for &provider in ctx.order {
        if ctx.paid == PaidMode::Disabled && provider.is_paid() {
            let reason = format!("skipped {}: `--no-paid` is set", provider.name());
            last_error = Some(reason.clone());
            notes.push(reason);
            continue;
        }
        match run_single_docs_provider(provider, request, ctx).await {
            Ok(hits) if !hits.is_empty() => {
                return Ok(DocsResult {
                    query: request.query.clone(),
                    method: provider.name().to_owned(),
                    results: hits,
                    notes,
                    telemetry: None,
                });
            }
            Ok(_) => {
                if empty_success.is_none() {
                    empty_success = Some(provider);
                }
                notes.push(format!("skipped {}: returned 0 matches", provider.name()));
            }
            Err(err) => {
                notes.push(format!("skipped {}: {err}", provider.name()));
                last_error = Some(format!("{}: {err}", provider.name()));
            }
        }
    }

    if let Some(provider) = empty_success {
        return Ok(DocsResult {
            query: request.query.clone(),
            method: provider.name().to_owned(),
            results: Vec::new(),
            notes,
            telemetry: None,
        });
    }

    Err(DocsError::Failed {
        detail: last_error.unwrap_or_else(|| "no docs providers configured".to_owned()),
    })
}

fn resolve_effective_docs_provider(
    request: &DocsQuery,
    ctx: &DocsRunContext<'_>,
) -> Result<Option<DocsProvider>, DocsError> {
    match (request.alexandria_tool, ctx.only) {
        (Some(_), Some(explicit)) if explicit != DocsProvider::Alexandria => {
            Err(DocsError::Failed {
                detail: format!(
                    "`--alexandria-tool` is only supported with `--provider alexandria` (not `{}`)",
                    explicit.name()
                ),
            })
        }
        (Some(_), None) => Ok(Some(DocsProvider::Alexandria)),
        (_, explicit) => Ok(explicit),
    }
}

async fn run_single_docs_provider(
    provider: DocsProvider,
    request: &DocsQuery,
    ctx: &DocsRunContext<'_>,
) -> Result<Vec<DocsHit>, String> {
    match provider {
        DocsProvider::Context7 => {
            context7::search_context7(
                &ctx.endpoints.context7,
                ctx.user_agent,
                ctx.credentials.context7_key.as_deref(),
                request,
            )
            .await
        }
        DocsProvider::DocsRs => {
            docs_rs::search_docs_rs(&ctx.endpoints.docs_rs, ctx.user_agent, request).await
        }
        DocsProvider::DeepWiki => {
            deepwiki::search_deepwiki(&ctx.endpoints.deepwiki_mcp, ctx.user_agent, request).await
        }
        DocsProvider::Alexandria => {
            let Some(key) = ctx
                .credentials
                .firecrawl_key
                .as_deref()
                .filter(|val| !val.trim().is_empty())
            else {
                return Err("`FIRECRAWL_API_KEY` is not set".to_owned());
            };
            alexandria::search_alexandria_docs(
                &ctx.endpoints.firecrawl,
                ctx.user_agent,
                key,
                request,
            )
            .await
        }
    }
}
