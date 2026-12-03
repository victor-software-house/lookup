//! Web search across Exa (`lite`/`auto`/`deep`), Perplexity (`fast`/`web`),
//! and `DuckDuckGo` HTML fallback (`LKP-005`).
//!
//! Default provider order is `exa` (`lite` mode, `$4 / 1k`), then `perplexity`
//! (`fast`, `$1 / 1k`), then `duckduckgo` (free HTML scrape, last resort).
//! Flags a chosen provider cannot honour return an explicit error instead of
//! being silently dropped.

use std::collections::BTreeMap;
use std::time::Duration;
use std::{error, fmt};

use jiff::civil::Date as CivilDate;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use tokio::task;
use unixd::cache::{Cache, Error as CacheError, Key, Lookup, Policy};

use super::duckduckgo::search_duckduckgo;
pub use super::duckduckgo::{DUCKDUCKGO_URL, parse_duckduckgo_html};
use super::exa_search::{search_exa, validate_decisions};
use super::perplexity_search::search_perplexity;
use crate::cache::{CACHE_SCHEMA_VERSION, CachePolicy, PaidMode};
use crate::config::{ExaSearchMode, PerplexitySearchType, SearchProvider, walk_providers};
use crate::http::build_fetch_client;
use crate::paid_fetch::{PaidKeys, build_paid_client};

/// Freshness horizon for `lookup search` responses (1 hour).
pub const SEARCH_FRESH: Duration = Duration::from_hours(1);

/// Stale-if-error horizon for `lookup search` responses (1 day).
pub const SEARCH_STALE: Duration = Duration::from_hours(24);

/// Base URLs for search providers (production defaults or local test servers).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchEndpoints {
    /// Base URL for Exa `/search`.
    pub exa: String,
    /// Base URL for Perplexity `/search`.
    pub perplexity: String,
    /// Endpoint URL for `DuckDuckGo` HTML search.
    pub duckduckgo: String,
}

impl Default for SearchEndpoints {
    fn default() -> Self {
        Self {
            exa: exa_api::BASE_URL.to_owned(),
            perplexity: perplexity_api::BASE_URL.to_owned(),
            duckduckgo: DUCKDUCKGO_URL.to_owned(),
        }
    }
}

/// Parameters for one `lookup search` call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchQuery {
    /// Query text.
    pub query: String,
    /// Maximum number of results (1 to 20).
    pub limit: u64,
    /// Restrict results to these domains.
    pub include_domains: Vec<String>,
    /// Exclude results from these domains.
    pub exclude_domains: Vec<String>,
    /// Inclusive lower bound on publication date (`YYYY-MM-DD`).
    pub since: Option<String>,
    /// Exa search type (`lite`, `auto`, `deep`).
    pub exa_mode: ExaSearchMode,
    /// Explicit `--type` CLI override when set by the caller (rejected on
    /// non-Exa providers).
    pub explicit_exa_type: Option<ExaSearchMode>,
    /// Perplexity search type (`fast`, `web`).
    pub perplexity_type: PerplexitySearchType,
    /// Optional Exa Decisions yes/no questions (`QUESTION` or `NAME=QUESTION`).
    pub decisions: Vec<String>,
    /// Request timeout.
    pub timeout: Duration,
}

/// One search result hit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchHit {
    /// Page title.
    pub title: String,
    /// Result URL.
    pub url: String,
    /// Query-relevant snippet or highlight.
    pub snippet: String,
    /// Optional publication date string.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub published_date: Option<String>,
}

/// Structured result of `lookup search`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchResult {
    /// Query string submitted.
    pub query: String,
    /// Provider and mode that produced the results.
    pub method: String,
    /// Ranked hits.
    pub results: Vec<SearchHit>,
    /// Exa Decisions answers keyed by question name, when `--decision` was set.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub decisions: BTreeMap<String, String>,
    /// Diagnostic notes (skipped providers, Exa warnings and notices).
    pub notes: Vec<String>,
}

/// Why `lookup search` failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SearchError {
    /// A requested flag is not supported by the chosen provider or is invalid.
    UnsupportedFlag(String),
    /// Every candidate provider was skipped or failed.
    Failed(String),
}

impl fmt::Display for SearchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedFlag(msg) | Self::Failed(msg) => f.write_str(msg),
        }
    }
}

impl error::Error for SearchError {}

/// Builds the deterministic `unixd-cache` key for a `search` call.
///
/// Never includes API keys or output formats.
///
/// # Errors
///
/// Returns [`CacheError`] only if a duplicate part name were ever added.
pub fn search_cache_key(
    request: &SearchQuery,
    order: &[SearchProvider],
    paid: PaidMode,
    only: Option<SearchProvider>,
) -> Result<Key, CacheError> {
    let provider_part = match only {
        Some(provider) => provider.as_str().to_owned(),
        None => {
            let names: Vec<&str> = order.iter().copied().map(SearchProvider::as_str).collect();
            format!("order:{}", names.join(","))
        }
    };
    let paid_part = match paid {
        PaidMode::Allowed => "default",
        PaidMode::Disabled => "free",
    };
    Ok(Key::builder("search")
        .part("schema", CACHE_SCHEMA_VERSION.to_string())?
        .part("query", request.query.trim())?
        .part("limit", request.limit.to_string())?
        .part("include", request.include_domains.join(","))?
        .part("exclude", request.exclude_domains.join(","))?
        .part("since", request.since.as_deref().unwrap_or(""))?
        .part("exa_mode", request.exa_mode.as_str())?
        .part("pplx_type", request.perplexity_type.as_str())?
        .part("decisions", request.decisions.join("\u{1f}"))?
        .part("paid", paid_part)?
        .part("only", provider_part)?
        .build())
}

/// Runs `lookup search` walking `order` (or `only` alone) with `unixd-cache`
/// support (1-hour fresh, 1-day stale).
///
/// # Errors
///
/// Returns [`SearchError`] if flags are invalid for the selected provider or
/// every provider fails.
#[expect(
    clippy::too_many_arguments,
    reason = "explicit inputs keep keys, endpoints, cache, and provider order injectable for tests"
)]
pub async fn search_cached(
    cache: &Cache,
    request: &SearchQuery,
    order: &[SearchProvider],
    only: Option<SearchProvider>,
    paid: PaidMode,
    policy: CachePolicy,
    keys: &PaidKeys,
    endpoints: &SearchEndpoints,
) -> Result<SearchResult, SearchError> {
    if policy == CachePolicy::Bypass {
        return run_search(request, order, only, paid, keys, endpoints).await;
    }

    let Ok(key) = search_cache_key(request, order, paid, only) else {
        return run_search(request, order, only, paid, keys, endpoints).await;
    };

    if policy == CachePolicy::Normal {
        let lookup_cache = cache.clone();
        let lookup_key = key.clone();
        if let Ok(Ok(Lookup::Fresh(cached))) =
            task::spawn_blocking(move || lookup_cache.lookup::<SearchResult>(&lookup_key)).await
        {
            return Ok(cached.value);
        }
    }

    let lock_cache = cache.clone();
    let lock_key = key.clone();
    let Ok(Ok(lock)) = task::spawn_blocking(move || lock_cache.lock(&lock_key)).await else {
        return run_search(request, order, only, paid, keys, endpoints).await;
    };

    let Ok((lock, under_lock)) = task::spawn_blocking(move || {
        let state = lock.lookup::<SearchResult>();
        (lock, state)
    })
    .await
    else {
        return run_search(request, order, only, paid, keys, endpoints).await;
    };

    let stale_candidate = match under_lock {
        Ok(Lookup::Fresh(cached)) if policy == CachePolicy::Normal => return Ok(cached.value),
        Ok(Lookup::Fresh(cached) | Lookup::Stale(cached)) => Some(cached.value),
        Ok(Lookup::Miss) | Err(_) => None,
    };

    match run_search(request, order, only, paid, keys, endpoints).await {
        Ok(result) => {
            let to_store = result.clone();
            let _ = task::spawn_blocking(move || {
                let _ = lock.store(&to_store, Policy::new(SEARCH_FRESH, SEARCH_STALE));
            })
            .await;
            Ok(result)
        }
        Err(error @ SearchError::UnsupportedFlag(_)) => Err(error),
        Err(error @ SearchError::Failed(_)) => {
            if let Some(mut stale) = stale_candidate {
                stale
                    .notes
                    .push("served stale cache entry after search failure".to_owned());
                return Ok(stale);
            }
            Err(error)
        }
    }
}

/// Runs `lookup search` directly without cache lookup.
///
/// # Errors
///
/// Returns [`SearchError`] if flags are unsupported for the chosen provider or
/// every provider fails.
pub async fn run_search(
    request: &SearchQuery,
    order: &[SearchProvider],
    only: Option<SearchProvider>,
    paid: PaidMode,
    keys: &PaidKeys,
    endpoints: &SearchEndpoints,
) -> Result<SearchResult, SearchError> {
    if request.query.trim().is_empty() {
        return Err(SearchError::UnsupportedFlag(
            "search query must not be empty".to_owned(),
        ));
    }
    let since_date = match request.since.as_deref() {
        Some(raw) => Some(raw.parse::<CivilDate>().map_err(|err| {
            SearchError::UnsupportedFlag(format!(
                "invalid `--since` date `{raw}` (expected YYYY-MM-DD): {err}"
            ))
        })?),
        None => None,
    };
    if let Some(chosen) = only {
        validate_provider_flags(chosen, request)?;
    }

    let paid_client = build_paid_client(request.timeout)
        .map_err(|err| SearchError::Failed(format!("HTTP client init failed: {err}")))?;
    let free_client = build_fetch_client()
        .map_err(|err| SearchError::Failed(format!("HTTP client init failed: {err}")))?;

    let walk = walk_providers(
        order,
        only,
        paid,
        |var| has_key(keys, var),
        |provider| {
            call_search_provider(
                &paid_client,
                &free_client,
                provider,
                request,
                since_date,
                keys,
                endpoints,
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
            let detail = if walk_err.notes.is_empty() {
                walk_err.message
            } else {
                walk_err.notes.join("; ")
            };
            Err(SearchError::Failed(detail))
        }
    }
}

fn has_key(keys: &PaidKeys, var: &str) -> bool {
    match var {
        "EXA_API_KEY" => keys.exa.as_deref().is_some_and(|v| !v.is_empty()),
        "PERPLEXITY_API_KEY" => keys.perplexity.as_deref().is_some_and(|v| !v.is_empty()),
        _ => false,
    }
}

pub(crate) fn validate_provider_flags(
    provider: SearchProvider,
    request: &SearchQuery,
) -> Result<(), SearchError> {
    match provider {
        SearchProvider::Exa => {
            validate_decisions(&request.decisions).map_err(SearchError::UnsupportedFlag)
        }
        SearchProvider::Perplexity => {
            if request.explicit_exa_type.is_some() {
                return Err(SearchError::UnsupportedFlag(
                    "provider `perplexity` does not support `--type`".to_owned(),
                ));
            }
            if !request.decisions.is_empty() {
                return Err(SearchError::UnsupportedFlag(
                    "provider `perplexity` does not support `--decision`".to_owned(),
                ));
            }
            Ok(())
        }
        SearchProvider::DuckDuckGo => {
            if request.explicit_exa_type.is_some() {
                return Err(SearchError::UnsupportedFlag(
                    "provider `duckduckgo` does not support `--type`".to_owned(),
                ));
            }
            if !request.include_domains.is_empty() {
                return Err(SearchError::UnsupportedFlag(
                    "provider `duckduckgo` does not support `--include-domain`".to_owned(),
                ));
            }
            if !request.exclude_domains.is_empty() {
                return Err(SearchError::UnsupportedFlag(
                    "provider `duckduckgo` does not support `--exclude-domain`".to_owned(),
                ));
            }
            if request.since.is_some() {
                return Err(SearchError::UnsupportedFlag(
                    "provider `duckduckgo` does not support `--since`".to_owned(),
                ));
            }
            if !request.decisions.is_empty() {
                return Err(SearchError::UnsupportedFlag(
                    "provider `duckduckgo` does not support `--decision`".to_owned(),
                ));
            }
            Ok(())
        }
    }
}

async fn call_search_provider(
    paid_client: &Client,
    free_client: &Client,
    provider: SearchProvider,
    request: &SearchQuery,
    since_date: Option<CivilDate>,
    keys: &PaidKeys,
    endpoints: &SearchEndpoints,
) -> Result<SearchResult, String> {
    validate_provider_flags(provider, request).map_err(|err| err.to_string())?;
    match provider {
        SearchProvider::Exa => {
            let key = keys
                .exa
                .as_deref()
                .filter(|v| !v.is_empty())
                .ok_or_else(|| "`EXA_API_KEY` is not set".to_owned())?;
            search_exa(paid_client, &endpoints.exa, key, request, since_date).await
        }
        SearchProvider::Perplexity => {
            let key = keys
                .perplexity
                .as_deref()
                .filter(|v| !v.is_empty())
                .ok_or_else(|| "`PERPLEXITY_API_KEY` is not set".to_owned())?;
            search_perplexity(paid_client, &endpoints.perplexity, key, request, since_date).await
        }
        SearchProvider::DuckDuckGo => {
            search_duckduckgo(free_client, &endpoints.duckduckgo, request).await
        }
    }
}

pub(crate) fn redact(text: &str, secret: &str) -> String {
    if secret.is_empty() {
        text.to_owned()
    } else {
        text.replace(secret, "<redacted>")
    }
}
