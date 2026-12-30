//! Web search across Exa (`lite`/`auto`/`deep`), Perplexity (`fast`/`web`),
//! and `DuckDuckGo` HTML fallback (`LKP-005`).
//!
//! Default provider order is `exa` (`lite` mode, `$4 / 1k`), then `perplexity`
//! (`fast`, `$1 / 1k`), then `duckduckgo` (free HTML scrape, last resort).
//! Flags a chosen provider cannot honour return an explicit error instead of
//! being silently dropped.

mod validation;

use std::{collections::BTreeMap, time::Duration};

use bok::With;
use jiff::civil::Date as CivilDate;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use thiserror::Error as ThisError;
use unixd::cache::{Cache, Error as CacheError, Key, Policy};

pub(crate) use self::validation::{
    resolved_exa_search_mode, validate_additional_queries, validate_provider_flags,
};
use super::{
    duckduckgo::search_duckduckgo,
    exa_search::search_exa,
    firecrawl_search::{AlexandriaToolContract, FirecrawlSearchOptions, search_firecrawl},
    parallel_search::search_parallel,
    perplexity_search::search_perplexity,
    provider_cache_part,
};
pub use super::{
    duckduckgo::{DUCKDUCKGO_URL, parse_duckduckgo_html},
    exa_search::{
        ExaCategory, ExaSearchFilters, MAX_EXA_OUTPUT_SCHEMA_DEPTH,
        MAX_EXA_OUTPUT_SCHEMA_PROPERTIES, validate_exa_output_schema,
    },
    perplexity_search::{PerplexityRecency, PerplexitySearchOptions},
};
use crate::{
    cache::{
        CACHE_SCHEMA_VERSION, CachePolicy, CacheSpec, CacheStatus, CacheableResult, CallTelemetry,
        PaidMode, cached_request,
    },
    config::{
        ExaSearchMode, HttpConfig, ParallelSearchMode, PerplexitySearchMode, SearchProvider,
        walk_providers,
    },
    decisions::{DecisionAnswer, DecisionCalibration},
    http::build_fetch_client_with,
    paid_fetch::{PaidKeys, build_paid_client},
};

/// Freshness horizon for `lookup search` responses (1 hour).
pub const SEARCH_FRESH: Duration = Duration::from_hours(1);

/// Stale-if-error horizon for `lookup search` responses (1 day).
pub const SEARCH_STALE: Duration = Duration::from_hours(24);

/// Maximum number of `additionalQueries` accepted by Exa deep search.
pub const MAX_EXA_ADDITIONAL_QUERIES: usize = 10;

/// Base URLs for search providers (production defaults or local test servers).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchEndpoints {
    /// Base URL for Exa `/search`.
    pub exa: String,
    /// Base URL for Perplexity `/search`.
    pub perplexity: String,
    /// Base URL for Parallel `/v1/search`.
    pub parallel: String,
    /// Base URL for Firecrawl v2 `/search`, `/search/gov`, and
    /// `/search/research/papers`.
    pub firecrawl: String,
    /// Endpoint URL for `DuckDuckGo` HTML search.
    pub duckduckgo: String,
}

impl Default for SearchEndpoints {
    fn default() -> Self {
        Self {
            exa: lookup_exa_api::BASE_URL.to_owned(),
            perplexity: lookup_perplexity_api::BASE_URL.to_owned(),
            parallel: lookup_parallel_api::BASE_URL.to_owned(),
            firecrawl: lookup_firecrawl_api::BASE_URL.to_owned(),
            duckduckgo: DUCKDUCKGO_URL.to_owned(),
        }
    }
}

/// Parameters for one `lookup search` call.
#[derive(Clone, Debug, PartialEq, With)]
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
    /// Inclusive upper bound on publication date (`YYYY-MM-DD`; Exa and
    /// Perplexity).
    pub until: Option<String>,
    /// Exa search type (`instant`, `fast`, `lite`, `auto`, `deep-lite`,
    /// `deep`, `deep-reasoning`).
    pub exa_mode: ExaSearchMode,
    /// Explicit `--type` CLI override when set by the caller (rejected on
    /// non-Exa providers).
    pub explicit_exa_mode: Option<ExaSearchMode>,
    /// Optional Exa category filter (`company`, `publication`, `news`,
    /// `personal-site`, `financial-report`, `people`).
    pub exa_category: Option<ExaCategory>,
    /// Optional validated custom JSON `outputSchema` for Exa synthesis.
    pub exa_output_schema: Option<String>,
    /// Exa-specific crawl-date and system-prompt filters.
    #[bok(nested)]
    pub exa_filters: ExaSearchFilters,
    /// Additional query variations (1 to 10 non-empty strings; Exa deep
    /// variants and Parallel multi-query search).
    pub additional_queries: Vec<String>,
    /// Perplexity search type (`fast`, `web`).
    pub perplexity_mode: PerplexitySearchMode,
    /// Perplexity-specific recency, language, country, and last-updated
    /// filters.
    pub perplexity: PerplexitySearchOptions,
    /// Parallel search mode (`turbo`, `fast`, `basic`, `advanced`).
    pub parallel_mode: ParallelSearchMode,
    /// Optional Parallel `fetch_policy.max_age_seconds` freshness ceiling.
    pub parallel_max_age_seconds: Option<u64>,
    /// Optional Parallel `advanced_settings.location` ISO country/region hint.
    pub parallel_location: Option<String>,
    /// Firecrawl v2 search, Alexandria discovery, and vertical options.
    pub firecrawl: FirecrawlSearchOptions,
    /// Optional Exa Decisions specs (`noul`, `choice`, `score`, or JSON).
    pub decisions: Vec<String>,
    /// Calibration thresholds for Exa inline Decisions answers.
    pub calibration: DecisionCalibration,
    /// Exa `--limit` threshold above which inline Decisions emit a dilution
    /// warning (default `5`).
    pub exa_dilution_limit: u64,
    /// Request Exa synthesized output (`outputSchema: { type: "text" }`)
    /// alongside ranked hits.
    pub synthesize: bool,
    /// Request timeout.
    pub timeout: Duration,
}

impl SearchQuery {
    /// Creates default search query parameters for `query`.
    #[must_use]
    pub fn new(query: impl Into<String>) -> Self {
        Self {
            query: query.into(),
            limit: 10,
            include_domains: Vec::new(),
            exclude_domains: Vec::new(),
            since: None,
            until: None,
            exa_mode: ExaSearchMode::default(),
            explicit_exa_mode: None,
            exa_category: None,
            exa_output_schema: None,
            exa_filters: ExaSearchFilters::default(),
            additional_queries: Vec::new(),
            perplexity_mode: PerplexitySearchMode::default(),
            perplexity: PerplexitySearchOptions::default(),
            parallel_mode: ParallelSearchMode::default(),
            parallel_max_age_seconds: None,
            parallel_location: None,
            firecrawl: FirecrawlSearchOptions::default(),
            decisions: Vec::new(),
            calibration: DecisionCalibration::default(),
            exa_dilution_limit: 5,
            synthesize: false,
            timeout: Duration::from_secs(20),
        }
    }
}

/// One search result hit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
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

impl SearchHit {
    /// Builds one ranked search hit from its title, URL, snippet, and optional
    /// publication date.
    #[must_use]
    pub const fn new(
        title: String,
        url: String,
        snippet: String,
        published_date: Option<String>,
    ) -> Self {
        Self {
            title,
            url,
            snippet,
            published_date,
        }
    }
}

/// One supporting citation inside Exa synthesis field-level grounding.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct SynthesisCitation {
    /// Source page title.
    pub title: String,
    /// Source page URL.
    pub url: String,
}

/// Field-level grounding item returned by Exa deep/schema synthesis.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct SynthesisGrounding {
    /// Field path inside synthesized output (for example `content`).
    pub field: String,
    /// Model-reported reliability (`low`, `medium`, or `high`).
    pub confidence: String,
    /// Supporting source citations for this field.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub citations: Vec<SynthesisCitation>,
}

/// Structured synthesis payload decoded from Exa `SearchSynthesisResponse`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct SearchSynthesis {
    /// Synthesized Markdown prose (or formatted JSON when an object schema was
    /// returned).
    pub content: String,
    /// Field-level grounding citations and confidence values.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub grounding: Vec<SynthesisGrounding>,
}

/// Structured result of `lookup search` and `lookup synthesize`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct SearchResult {
    /// Query string submitted.
    pub query: String,
    /// Provider and mode that produced the results.
    pub method: String,
    /// Ranked hits.
    pub results: Vec<SearchHit>,
    /// Discovered 0-credit Alexandria tool contracts when requested via
    /// Firecrawl search.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<AlexandriaToolContract>,
    /// Typed calibrated decision answers keyed by question name, when
    /// `--decision` (Exa inline) or `--decide` (post-search decider) was set.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub decisions: BTreeMap<String, DecisionAnswer>,
    /// Structured Exa synthesis output and field-level grounding, when
    /// returned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub synthesis: Option<SearchSynthesis>,
    /// Diagnostic notes (skipped providers, Exa warnings and notices).
    pub notes: Vec<String>,
    /// Per-call cache, latency, and real upstream cost telemetry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub telemetry: Option<CallTelemetry>,
}

impl CacheableResult for SearchResult {
    fn push_note(&mut self, note: String) {
        self.notes.push(note);
    }

    fn apply_cache_outcome(&mut self, status: CacheStatus) {
        CallTelemetry::apply_cache_outcome(&mut self.telemetry, status);
    }
}

/// Why `lookup search` failed.
#[derive(Clone, Debug, PartialEq, Eq, ThisError)]
pub enum SearchError {
    /// A requested flag is not supported by the chosen provider or is invalid.
    #[error("{0}")]
    UnsupportedFlag(String),
    /// `--since` did not parse as `YYYY-MM-DD`.
    #[error("invalid `--since` date `{raw}` (expected YYYY-MM-DD): {detail}")]
    InvalidSince {
        /// Raw `--since` input value.
        raw: String,
        /// Date parse error detail.
        detail: String,
    },
    /// `--until` did not parse as `YYYY-MM-DD`.
    #[error("invalid `--until` date `{raw}` (expected YYYY-MM-DD): {detail}")]
    InvalidUntil {
        /// Raw `--until` input value.
        raw: String,
        /// Date parse error detail.
        detail: String,
    },
    /// `--since` was chronologically after `--until`.
    #[error("`--since` ({since}) must be on or before `--until` ({until})")]
    InvalidDateRange {
        /// Parsed `--since` date.
        since: String,
        /// Parsed `--until` date.
        until: String,
    },
    /// Exa synthesis was requested with a non-synthesis mode.
    #[error(
        "Exa synthesis requires `auto`, `deep-lite`, `deep`, or `deep-reasoning` (not `{mode}`)"
    )]
    SynthesisUnsupportedMode {
        /// Rejected Exa search mode.
        mode: ExaSearchMode,
    },
    /// Too many `--additional-query` values were supplied.
    #[error("Exa `--additional-query` accepts at most {max} query variations (got {got})")]
    TooManyAdditionalQueries {
        /// Maximum allowed additional queries.
        max: usize,
        /// Number supplied by the caller.
        got: usize,
    },
    /// `--additional-query` was paired with a non-`deep` Exa mode.
    #[error("Exa `--additional-query` requires `--type deep` (not `{mode}`)")]
    AdditionalQueryRequiresDeep {
        /// Rejected Exa search mode.
        mode: ExaSearchMode,
    },
    /// A non-Exa provider does not support a requested flag.
    #[error("provider `{provider}` does not support `{flag}`")]
    ProviderUnsupportedFlag {
        /// Provider name.
        provider: &'static str,
        /// Unsupported flag name.
        flag: &'static str,
    },
    /// A non-Exa provider does not support synthesis.
    #[error("provider `{provider}` does not support synthesis; use Exa or `lookup answer`")]
    ProviderUnsupportedSynthesis {
        /// Provider name.
        provider: &'static str,
    },
    /// Inline and post-search decision names collided.
    #[error(
        "duplicate decision name `{name}` across inline search decisions and post-search decide; give them distinct `NAME=` keys"
    )]
    DuplicateDecisionName {
        /// Colliding decision key name.
        name: String,
    },
    /// Initializing an HTTP client for search failed.
    #[error("HTTP client init failed: {detail}")]
    HttpClientInit {
        /// Underlying client initialization error.
        detail: String,
    },
    /// Post-search `--decide` evaluation failed.
    #[error("post-search decide failed: {detail}")]
    PostSearchDecide {
        /// Underlying decision error.
        detail: String,
    },
    /// Every candidate provider was skipped or failed.
    #[error("{0}")]
    Failed(String),
}

impl SearchError {
    /// Returns `true` when this error stems from invalid or
    /// provider-unsupported flags rather than an upstream runtime failure.
    #[must_use]
    pub const fn is_unsupported_flag(&self) -> bool {
        match self {
            Self::UnsupportedFlag(_)
            | Self::InvalidSince { raw: _, detail: _ }
            | Self::InvalidUntil { raw: _, detail: _ }
            | Self::InvalidDateRange { since: _, until: _ }
            | Self::SynthesisUnsupportedMode { mode: _ }
            | Self::TooManyAdditionalQueries { max: _, got: _ }
            | Self::AdditionalQueryRequiresDeep { mode: _ }
            | Self::ProviderUnsupportedFlag {
                provider: _,
                flag: _,
            }
            | Self::ProviderUnsupportedSynthesis { provider: _ }
            | Self::DuplicateDecisionName { name: _ } => true,
            Self::HttpClientInit { detail: _ }
            | Self::PostSearchDecide { detail: _ }
            | Self::Failed(_) => false,
        }
    }

    /// Returns `true` when this error represents a runtime/upstream failure
    /// eligible for stale-if-error cache fallback.
    #[must_use]
    pub const fn is_failed(&self) -> bool {
        !self.is_unsupported_flag()
    }
}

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
    let provider_part = provider_cache_part(order, only);
    let paid_part = match paid {
        PaidMode::Allowed => "default",
        PaidMode::Disabled => "free",
    };
    let (effective_exa_mode, _) = resolved_exa_search_mode(request);
    let mut builder = Key::builder("search")
        .part("schema", CACHE_SCHEMA_VERSION.to_string())?
        .part("query", request.query.trim())?
        .part("limit", request.limit.to_string())?
        .part("include", request.include_domains.join(","))?
        .part("exclude", request.exclude_domains.join(","))?
        .part("since", request.since.as_deref().unwrap_or(""))?
        .part("exa_mode", effective_exa_mode.as_str())?
        .part("pplx_type", request.perplexity_mode.as_str())?
        .part("decisions", request.decisions.join("\u{1f}"))?
        .part("paid", paid_part)?
        .part("only", provider_part)?;
    if let Some(until) = &request.until {
        builder = builder.part("until", until.as_str())?;
    }
    if let Some(category) = request.exa_category {
        builder = builder.part("exa_category", category.as_str())?;
    }
    if let Some(schema) = &request.exa_output_schema {
        builder = builder.part("exa_output_schema", schema.trim())?;
    }
    if request.exa_filters.first_exclusive_flag().is_some() {
        builder = builder.part("exa_filters", request.exa_filters.cache_part())?;
    }
    if request.perplexity.first_exclusive_flag().is_some() {
        builder = builder.part("perplexity", request.perplexity.cache_part())?;
    }
    if !request.additional_queries.is_empty() {
        let joined = request
            .additional_queries
            .iter()
            .map(|q| q.trim())
            .collect::<Vec<_>>()
            .join("\u{1f}");
        builder = builder.part("additional_queries", joined)?;
    }
    if !request.decisions.is_empty() {
        builder = builder
            .part("calibration", request.calibration.cache_part())?
            .part("dilution_limit", request.exa_dilution_limit.to_string())?;
    }
    if request.synthesize {
        builder = builder.part("synthesize", "true")?;
    }
    let uses_parallel = only == Some(SearchProvider::Parallel)
        || (only.is_none() && order.contains(&SearchProvider::Parallel));
    if uses_parallel {
        builder = builder.part("parallel_mode", request.parallel_mode.as_str())?;
        if let Some(max_age) = request.parallel_max_age_seconds {
            builder = builder.part("parallel_max_age", max_age.to_string())?;
        }
        if let Some(location) = request
            .parallel_location
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            builder = builder.part("parallel_location", location)?;
        }
    }
    let uses_firecrawl = only == Some(SearchProvider::Firecrawl)
        || (only.is_none() && order.contains(&SearchProvider::Firecrawl))
        || request.firecrawl.first_exclusive_flag().is_some();
    if uses_firecrawl {
        builder = builder.part("firecrawl", request.firecrawl.cache_part())?;
    }
    Ok(builder.build())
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
    search_cached_with_ttl(
        cache,
        request,
        order,
        only,
        paid,
        policy,
        Policy::new(SEARCH_FRESH, SEARCH_STALE),
        keys,
        endpoints,
    )
    .await
}

/// Runs `lookup search` with `unixd-cache` support using an explicit `ttl`.
///
/// # Errors
///
/// Returns [`SearchError`] if flags are invalid for the selected provider or
/// every provider fails.
#[expect(
    clippy::too_many_arguments,
    reason = "explicit inputs keep keys, endpoints, cache, TTL, and provider order injectable for tests"
)]
pub async fn search_cached_with_ttl(
    cache: &Cache,
    request: &SearchQuery,
    order: &[SearchProvider],
    only: Option<SearchProvider>,
    paid: PaidMode,
    policy: CachePolicy,
    ttl: Policy,
    keys: &PaidKeys,
    endpoints: &SearchEndpoints,
) -> Result<SearchResult, SearchError> {
    cached_request(
        CacheSpec {
            cache,
            policy,
            ttl,
            stale_note: "served stale cache entry after search failure",
        },
        search_cache_key(request, order, paid, only),
        SearchError::is_failed,
        || run_search(request, order, only, paid, keys, endpoints),
    )
    .await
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
    validate_additional_queries(&request.additional_queries)?;
    let since_date = match request.since.as_deref() {
        Some(raw) => Some(
            raw.parse::<CivilDate>()
                .map_err(|err| SearchError::InvalidSince {
                    raw: raw.to_owned(),
                    detail: err.to_string(),
                })?,
        ),
        None => None,
    };
    let until_date = match request.until.as_deref() {
        Some(raw) => Some(
            raw.parse::<CivilDate>()
                .map_err(|err| SearchError::InvalidUntil {
                    raw: raw.to_owned(),
                    detail: err.to_string(),
                })?,
        ),
        None => None,
    };
    if let (Some(since), Some(until)) = (since_date, until_date)
        && since > until
    {
        return Err(SearchError::InvalidDateRange {
            since: since.to_string(),
            until: until.to_string(),
        });
    }
    if let Some(chosen) = only {
        validate_provider_flags(chosen, request)?;
    } else if !request.additional_queries.is_empty()
        && let Some(explicit) = request.explicit_exa_mode
        && !explicit.is_deep()
    {
        return Err(SearchError::AdditionalQueryRequiresDeep { mode: explicit });
    }

    let paid_client =
        build_paid_client(request.timeout).map_err(|err| SearchError::HttpClientInit {
            detail: err.to_string(),
        })?;
    let ddg_http = HttpConfig {
        allow_private_hosts: endpoints.duckduckgo != DUCKDUCKGO_URL,
        ..HttpConfig::default()
    };
    let free_client =
        build_fetch_client_with(&ddg_http).map_err(|err| SearchError::HttpClientInit {
            detail: err.to_string(),
        })?;

    let firecrawl_keyless = request.firecrawl.keyless_fallback;
    let walk = walk_providers(
        order,
        only,
        paid,
        |var| keys.has(var) || (var == "FIRECRAWL_API_KEY" && firecrawl_keyless),
        |provider| {
            call_search_provider(
                &paid_client,
                &free_client,
                provider,
                request,
                since_date,
                until_date,
                keys,
                endpoints,
            )
        },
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
            Err(SearchError::Failed(detail))
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal dispatch forwards shared HTTP clients, parsed dates, keys, and endpoints"
)]
async fn call_search_provider(
    paid_client: &Client,
    free_client: &Client,
    provider: SearchProvider,
    request: &SearchQuery,
    since_date: Option<CivilDate>,
    until_date: Option<CivilDate>,
    keys: &PaidKeys,
    endpoints: &SearchEndpoints,
) -> Result<SearchResult, String> {
    validate_provider_flags(provider, request).map_err(|err| err.to_string())?;
    match provider {
        SearchProvider::Exa => {
            let key = keys.require("EXA_API_KEY")?;
            search_exa(
                paid_client,
                &endpoints.exa,
                key,
                request,
                since_date,
                until_date,
            )
            .await
        }
        SearchProvider::Perplexity => {
            let key = keys.require("PERPLEXITY_API_KEY")?;
            search_perplexity(
                paid_client,
                &endpoints.perplexity,
                key,
                request,
                since_date,
                until_date,
            )
            .await
        }
        SearchProvider::Parallel => {
            let key = keys.require("PARALLEL_API_KEY")?;
            search_parallel(paid_client, &endpoints.parallel, key, request, since_date).await
        }
        SearchProvider::Firecrawl => {
            search_firecrawl(
                paid_client,
                &endpoints.firecrawl,
                keys.firecrawl.as_deref(),
                request,
                since_date,
            )
            .await
        }
        SearchProvider::DuckDuckGo => {
            search_duckduckgo(free_client, &endpoints.duckduckgo, request).await
        }
    }
}
