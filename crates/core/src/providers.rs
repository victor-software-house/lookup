//! Provider identifiers, option enums, and ordered fallback walking for
//! `lookup fetch`, `lookup search`, and `lookup answer` (`LKP-009`).

pub mod answer;
pub mod code;
pub mod decisions;
pub mod docs;
mod duckduckgo;
pub mod exa_search;
pub mod firecrawl_search;
mod parallel_search;
pub mod perplexity_search;
pub mod pkg;
pub mod research;
pub mod search;

use std::error::Error;
use std::str::FromStr;
use std::{env, fmt};

use bok::EnumStr;
use serde::{Deserialize, Serialize};

use crate::cache::PaidMode;

/// Paid providers supported by `lookup fetch` after free steps 0 to 7.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, EnumStr)]
#[bok(rename_all = "lowercase", copy, trim, case_insensitive, no_from_str)]
#[serde(rename_all = "lowercase")]
pub enum PaidFetchProvider {
    /// Exa `/contents`.
    Exa,
    /// Perplexity Context API (`POST /v1/context`).
    Perplexity,
    /// Optional Firecrawl `/v2/scrape`.
    Firecrawl,
    /// Optional Parallel Extract (`POST /v1/extract`).
    Parallel,
}

impl PaidFetchProvider {
    /// Environment variable carrying this provider's API key.
    #[must_use]
    pub const fn env_var(self) -> &'static str {
        match self {
            Self::Exa => "EXA_API_KEY",
            Self::Perplexity => "PERPLEXITY_API_KEY",
            Self::Firecrawl => "FIRECRAWL_API_KEY",
            Self::Parallel => "PARALLEL_API_KEY",
        }
    }
}

impl FromStr for PaidFetchProvider {
    type Err = ParseProviderError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse_str(s).ok_or_else(|| ParseProviderError {
            command: "fetch",
            rejected: s.trim().to_ascii_lowercase(),
            allowed: "exa, perplexity, firecrawl, parallel",
        })
    }
}

/// Providers supported by `lookup search`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, EnumStr)]
#[bok(rename_all = "lowercase", copy, trim, case_insensitive, no_from_str)]
#[serde(rename_all = "lowercase")]
pub enum SearchProvider {
    /// Exa `/search`.
    Exa,
    /// Perplexity `/search`.
    Perplexity,
    /// Optional Parallel Search (`POST /v1/search`).
    Parallel,
    /// Firecrawl v2 search, Alexandria tool discovery, and gov/paper verticals.
    Firecrawl,
    /// `DuckDuckGo` HTML fallback (free, no key).
    DuckDuckGo,
}

impl SearchProvider {
    /// Environment variable carrying this provider's API key, or `None` for
    /// keyless providers.
    #[must_use]
    pub const fn env_var(self) -> Option<&'static str> {
        match self {
            Self::Exa => Some("EXA_API_KEY"),
            Self::Perplexity => Some("PERPLEXITY_API_KEY"),
            Self::Parallel => Some("PARALLEL_API_KEY"),
            Self::Firecrawl => Some("FIRECRAWL_API_KEY"),
            Self::DuckDuckGo => None,
        }
    }
}

impl FromStr for SearchProvider {
    type Err = ParseProviderError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse_str(s).ok_or_else(|| ParseProviderError {
            command: "search",
            rejected: s.trim().to_ascii_lowercase(),
            allowed: "exa, perplexity, parallel, firecrawl, duckduckgo",
        })
    }
}

/// Providers supported by `lookup answer`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, EnumStr)]
#[bok(rename_all = "lowercase", copy, trim, case_insensitive, no_from_str)]
#[serde(rename_all = "lowercase")]
pub enum AnswerProvider {
    /// Perplexity Agent API (`POST /v1/agent`).
    Perplexity,
    /// Exa `/answer`.
    Exa,
}

impl AnswerProvider {
    /// Environment variable carrying this provider's API key.
    #[must_use]
    pub const fn env_var(self) -> &'static str {
        match self {
            Self::Perplexity => "PERPLEXITY_API_KEY",
            Self::Exa => "EXA_API_KEY",
        }
    }
}

impl FromStr for AnswerProvider {
    type Err = ParseProviderError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse_str(s).ok_or_else(|| ParseProviderError {
            command: "answer",
            rejected: s.trim().to_ascii_lowercase(),
            allowed: "perplexity, exa",
        })
    }
}

/// Providers supported by `lookup decide`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, EnumStr)]
#[bok(rename_all = "lowercase", copy, trim, case_insensitive, no_from_str)]
#[serde(rename_all = "lowercase")]
pub enum DecideProvider {
    /// `TypeSafe` System One (`POST /v1/systemone`).
    Typesafe,
    /// Perplexity Decisions (`POST /v1/decisions`).
    Perplexity,
    /// Parallel Grounded Decisions (`POST /v1/decisions`).
    Parallel,
}

impl DecideProvider {
    /// Environment variable carrying this provider's API key.
    #[must_use]
    pub const fn env_var(self) -> &'static str {
        match self {
            Self::Typesafe => "TYPESAFE_API_KEY",
            Self::Perplexity => "PERPLEXITY_API_KEY",
            Self::Parallel => "PARALLEL_API_KEY",
        }
    }
}

impl FromStr for DecideProvider {
    type Err = ParseProviderError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse_str(s).ok_or_else(|| ParseProviderError {
            command: "decide",
            rejected: s.trim().to_ascii_lowercase(),
            allowed: "typesafe, perplexity, parallel",
        })
    }
}

/// Providers supported by `lookup code`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, EnumStr)]
#[bok(copy, trim, case_insensitive, no_from_str)]
pub enum CodeProvider {
    /// Official `grep.app` MCP Streamable HTTP server (`https://mcp.grep.app`).
    #[bok(rename = "grep-app")]
    #[serde(rename = "grep-app")]
    GrepApp,
    /// GitHub REST search API (`/search/code`, `/search/repositories`,
    /// `/search/issues`, `/search/commits`).
    #[bok(rename = "github")]
    #[serde(rename = "github")]
    GitHub,
    /// Sourcegraph streaming search API (`/.api/search/stream`).
    #[bok(rename = "sourcegraph")]
    #[serde(rename = "sourcegraph")]
    Sourcegraph,
    /// GitLab v4 search API (`/api/v4/search`).
    #[bok(rename = "gitlab")]
    #[serde(rename = "gitlab")]
    GitLab,
    /// Paid Firecrawl semantic developer index (`POST /search/developer`).
    #[bok(rename = "firecrawl")]
    #[serde(rename = "firecrawl")]
    Firecrawl,
}

impl CodeProvider {
    /// Environment variable carrying this provider's required paid API key,
    /// or `None` when free or resolved through host-scoped auth.
    #[must_use]
    pub const fn env_var(self) -> Option<&'static str> {
        match self {
            Self::GrepApp | Self::GitHub | Self::Sourcegraph | Self::GitLab => None,
            Self::Firecrawl => Some("FIRECRAWL_API_KEY"),
        }
    }
}

impl FromStr for CodeProvider {
    type Err = ParseProviderError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse_str(s).ok_or_else(|| ParseProviderError {
            command: "code",
            rejected: s.trim().to_ascii_lowercase(),
            allowed: "grep-app, github, sourcegraph, gitlab, firecrawl",
        })
    }
}

/// Providers supported by `lookup pkg`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, EnumStr)]
#[bok(copy, trim, case_insensitive, no_from_str)]
pub enum PkgProvider {
    /// `crates.io` Rust package registry (`GET /api/v1/crates`).
    #[bok(rename = "crates-io")]
    #[serde(rename = "crates-io")]
    CratesIo,
    /// `npm` JavaScript/TypeScript registry (`GET /-/v1/search`).
    #[bok(rename = "npm")]
    #[serde(rename = "npm")]
    Npm,
    /// `pkg.go.dev` Go module search (`GET /search`).
    #[bok(rename = "pkg-go-dev")]
    #[serde(rename = "pkg-go-dev")]
    PkgGoDev,
    /// Google Open Source Insights (`deps.dev` v3 API).
    #[bok(rename = "deps-dev")]
    #[serde(rename = "deps-dev")]
    DepsDev,
    /// Open Source Vulnerabilities (`OSV.dev` v1 API).
    #[bok(rename = "osv")]
    #[serde(rename = "osv")]
    Osv,
}

impl PkgProvider {
    /// Environment variable carrying a required paid API key (`None` — all
    /// package/security indexes are free and keyless).
    #[must_use]
    pub const fn env_var(self) -> Option<&'static str> {
        let _ = self;
        None
    }
}

impl FromStr for PkgProvider {
    type Err = ParseProviderError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse_str(s).ok_or_else(|| ParseProviderError {
            command: "pkg",
            rejected: s.trim().to_ascii_lowercase(),
            allowed: "crates-io, npm, pkg-go-dev, deps-dev, osv",
        })
    }
}

/// Providers supported by `lookup docs`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, EnumStr)]
#[bok(copy, trim, case_insensitive, no_from_str)]
pub enum DocsProvider {
    /// Context7 versioned library docs API (optional `CONTEXT7_API_KEY`,
    /// keyless fallback when unset).
    #[bok(rename = "context7")]
    #[serde(rename = "context7")]
    Context7,
    /// `docs.rs` machine-readable rustdoc JSON (`.json.zst` via `ruzstd`).
    #[bok(rename = "docs-rs")]
    #[serde(rename = "docs-rs")]
    DocsRs,
    /// Official `DeepWiki` MCP Streamable HTTP server for public GitHub repos.
    #[bok(rename = "deepwiki")]
    #[serde(rename = "deepwiki")]
    DeepWiki,
    /// Paid Firecrawl Alexandria developer documentation search.
    #[bok(rename = "alexandria")]
    #[serde(rename = "alexandria")]
    Alexandria,
}

impl DocsProvider {
    /// Environment variable carrying a required paid API key, or `None` when
    /// free/keyless (`context7` uses `CONTEXT7_API_KEY` optionally).
    #[must_use]
    pub const fn env_var(self) -> Option<&'static str> {
        match self {
            Self::Context7 | Self::DocsRs | Self::DeepWiki => None,
            Self::Alexandria => Some("FIRECRAWL_API_KEY"),
        }
    }
}

impl FromStr for DocsProvider {
    type Err = ParseProviderError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse_str(s).ok_or_else(|| ParseProviderError {
            command: "docs",
            rejected: s.trim().to_ascii_lowercase(),
            allowed: "context7, docs-rs, deepwiki, alexandria",
        })
    }
}

/// Error returned when `--provider` names a provider a command does not
/// support.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParseProviderError {
    /// Command that rejected the provider name.
    pub command: &'static str,
    /// Rejected provider name.
    pub rejected: String,
    /// Comma-separated list of supported names.
    pub allowed: &'static str,
}

impl fmt::Display for ParseProviderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "unknown {command} provider `{rejected}` (expected one of: {allowed})",
            command = self.command,
            rejected = self.rejected,
            allowed = self.allowed,
        )
    }
}

impl Error for ParseProviderError {}

/// Shared metadata implemented by every command's provider enum so one ordered
/// walk serves `fetch`, `search`, and `answer`.
pub trait ProviderSpec: Copy + Eq + fmt::Display {
    /// Canonical lowercase provider name.
    fn name(self) -> &'static str;

    /// Environment variable required for this provider, or `None` when free
    /// and keyless.
    fn env_var(self) -> Option<&'static str>;

    /// Whether this provider is paid (`--no-paid` skips it).
    fn is_paid(self) -> bool {
        self.env_var().is_some()
    }
}

impl ProviderSpec for PaidFetchProvider {
    fn name(self) -> &'static str {
        self.as_str()
    }

    fn env_var(self) -> Option<&'static str> {
        Some(self.env_var())
    }
}

impl ProviderSpec for SearchProvider {
    fn name(self) -> &'static str {
        self.as_str()
    }

    fn env_var(self) -> Option<&'static str> {
        self.env_var()
    }
}

impl ProviderSpec for AnswerProvider {
    fn name(self) -> &'static str {
        self.as_str()
    }

    fn env_var(self) -> Option<&'static str> {
        Some(self.env_var())
    }
}

impl ProviderSpec for DecideProvider {
    fn name(self) -> &'static str {
        self.as_str()
    }

    fn env_var(self) -> Option<&'static str> {
        Some(self.env_var())
    }
}

impl ProviderSpec for CodeProvider {
    fn name(self) -> &'static str {
        self.as_str()
    }

    fn env_var(self) -> Option<&'static str> {
        self.env_var()
    }
}

impl ProviderSpec for PkgProvider {
    fn name(self) -> &'static str {
        self.as_str()
    }

    fn env_var(self) -> Option<&'static str> {
        self.env_var()
    }
}

impl ProviderSpec for DocsProvider {
    fn name(self) -> &'static str {
        self.as_str()
    }

    fn env_var(self) -> Option<&'static str> {
        self.env_var()
    }
}

/// Result of a successful provider walk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WalkSuccess<P, T> {
    /// Provider that answered the request.
    pub provider: P,
    /// Provider output payload.
    pub output: T,
    /// Notes explaining each provider skipped before `provider` succeeded.
    pub notes: Vec<String>,
}

/// Error returned when every candidate provider was skipped or failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WalkError {
    /// Final error message naming the failing or skipped provider.
    pub message: String,
    /// Notes explaining every provider skipped before failure.
    pub notes: Vec<String>,
}

impl fmt::Display for WalkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl Error for WalkError {}

/// Checks whether environment variable `name` is set and non-empty.
#[must_use]
pub fn env_key_present(name: &str) -> bool {
    env::var_os(name).is_some_and(|val| !val.is_empty())
}

/// Encodes either an explicit `--provider` selection or the configured
/// fallback order into a deterministic cache-key component.
pub(crate) fn provider_cache_part<P: ProviderSpec>(order: &[P], only: Option<P>) -> String {
    only.map_or_else(
        || {
            let names: Vec<&str> = order.iter().copied().map(ProviderSpec::name).collect();
            format!("order:{}", names.join(","))
        },
        |provider| provider.name().to_owned(),
    )
}

/// Walks `order` (or runs `only` alone with no fallback) asynchronously,
/// skipping providers disallowed by `paid` or missing their required API key
/// and recording every skip reason in `notes`.
///
/// # Errors
///
/// Returns [`WalkError`] when no provider succeeds, reporting the last failure
/// or the reason the selected provider could not run.
pub async fn walk_providers<P, T, E, K, F, Fut>(
    order: &[P],
    only: Option<P>,
    paid: PaidMode,
    key_present: K,
    mut run: F,
) -> Result<WalkSuccess<P, T>, WalkError>
where
    P: ProviderSpec + Send + Sync,
    E: fmt::Display,
    K: Fn(&'static str) -> bool + Send,
    F: FnMut(P) -> Fut + Send,
    Fut: Future<Output = Result<T, E>> + Send,
{
    let no_paid = paid == PaidMode::Disabled;
    if let Some(provider) = only {
        if no_paid && provider.is_paid() {
            let reason = format!(
                "provider `{}` requires paid access and `--no-paid` is set",
                provider.name()
            );
            return Err(WalkError {
                message: reason,
                notes: Vec::new(),
            });
        }
        if let Some(var) = provider.env_var()
            && !key_present(var)
        {
            let reason = format!("provider `{}` requires `{var}` to be set", provider.name());
            return Err(WalkError {
                message: reason,
                notes: Vec::new(),
            });
        }
        return match run(provider).await {
            Ok(output) => Ok(WalkSuccess {
                provider,
                output,
                notes: Vec::new(),
            }),
            Err(err) => Err(WalkError {
                message: format!("{}: {err}", provider.name()),
                notes: Vec::new(),
            }),
        };
    }

    let mut notes = Vec::new();
    let mut last_error: Option<String> = None;

    for &provider in order {
        if no_paid && provider.is_paid() {
            let reason = format!("skipped {}: `--no-paid` is set", provider.name());
            last_error = Some(reason.clone());
            notes.push(reason);
            continue;
        }
        if let Some(var) = provider.env_var()
            && !key_present(var)
        {
            let reason = format!("skipped {}: `{var}` is not set", provider.name());
            last_error = Some(reason.clone());
            notes.push(reason);
            continue;
        }
        match run(provider).await {
            Ok(output) => {
                return Ok(WalkSuccess {
                    provider,
                    output,
                    notes,
                });
            }
            Err(err) => {
                let err_msg = format!("{}: {err}", provider.name());
                notes.push(format!("skipped {}: {err}", provider.name()));
                last_error = Some(err_msg);
            }
        }
    }

    Err(WalkError {
        message: last_error.unwrap_or_else(|| "no providers configured".to_owned()),
        notes,
    })
}
