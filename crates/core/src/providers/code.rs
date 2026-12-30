//! Multi-engine public code search (`lookup code`): `grep-app` MCP, GitHub
//! REST (`GitHubAuth`), Sourcegraph SSE, GitLab v4, and paid Firecrawl
//! `/search/developer`.

mod firecrawl;
mod github;
mod gitlab;
mod grep_app;
mod sourcegraph;

use std::{fmt, str::FromStr, time::Duration};

use bok::{EnumStr, With};
use serde::{Deserialize, Serialize};
use thiserror::Error as ThisError;
use unixd::cache::{Cache, Error as CacheError, Key, Policy};

pub use self::gitlab::{parse_glab_config_yml, read_glab_config_token};
use crate::{
    cache::{
        CACHE_SCHEMA_VERSION, CachePolicy, CacheSpec, CacheStatus, CacheableResult, CallTelemetry,
        PaidMode, cached_request,
    },
    config::{
        CodeConfig, DEFAULT_CODE_LIMIT, DEFAULT_GITLAB_BASE_URL, DEFAULT_GREP_APP_MCP_URL,
        DEFAULT_SOURCEGRAPH_ENDPOINT, MAX_CODE_LIMIT,
    },
    credentials::{ProviderKey, SecretBroker, github::GitHubAuth, non_empty_env},
    providers::{CodeProvider, ParseProviderError, ProviderSpec, provider_cache_part},
};

/// Search target scope for `lookup code --kind`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize, EnumStr)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[bok(rename_all = "lowercase", copy, trim, case_insensitive, no_from_str)]
#[serde(rename_all = "lowercase")]
pub enum CodeSearchScope {
    /// Source-code file contents and matches (default).
    #[default]
    Code,
    /// Public repositories / projects.
    Repos,
    /// Issues and pull requests.
    Issues,
    /// Commit messages and diffs.
    Commits,
}

impl FromStr for CodeSearchScope {
    type Err = ParseProviderError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse_str(s).ok_or_else(|| ParseProviderError {
            command: "code --kind",
            rejected: s.trim().to_ascii_lowercase(),
            allowed: "code, repos, issues, commits",
        })
    }
}

/// Parameters for one `lookup code` search call.
#[derive(Clone, Debug, PartialEq, Eq, With)]
pub struct CodeQuery {
    /// Search pattern or query text.
    pub query: String,
    /// Target entity scope (`code`, `repos`, `issues`, `commits`).
    pub scope: CodeSearchScope,
    /// Optional language filter (for example `Rust`, `TypeScript`).
    pub language: Option<String>,
    /// Optional repository filter (`owner/repo`).
    pub repo: Option<String>,
    /// Optional organization or group filter.
    pub org: Option<String>,
    /// Optional file path filter.
    pub path: Option<String>,
    /// Interpret [`Self::query`] as a regular expression.
    pub regex: bool,
    /// Enforce case-sensitive matching.
    pub case_sensitive: bool,
    /// Match whole words only.
    pub whole_word: bool,
    /// Maximum hits to return (`1..=30`, default `10`).
    pub limit: u64,
    /// Per-provider HTTP timeout.
    pub timeout: Duration,
}

impl CodeQuery {
    /// Creates default code search parameters for `query`.
    #[must_use]
    pub fn new(query: impl Into<String>) -> Self {
        Self {
            query: query.into(),
            scope: CodeSearchScope::Code,
            language: None,
            repo: None,
            org: None,
            path: None,
            regex: false,
            case_sensitive: false,
            whole_word: false,
            limit: DEFAULT_CODE_LIMIT,
            timeout: Duration::from_secs(20),
        }
    }
}

/// One structured hit returned by `lookup code`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, With)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct CodeHit {
    /// Winning engine name (`grep-app`, `github`, `sourcegraph`, `gitlab`,
    /// `firecrawl`).
    pub provider: String,
    /// Matched scope (`code`, `repos`, `issues`, `commits`).
    pub scope: CodeSearchScope,
    /// Optional repository slug (`owner/repo`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    /// Optional file path inside the repository.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Concise display title (`repo:path`, repo slug, issue title, or commit).
    pub title: String,
    /// Canonical web URL for the hit.
    pub url: String,
    /// Matched code fragment, description, or passage snippet.
    pub snippet: String,
    /// Optional language label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    /// Optional branch, tag, or commit SHA.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ref_name: Option<String>,
    /// Optional 1-indexed starting line number.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u64>,
}

impl CodeHit {
    /// Constructs a [`CodeHit`] with required display fields and empty
    /// optional metadata.
    #[must_use]
    pub fn new(
        provider: impl Into<String>,
        scope: CodeSearchScope,
        title: impl Into<String>,
        url: impl Into<String>,
        snippet: impl Into<String>,
    ) -> Self {
        Self {
            provider: provider.into(),
            scope,
            repo: None,
            path: None,
            title: title.into(),
            url: url.into(),
            snippet: snippet.into(),
            language: None,
            ref_name: None,
            line: None,
        }
    }
}

/// Structured result of `lookup code`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct CodeResult {
    /// Original query text.
    pub query: String,
    /// Requested scope.
    pub scope: CodeSearchScope,
    /// Winning code search engine (`grep-app`, `github`, `sourcegraph`,
    /// `gitlab`, `firecrawl`).
    pub method: String,
    /// Ranked code search hits.
    pub results: Vec<CodeHit>,
    /// Diagnostic notes (skipped providers, empty-hit fallthroughs, cache
    /// stale notices).
    pub notes: Vec<String>,
    /// Per-call cache, latency, and telemetry metadata.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub telemetry: Option<CallTelemetry>,
}

impl CacheableResult for CodeResult {
    fn push_note(&mut self, note: String) {
        self.notes.push(note);
    }

    fn apply_cache_outcome(&mut self, status: CacheStatus) {
        CallTelemetry::apply_cache_outcome(&mut self.telemetry, status);
    }
}

/// Base URLs for the five code search engines (production defaults or local
/// test servers).
#[derive(Clone, Debug, PartialEq, Eq, With)]
pub struct CodeEndpoints {
    /// Official `grep.app` MCP Streamable HTTP URL.
    pub grep_app_mcp: String,
    /// GitHub REST API base URL.
    pub github_api: String,
    /// Sourcegraph instance base URL.
    pub sourcegraph: String,
    /// GitLab instance base URL.
    pub gitlab: String,
    /// Firecrawl v2 API base URL.
    pub firecrawl: String,
}

impl Default for CodeEndpoints {
    fn default() -> Self {
        Self {
            grep_app_mcp: DEFAULT_GREP_APP_MCP_URL.to_owned(),
            github_api: "https://api.github.com".to_owned(),
            sourcegraph: DEFAULT_SOURCEGRAPH_ENDPOINT.to_owned(),
            gitlab: DEFAULT_GITLAB_BASE_URL.to_owned(),
            firecrawl: lookup_firecrawl_api::BASE_URL.to_owned(),
        }
    }
}

impl CodeEndpoints {
    /// Derives runtime endpoints from `[code]` and `[github]` configuration,
    /// respecting `SRC_ENDPOINT` and `GITLAB_HOST` overrides when set.
    #[must_use]
    pub fn from_config(code: &CodeConfig, github_api_base: String) -> Self {
        let sourcegraph = non_empty_env("SRC_ENDPOINT").map_or_else(
            || code.sourcegraph_endpoint.clone(),
            |val| val.trim().trim_end_matches('/').to_owned(),
        );
        let gitlab = non_empty_env("GITLAB_HOST").map_or_else(
            || code.gitlab_base_url.clone(),
            |val| {
                let trimmed = val.trim().trim_end_matches('/');
                if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
                    trimmed.to_owned()
                } else {
                    format!("https://{trimmed}")
                }
            },
        );
        Self {
            grep_app_mcp: code.grep_app_mcp_url.clone(),
            github_api: github_api_base,
            sourcegraph,
            gitlab,
            firecrawl: lookup_firecrawl_api::BASE_URL.to_owned(),
        }
    }

    fn cache_fingerprint(&self) -> String {
        [
            self.grep_app_mcp.as_str(),
            self.github_api.as_str(),
            self.sourcegraph.as_str(),
            self.gitlab.as_str(),
            self.firecrawl.as_str(),
        ]
        .join("|")
    }
}

/// Optional tokens for Sourcegraph, GitLab, and Firecrawl developer search.
///
/// `Debug` redacts all secret values.
#[derive(Clone, Default)]
pub struct CodeCredentials {
    /// `SRC_ACCESS_TOKEN`.
    pub sourcegraph_token: Option<String>,
    /// `GITLAB_TOKEN` / `GL_TOKEN`.
    pub gitlab_token: Option<String>,
    /// `FIRECRAWL_API_KEY`.
    pub firecrawl_key: Option<String>,
}

impl fmt::Debug for CodeCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CodeCredentials")
            .field(
                "sourcegraph_token",
                &self.sourcegraph_token.as_ref().map(|_| "<redacted>"),
            )
            .field(
                "gitlab_token",
                &self.gitlab_token.as_ref().map(|_| "<redacted>"),
            )
            .field(
                "firecrawl_key",
                &self.firecrawl_key.as_ref().map(|_| "<redacted>"),
            )
            .finish()
    }
}

impl CodeCredentials {
    /// Resolves Sourcegraph, GitLab, and Firecrawl credentials lazily through
    /// `broker`, checking `GL_TOKEN` as a fallback alias for `GITLAB_TOKEN`.
    pub async fn resolve(broker: &SecretBroker, paid: PaidMode) -> Self {
        let (sg, gl_primary, fc) = tokio::join!(
            broker.resolve_key(ProviderKey::Sourcegraph),
            broker.resolve_key(ProviderKey::GitLab),
            async {
                if paid == PaidMode::Allowed {
                    broker.resolve_key(ProviderKey::Firecrawl).await
                } else {
                    None
                }
            },
        );
        let gitlab_token = gl_primary
            .or_else(|| {
                broker
                    .reads_process_env()
                    .then(|| non_empty_env("GL_TOKEN"))
                    .flatten()
            })
            .or_else(|| {
                broker
                    .reads_process_env()
                    .then(|| read_glab_config_token(None, DEFAULT_GITLAB_BASE_URL))
                    .flatten()
            });
        Self {
            sourcegraph_token: sg,
            gitlab_token,
            firecrawl_key: fc,
        }
    }
}

/// Structured error returned by `lookup code`.
#[derive(Debug, ThisError)]
pub enum CodeError {
    /// Empty or whitespace-only search query.
    #[error("code search query must not be empty")]
    EmptyQuery,
    /// Limit outside `1..=30`.
    #[error("code search limit {limit} must be between 1 and {max}")]
    InvalidLimit {
        /// Requested limit.
        limit: u64,
        /// Maximum permitted limit.
        max: u64,
    },
    /// Every candidate engine was skipped or failed.
    #[error("{detail}")]
    Failed {
        /// Final diagnostic message.
        detail: String,
    },
}

impl CodeError {
    /// Returns `true` when stale-if-error cache fallback should serve an older
    /// entry.
    #[must_use]
    pub const fn is_failed(&self) -> bool {
        matches!(self, Self::Failed { detail: _ })
    }
}

/// Computes the deterministic `unixd-cache` key for one `lookup code` call.
///
/// # Errors
///
/// Returns [`CacheError`] if `unixd-cache` key hashing fails.
pub fn code_cache_key(
    request: &CodeQuery,
    order: &[CodeProvider],
    paid: PaidMode,
    only: Option<CodeProvider>,
    endpoints: &CodeEndpoints,
) -> Result<Key, CacheError> {
    let provider_part = provider_cache_part(order, only);
    let paid_part = if paid == PaidMode::Allowed { "paid" } else { "no-paid" };
    let flags = format!(
        "r={}:c={}:w={}",
        u8::from(request.regex),
        u8::from(request.case_sensitive),
        u8::from(request.whole_word)
    );
    let limit = request.limit.to_string();
    let key = Key::builder("code")
        .part("schema", CACHE_SCHEMA_VERSION.to_string())?
        .part("scope", request.scope.as_str())?
        .part("provider", provider_part)?
        .part("paid", paid_part)?
        .part("endpoints", endpoints.cache_fingerprint())?
        .part("limit", limit)?
        .part("flags", flags)?
        .part("language", request.language.as_deref().unwrap_or(""))?
        .part("repo", request.repo.as_deref().unwrap_or(""))?
        .part("org", request.org.as_deref().unwrap_or(""))?
        .part("path", request.path.as_deref().unwrap_or(""))?
        .part("query", request.query.trim())?
        .build();
    Ok(key)
}

/// Context bundled for one `lookup code` execution to keep signatures compact.
#[derive(Clone, Debug)]
pub struct CodeRunContext<'a> {
    /// Ordered providers to walk when [`Self::only`] is `None`.
    pub order: &'a [CodeProvider],
    /// Optional single explicit provider (disables fallback).
    pub only: Option<CodeProvider>,
    /// Paid provider policy.
    pub paid: PaidMode,
    /// Host-scoped GitHub authenticator.
    pub github_auth: &'a GitHubAuth,
    /// Optional explicit Sourcegraph, GitLab, and Firecrawl credentials.
    pub credentials: &'a CodeCredentials,
    /// Optional [`SecretBroker`] consulted lazily only when an engine needing
    /// its token is actually reached.
    pub secret_broker: Option<&'a SecretBroker>,
    /// Engine endpoint base URLs.
    pub endpoints: &'a CodeEndpoints,
}

/// Runs `lookup code` through `unixd-cache` with stale-if-error fallback.
///
/// # Errors
///
/// Returns [`CodeError`] on invalid input or when every candidate engine fails.
pub async fn run_code_search_cached(
    cache: &Cache,
    request: &CodeQuery,
    policy: CachePolicy,
    ttl: Policy,
    ctx: &CodeRunContext<'_>,
) -> Result<CodeResult, CodeError> {
    cached_request(
        CacheSpec {
            cache,
            policy,
            ttl,
            stale_note: "served stale cache entry after code search failure",
        },
        code_cache_key(request, ctx.order, ctx.paid, ctx.only, ctx.endpoints),
        CodeError::is_failed,
        || run_code_search(request, ctx),
    )
    .await
}

/// Runs `lookup code` directly without reading or writing the disk cache.
///
/// # Errors
///
/// Returns [`CodeError`] on empty query, invalid limit, or when every enabled
/// engine fails or returns no hits.
pub async fn run_code_search(
    request: &CodeQuery,
    ctx: &CodeRunContext<'_>,
) -> Result<CodeResult, CodeError> {
    (!request.query.trim().is_empty())
        .then_some(())
        .ok_or(CodeError::EmptyQuery)?;
    (1..=MAX_CODE_LIMIT)
        .contains(&request.limit)
        .then_some(())
        .ok_or(CodeError::InvalidLimit {
            limit: request.limit,
            max: MAX_CODE_LIMIT,
        })?;

    if let Some(provider) = ctx.only {
        if ctx.paid == PaidMode::Disabled && provider.is_paid() {
            return Err(CodeError::Failed {
                detail: format!(
                    "provider `{}` requires paid access and `--no-paid` is set",
                    provider.name()
                ),
            });
        }
        let hits = run_single_engine(provider, request, ctx)
            .await
            .map_err(|detail| CodeError::Failed {
                detail: format!("{}: {detail}", provider.name()),
            })?;
        return Ok(CodeResult {
            query: request.query.clone(),
            scope: request.scope,
            method: provider.name().to_owned(),
            results: hits,
            notes: Vec::new(),
            telemetry: None,
        });
    }

    let mut notes = Vec::new();
    let mut last_error: Option<String> = None;
    let mut empty_success: Option<CodeProvider> = None;

    for &provider in ctx.order {
        if ctx.paid == PaidMode::Disabled && provider.is_paid() {
            let reason = format!("skipped {}: `--no-paid` is set", provider.name());
            last_error = Some(reason.clone());
            notes.push(reason);
            continue;
        }
        match run_single_engine(provider, request, ctx).await {
            Ok(hits) if !hits.is_empty() => {
                return Ok(CodeResult {
                    query: request.query.clone(),
                    scope: request.scope,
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
                let err_msg = format!("{}: {err}", provider.name());
                notes.push(format!("skipped {}: {err}", provider.name()));
                last_error = Some(err_msg);
            }
        }
    }

    if let Some(provider) = empty_success {
        return Ok(CodeResult {
            query: request.query.clone(),
            scope: request.scope,
            method: provider.name().to_owned(),
            results: Vec::new(),
            notes,
            telemetry: None,
        });
    }

    Err(CodeError::Failed {
        detail: last_error.unwrap_or_else(|| "no code search providers configured".to_owned()),
    })
}

async fn run_single_engine(
    provider: CodeProvider,
    request: &CodeQuery,
    ctx: &CodeRunContext<'_>,
) -> Result<Vec<CodeHit>, String> {
    match provider {
        CodeProvider::GrepApp => {
            grep_app::search_grep_app(&ctx.endpoints.grep_app_mcp, request).await
        }
        CodeProvider::GitHub => {
            github::search_github(&ctx.endpoints.github_api, ctx.github_auth, request).await
        }
        CodeProvider::Sourcegraph => {
            let resolved = match ctx.credentials.sourcegraph_token.as_deref() {
                Some(tok) => Some(tok.to_owned()),
                None => match ctx.secret_broker {
                    Some(broker) => broker.resolve_key(ProviderKey::Sourcegraph).await,
                    None => None,
                },
            };
            sourcegraph::search_sourcegraph(
                &ctx.endpoints.sourcegraph,
                resolved.as_deref(),
                request,
            )
            .await
        }
        CodeProvider::GitLab => {
            let resolved = match ctx.credentials.gitlab_token.as_deref() {
                Some(tok) => Some(tok.to_owned()),
                None => match ctx.secret_broker {
                    Some(broker) => broker
                        .resolve_key(ProviderKey::GitLab)
                        .await
                        .or_else(|| {
                            broker
                                .reads_process_env()
                                .then(|| non_empty_env("GL_TOKEN"))
                                .flatten()
                        })
                        .or_else(|| {
                            broker
                                .reads_process_env()
                                .then(|| read_glab_config_token(None, &ctx.endpoints.gitlab))
                                .flatten()
                        }),
                    None => None,
                },
            };
            gitlab::search_gitlab(&ctx.endpoints.gitlab, resolved.as_deref(), request).await
        }
        CodeProvider::Firecrawl => {
            let resolved = match ctx
                .credentials
                .firecrawl_key
                .as_deref()
                .filter(|val| !val.trim().is_empty())
            {
                Some(tok) => Some(tok.to_owned()),
                None => match ctx.secret_broker {
                    Some(broker) if ctx.paid == PaidMode::Allowed => {
                        broker.resolve_key(ProviderKey::Firecrawl).await
                    }
                    Some(_) | None => None,
                },
            };
            let Some(key) = resolved.as_deref().filter(|val| !val.trim().is_empty()) else {
                return Err("`FIRECRAWL_API_KEY` is not set".to_owned());
            };
            firecrawl::search_firecrawl_developer(&ctx.endpoints.firecrawl, key, request).await
        }
    }
}
