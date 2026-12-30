//! Per-call option structs for [`super::LookupClient`].

use std::{collections::BTreeMap, time::Duration};

use bok::With;

use crate::{
    cache::{CachePolicy, PaidMode},
    code::CodeQuery,
    config::{
        AnswerProvider, CodeProvider, Config, DecideProvider, DocsProvider, ExaSearchMode,
        PaidFetchProvider, PkgProvider, SearchProvider,
    },
    decisions::{DecisionCalibration, DecisionQuestion},
    docs::DocsQuery,
    fetch::map::DEFAULT_MAP_LIMIT,
    pkg::PkgQuery,
    providers::{
        exa_search::{ExaCategory, ExaSearchFilters},
        firecrawl_search::FirecrawlSearchOptions,
        perplexity_search::PerplexitySearchOptions,
        search::SearchQuery,
    },
};

/// Per-call options for [`super::LookupClient::fetch`].
#[derive(Clone, Debug, Default, With)]
pub struct FetchCallOptions {
    /// Override overall request timeout (defaults to `config.http.timeout`).
    pub timeout: Option<Duration>,
    /// Explicit paid provider override (skips free steps and fallback).
    pub provider: Option<PaidFetchProvider>,
    /// Paid step policy (`Allowed` or `Disabled`).
    pub paid: PaidMode,
    /// Local disk cache policy (`Normal`, `Refresh`, or `Bypass`).
    pub cache_policy: CachePolicy,
    /// Optional query-focused highlight prompt forwarded to providers that
    /// return passages alongside full Markdown (such as Perplexity Context
    /// `highlights`).
    pub highlights_query: Option<String>,
    /// Optional per-URL token budget for highlight extraction.
    pub highlights_max_tokens: Option<u64>,
    /// Optional inline `noul` criteria forwarded to Perplexity `/v1/context`.
    pub context_criteria: Vec<String>,
    /// Optional post-fetch typed decision specs evaluated against the full
    /// fetched page body in one batched `decide` call.
    pub decide: Vec<String>,
    /// Optional decider provider override for [`Self::decide`].
    pub decide_provider: Option<DecideProvider>,
}

/// Per-call options for [`super::LookupClient::search`].
#[derive(Clone, Debug, With)]
pub struct SearchCallOptions {
    /// Search query string.
    pub query: String,
    /// Maximum hits to return (1 to 20; default 10).
    pub limit: u64,
    /// Restrict hits to these domains.
    pub include_domains: Vec<String>,
    /// Exclude hits from these domains.
    pub exclude_domains: Vec<String>,
    /// Inclusive publication date floor (`YYYY-MM-DD`).
    pub since: Option<String>,
    /// Inclusive publication date ceiling (`YYYY-MM-DD`; Exa and Perplexity).
    pub until: Option<String>,
    /// Explicit Exa search mode override (`instant`, `fast`, `lite`, `auto`,
    /// `deep-lite`, `deep`, `deep-reasoning`).
    pub search_mode: Option<ExaSearchMode>,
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
    /// Optional Exa inline Decisions specs (`noul`, `choice`, `score`, or
    /// JSON).
    pub decisions: Vec<String>,
    /// Optional post-search typed decision specs evaluated over the returned
    /// hits via the standalone decider providers (`typesafe`, `perplexity`,
    /// `parallel`).
    pub decide: Vec<String>,
    /// Optional decider provider override for [`Self::decide`].
    pub decide_provider: Option<DecideProvider>,
    /// Perplexity-specific recency, language, country, and last-updated
    /// filters.
    #[bok(nested)]
    pub perplexity: PerplexitySearchOptions,
    /// Optional Parallel `advanced_settings.location` ISO country/region hint.
    pub parallel_location: Option<String>,
    /// Firecrawl v2 search, Alexandria discovery, and vertical options.
    #[bok(nested)]
    pub firecrawl: FirecrawlSearchOptions,
    /// Request Exa synthesized output (`outputSchema: { type: "text" }`)
    /// alongside ranked hits.
    pub synthesize: bool,
    /// Explicit provider override (no fallback).
    pub provider: Option<SearchProvider>,
    /// Override timeout (defaults to `config.http.timeout`).
    pub timeout: Option<Duration>,
    /// Paid provider policy.
    pub paid: PaidMode,
    /// Cache policy.
    pub cache_policy: CachePolicy,
}

impl SearchCallOptions {
    /// Creates default search options for `query`.
    #[must_use]
    pub fn new(query: impl Into<String>) -> Self {
        Self {
            query: query.into(),
            limit: 10,
            include_domains: Vec::new(),
            exclude_domains: Vec::new(),
            since: None,
            until: None,
            search_mode: None,
            exa_category: None,
            exa_output_schema: None,
            exa_filters: ExaSearchFilters::default(),
            additional_queries: Vec::new(),
            decisions: Vec::new(),
            decide: Vec::new(),
            decide_provider: None,
            perplexity: PerplexitySearchOptions::default(),
            parallel_location: None,
            firecrawl: FirecrawlSearchOptions::default(),
            synthesize: false,
            provider: None,
            timeout: None,
            paid: PaidMode::Allowed,
            cache_policy: CachePolicy::Normal,
        }
    }
}

/// Per-call options for [`super::LookupClient::code`].
#[derive(Clone, Debug, With)]
pub struct CodeCallOptions {
    /// Code search query and filter parameters.
    #[bok(nested)]
    pub query: CodeQuery,
    /// Optional explicit code search engine (disables fallback).
    pub provider: Option<CodeProvider>,
    /// Paid provider policy (affects Firecrawl developer search).
    pub paid: PaidMode,
    /// Local disk cache policy.
    pub cache_policy: CachePolicy,
}

impl CodeCallOptions {
    /// Creates default code search options for `query`.
    #[must_use]
    pub fn new(query: impl Into<String>) -> Self {
        Self {
            query: CodeQuery::new(query),
            provider: None,
            paid: PaidMode::Allowed,
            cache_policy: CachePolicy::Normal,
        }
    }
}

/// Per-call options for [`super::LookupClient::pkg`].
#[derive(Clone, Debug, With)]
pub struct PkgCallOptions {
    /// Package registry query and filter parameters.
    #[bok(nested)]
    pub query: PkgQuery,
    /// Optional explicit package provider (disables fallback).
    pub provider: Option<PkgProvider>,
    /// Local disk cache policy.
    pub cache_policy: CachePolicy,
}

impl PkgCallOptions {
    /// Creates default package lookup options for `query`.
    #[must_use]
    pub fn new(query: impl Into<String>) -> Self {
        Self {
            query: PkgQuery::new(query),
            provider: None,
            cache_policy: CachePolicy::Normal,
        }
    }
}

/// Per-call options for [`super::LookupClient::docs`].
#[derive(Clone, Debug, With)]
pub struct DocsCallOptions {
    /// Documentation lookup query and filter parameters.
    #[bok(nested)]
    pub query: DocsQuery,
    /// Optional explicit documentation provider (disables fallback).
    pub provider: Option<DocsProvider>,
    /// Paid provider policy (affects Firecrawl `alexandria`).
    pub paid: PaidMode,
    /// Local disk cache policy.
    pub cache_policy: CachePolicy,
}

impl DocsCallOptions {
    /// Creates default documentation lookup options for `query`.
    #[must_use]
    pub fn new(query: impl Into<String>) -> Self {
        Self {
            query: DocsQuery::new(query),
            provider: None,
            paid: PaidMode::Allowed,
            cache_policy: CachePolicy::Normal,
        }
    }
}

/// Per-call options for [`super::LookupClient::decide`].
#[derive(Clone, Debug, With)]
pub struct DecideCallOptions {
    /// Document or evidence text evaluated by every question in one batch.
    pub state: String,
    /// Named decision questions evaluated together in a single provider call.
    pub questions: BTreeMap<String, DecisionQuestion>,
    /// Optional explicit decider provider override (skips cross-provider
    /// fallback).
    pub provider: Option<DecideProvider>,
    /// Optional explicit model override.
    pub model: Option<String>,
    /// Override timeout (defaults to `30s`).
    pub timeout: Option<Duration>,
    /// Paid provider policy.
    pub paid: PaidMode,
    /// Cache policy.
    pub cache_policy: CachePolicy,
}

impl DecideCallOptions {
    /// Creates default decide options for `state` and `questions`.
    #[must_use]
    pub fn new(state: impl Into<String>, questions: BTreeMap<String, DecisionQuestion>) -> Self {
        Self {
            state: state.into(),
            questions,
            provider: None,
            model: None,
            timeout: None,
            paid: PaidMode::Allowed,
            cache_policy: CachePolicy::Normal,
        }
    }
}

/// Per-call options for [`super::LookupClient::synthesize`].
#[derive(Clone, Debug, With)]
pub struct SynthesizeCallOptions {
    /// Research query to synthesize via Exa deep search.
    pub query: String,
    /// Maximum supporting hits to return (1 to 20; default 10).
    pub limit: u64,
    /// Restrict hits to these domains.
    pub include_domains: Vec<String>,
    /// Exclude hits from these domains.
    pub exclude_domains: Vec<String>,
    /// Inclusive publication date floor (`YYYY-MM-DD`).
    pub since: Option<String>,
    /// Inclusive publication date ceiling (`YYYY-MM-DD`).
    pub until: Option<String>,
    /// Exa search mode (`deep` default; `auto`, `deep-lite`, `deep-reasoning`
    /// also supported).
    pub search_mode: ExaSearchMode,
    /// Optional Exa category filter.
    pub exa_category: Option<ExaCategory>,
    /// Optional validated custom JSON `outputSchema` overriding default text
    /// synthesis.
    pub exa_output_schema: Option<String>,
    /// Exa-specific crawl-date bounds and system prompt.
    #[bok(nested)]
    pub exa_filters: ExaSearchFilters,
    /// Additional Exa query variations (1 to 10 non-empty strings; requires a
    /// deep mode).
    pub additional_queries: Vec<String>,
    /// Optional Exa Decisions questions (`QUESTION` or `NAME=QUESTION`).
    pub decisions: Vec<String>,
    /// Override timeout (defaults to `45s`).
    pub timeout: Option<Duration>,
    /// Paid provider policy.
    pub paid: PaidMode,
    /// Cache policy.
    pub cache_policy: CachePolicy,
}

impl SynthesizeCallOptions {
    /// Creates default deep synthesis options for `query`.
    #[must_use]
    pub fn new(query: impl Into<String>) -> Self {
        Self {
            query: query.into(),
            limit: 10,
            include_domains: Vec::new(),
            exclude_domains: Vec::new(),
            since: None,
            until: None,
            search_mode: ExaSearchMode::Deep,
            exa_category: None,
            exa_output_schema: None,
            exa_filters: ExaSearchFilters::default(),
            additional_queries: Vec::new(),
            decisions: Vec::new(),
            timeout: None,
            paid: PaidMode::Allowed,
            cache_policy: CachePolicy::Normal,
        }
    }
}

/// Per-call options for [`super::LookupClient::answer`].
#[derive(Clone, Debug, With)]
pub struct AnswerCallOptions {
    /// Question to answer with citations.
    pub question: String,
    /// Explicit answer provider override (no fallback).
    pub provider: Option<AnswerProvider>,
    /// Override timeout (defaults to `30s`).
    pub timeout: Option<Duration>,
    /// Paid provider policy.
    pub paid: PaidMode,
    /// Cache policy.
    pub cache_policy: CachePolicy,
}

impl AnswerCallOptions {
    /// Creates default answer options for `question`.
    #[must_use]
    pub fn new(question: impl Into<String>) -> Self {
        Self {
            question: question.into(),
            provider: None,
            timeout: None,
            paid: PaidMode::Allowed,
            cache_policy: CachePolicy::Normal,
        }
    }
}

/// Per-call options for [`super::LookupClient::map`].
#[derive(Clone, Debug, With)]
pub struct MapCallOptions {
    /// Optional relevance query filtering discovered URLs.
    pub search: Option<String>,
    /// Keep only URLs matching one of these path prefixes.
    pub include_paths: Vec<String>,
    /// Exclude URLs matching any of these path prefixes.
    pub exclude_paths: Vec<String>,
    /// Include subdomains of the seed host.
    pub include_subdomains: bool,
    /// Strip query parameters when deduplicating URLs.
    pub ignore_query_params: bool,
    /// Maximum URLs returned (default 100).
    pub limit: usize,
    /// Optional timeout override (defaults to `[http].timeout`).
    pub timeout: Option<Duration>,
    /// Paid fallback policy (`Allowed` or `Disabled`).
    pub paid: PaidMode,
}

impl Default for MapCallOptions {
    fn default() -> Self {
        Self {
            search: None,
            include_paths: Vec::new(),
            exclude_paths: Vec::new(),
            include_subdomains: false,
            ignore_query_params: true,
            limit: DEFAULT_MAP_LIMIT,
            timeout: None,
            paid: PaidMode::Allowed,
        }
    }
}

impl SearchCallOptions {
    pub(super) fn into_search_query(self, config: &Config) -> SearchQuery {
        let mut firecrawl_opts = self.firecrawl;
        firecrawl_opts.lane = config.firecrawl.lane;
        firecrawl_opts.keyless_fallback = config.firecrawl.keyless_fallback;
        let mut query = SearchQuery::new(self.query)
            .with_limit(self.limit)
            .with_include_domains(self.include_domains)
            .with_exclude_domains(self.exclude_domains)
            .maybe_since(self.since)
            .maybe_until(self.until)
            .with_exa_mode(self.search_mode.unwrap_or(config.exa.search))
            .maybe_explicit_exa_mode(self.search_mode)
            .maybe_exa_category(self.exa_category)
            .maybe_exa_output_schema(self.exa_output_schema)
            .with_exa_filters(|_| self.exa_filters)
            .with_additional_queries(self.additional_queries)
            .with_perplexity_mode(config.perplexity.search)
            .with_perplexity(self.perplexity)
            .with_parallel_mode(config.parallel.search)
            .maybe_parallel_max_age_seconds(config.parallel.max_age_seconds)
            .maybe_parallel_location(self.parallel_location)
            .with_firecrawl(firecrawl_opts)
            .with_decisions(self.decisions)
            .with_calibration(DecisionCalibration::from_config(&config.decide))
            .with_exa_dilution_limit(config.decide.exa_dilution_limit)
            .with_timeout(self.timeout.unwrap_or(config.http.timeout));
        query.synthesize = self.synthesize;
        query
    }
}

/// Per-call options for [`super::LookupClient::crawl`]. Unset fields fall back
/// to `[crawl]` configuration defaults.
#[derive(Clone, Debug, Default, With)]
pub struct CrawlCallOptions {
    /// Override maximum pages fetched (defaults to `[crawl].max_pages`).
    pub max_pages: Option<usize>,
    /// Override maximum BFS depth (defaults to `[crawl].max_depth`).
    pub max_depth: Option<usize>,
    /// Override concurrent fetch count (defaults to `[crawl].concurrency`).
    pub concurrency: Option<usize>,
    /// Override child-prefix restriction (defaults to
    /// `[crawl].child_prefix_only`).
    pub child_prefix_only: Option<bool>,
    /// Override query-param dedup (defaults to `[crawl].ignore_query_params`).
    pub ignore_query_params: Option<bool>,
    /// Include subdomains of the seed host (default `false`).
    pub include_subdomains: bool,
    /// Optional explicit paid fetch provider override forwarded to each page.
    pub provider: Option<PaidFetchProvider>,
    /// Optional per-page timeout override.
    pub timeout: Option<Duration>,
    /// Paid step policy.
    pub paid: PaidMode,
    /// Cache policy.
    pub cache_policy: CachePolicy,
}
