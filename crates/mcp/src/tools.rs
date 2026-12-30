//! MCP `synthesize`, batch `fetch`, `map`, and `crawl` tool schemas and
//! handlers.

use std::{collections::BTreeMap, sync::Arc};

use lookup_core::{
    cache::{CachePolicy, PaidMode},
    client::{
        CrawlCallOptions, FetchCallOptions, LookupClient, MapCallOptions, SearchCallOptions,
        SynthesizeCallOptions,
    },
    config::{DecideProvider, ExaSearchMode, FirecrawlSearchLane, SearchProvider},
    crawl::CrawlProgress,
    decisions::DecisionAnswer,
    fetch::FetchResult,
    firecrawl_search::{FirecrawlSearchCategory, FirecrawlSearchOptions, FirecrawlSearchSource},
    search::{ExaCategory, ExaSearchFilters, PerplexityRecency, PerplexitySearchOptions},
};
use rmcp::{
    ErrorData as McpError,
    model::{CallToolResult, ContentBlock},
    schemars::JsonSchema,
};
use serde::Deserialize;
use serde_json::Value;
use tokio::{
    sync::{Semaphore, mpsc},
    task::JoinSet,
};

use crate::{
    ProgressReporter, SearchToolParams, record_artifact_block,
    render::{
        page_resource, render_batch_fetch_markdown, render_crawl_markdown, render_map_markdown,
        render_search_markdown,
    },
    schema::{
        BatchFetchEntry, BatchFetchToolOutput, CrawlToolOutput, FetchToolOutput, MapToolOutput,
        SearchToolOutput,
    },
    store::{SessionArtifactStore, SessionPageStore},
    structured_success_with_blocks, tool_error,
};

/// Builds [`SearchCallOptions`] from MCP [`SearchToolParams`].
pub(crate) fn build_search_call_opts(
    params: SearchToolParams,
) -> Result<SearchCallOptions, McpError> {
    let provider = match params.provider.as_deref() {
        Some(raw) => Some(
            raw.parse::<SearchProvider>()
                .map_err(|err| McpError::invalid_params(err.to_string(), None))?,
        ),
        None => None,
    };
    let search_mode = match params.search_mode.as_deref() {
        Some(raw) => Some(
            raw.parse::<ExaSearchMode>()
                .map_err(|err| McpError::invalid_params(err.to_string(), None))?,
        ),
        None => None,
    };
    let decide_provider = match params.decide_provider.as_deref() {
        Some(raw) => Some(
            raw.parse::<DecideProvider>()
                .map_err(|err| McpError::invalid_params(err.to_string(), None))?,
        ),
        None => None,
    };
    let exa_category = parse_optional_exa_category(params.exa_category.as_deref())?;
    let exa_filters = ExaSearchFilters::default()
        .maybe_crawled_since(params.crawled_since.clone())
        .maybe_crawled_until(params.crawled_until.clone())
        .maybe_system_prompt(params.system_prompt.clone());
    let perplexity = parse_perplexity_search_opts(&params)?;
    let firecrawl = parse_firecrawl_search_opts(&params)?;
    let mut opts = SearchCallOptions::new(params.query)
        .with_limit(params.limit.unwrap_or(10).clamp(1, 20))
        .with_include_domains(params.include_domains)
        .with_exclude_domains(params.exclude_domains)
        .maybe_since(params.since)
        .maybe_until(params.until)
        .maybe_search_mode(search_mode)
        .maybe_exa_category(exa_category)
        .maybe_exa_output_schema(params.output_schema)
        .with_exa_filters(|_| exa_filters)
        .with_additional_queries(params.additional_queries)
        .with_decisions(params.decisions)
        .with_decide(params.decide)
        .maybe_decide_provider(decide_provider)
        .with_perplexity(|_| perplexity)
        .maybe_parallel_location(params.location)
        .with_firecrawl(|_| firecrawl)
        .maybe_provider(provider)
        .with_paid(if params.no_paid { PaidMode::Disabled } else { PaidMode::Allowed })
        .with_cache_policy(if params.refresh { CachePolicy::Refresh } else { CachePolicy::Normal });
    opts.synthesize = false;
    Ok(opts)
}

/// Parses Firecrawl-specific MCP `search` parameters into
/// [`FirecrawlSearchOptions`].
pub(crate) fn parse_firecrawl_search_opts(
    params: &SearchToolParams,
) -> Result<FirecrawlSearchOptions, McpError> {
    let sources = params
        .sources
        .iter()
        .map(|raw| {
            raw.parse::<FirecrawlSearchSource>()
                .map_err(|err| McpError::invalid_params(err.to_string(), None))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let categories = params
        .categories
        .iter()
        .map(|raw| {
            raw.parse::<FirecrawlSearchCategory>()
                .map_err(|err| McpError::invalid_params(err.to_string(), None))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let lane = match params.lane.as_deref() {
        Some(raw) => Some(
            raw.parse::<FirecrawlSearchLane>()
                .map_err(|err| McpError::invalid_params(err.to_string(), None))?,
        ),
        None => None,
    };
    let mut fc = FirecrawlSearchOptions::default()
        .with_sources(sources)
        .with_categories(categories)
        .maybe_explicit_lane(lane)
        .maybe_gov_jurisdiction(params.gov_jurisdiction.clone())
        .maybe_gov_court(params.gov_court.clone())
        .with_paper_authors(params.paper_authors.clone())
        .with_paper_categories(params.paper_categories.clone());
    fc.domain_tools = params.domain_tools.unwrap_or(false);
    Ok(fc)
}

/// Parses Perplexity-specific MCP `search` parameters into
/// [`PerplexitySearchOptions`].
pub(crate) fn parse_perplexity_search_opts(
    params: &SearchToolParams,
) -> Result<PerplexitySearchOptions, McpError> {
    let recency = match params.recency.as_deref() {
        Some(raw) => Some(
            raw.parse::<PerplexityRecency>()
                .map_err(|err| McpError::invalid_params(err.to_string(), None))?,
        ),
        None => None,
    };
    Ok(PerplexitySearchOptions::default()
        .maybe_recency(recency)
        .with_languages(params.languages.clone())
        .maybe_country(params.country.clone())
        .maybe_updated_since(params.updated_since.clone())
        .maybe_updated_until(params.updated_until.clone()))
}

/// Parses an optional Exa category string into [`ExaCategory`].
pub(crate) fn parse_optional_exa_category(
    raw: Option<&str>,
) -> Result<Option<ExaCategory>, McpError> {
    raw.map_or(Ok(None), |value| {
        value
            .parse::<ExaCategory>()
            .map(Some)
            .map_err(|err| McpError::invalid_params(err.to_string(), None))
    })
}

/// Maximum URLs accepted in one batch `fetch` (`urls: [...]`) call.
pub const MAX_BATCH_FETCH_URLS: usize = 20;

/// Maximum concurrent upstream fetches executed by one batch `fetch` call.
const MAX_BATCH_FETCH_CONCURRENCY: usize = 8;

/// Input parameters for the MCP `synthesize` tool.
#[derive(Clone, Debug, Default, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
#[serde(deny_unknown_fields)]
pub struct SynthesizeToolParams {
    /// Research query to synthesize across Exa deep search results.
    pub query: String,
    /// Maximum supporting hits to return (1 to 20, default 10).
    #[serde(default)]
    pub limit: Option<u64>,
    /// Restrict hits to these domains.
    #[serde(default)]
    pub include_domains: Vec<String>,
    /// Exclude hits from these domains.
    #[serde(default)]
    pub exclude_domains: Vec<String>,
    /// Inclusive publication date floor (`YYYY-MM-DD`).
    #[serde(default)]
    pub since: Option<String>,
    /// Inclusive publication date ceiling (`YYYY-MM-DD`).
    #[serde(default)]
    pub until: Option<String>,
    /// Exa search type (`deep` default, or `auto`, `deep-lite`,
    /// `deep-reasoning`).
    #[serde(default, rename = "type")]
    pub search_mode: Option<String>,
    /// Optional Exa category filter (`company`, `publication`, `news`,
    /// `personal-site`, `financial-report`, `people`).
    #[serde(default)]
    pub exa_category: Option<String>,
    /// Optional custom JSON object `outputSchema` (<= 8 properties, depth <=
    /// 5).
    #[serde(default)]
    pub output_schema: Option<String>,
    /// Extra Exa query variants (`additionalQueries`, up to 10; `deep` only).
    #[serde(default)]
    pub additional_queries: Vec<String>,
    /// Exa Decisions yes/no questions (`QUESTION` or `NAME=QUESTION`).
    #[serde(default)]
    pub decisions: Vec<String>,
    /// Disable paid providers.
    #[serde(default)]
    pub no_paid: bool,
    /// Bypass fresh cache reads.
    #[serde(default)]
    pub refresh: bool,
}

/// Input parameters for the MCP `map` tool.
#[derive(Clone, Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
#[serde(deny_unknown_fields)]
pub struct MapToolParams {
    /// Seed HTTP(S) URL whose host will be mapped.
    pub url: String,
    /// Optional relevance query filtering discovered URLs.
    #[serde(default)]
    pub search: Option<String>,
    /// Keep only URLs matching one of these path prefixes.
    #[serde(default)]
    pub include_paths: Vec<String>,
    /// Exclude URLs matching any of these path prefixes.
    #[serde(default)]
    pub exclude_paths: Vec<String>,
    /// Include subdomains of the seed host (default `false`).
    #[serde(default)]
    pub include_subdomains: Option<bool>,
    /// Collapse query parameters when deduplicating URLs (default `true`).
    #[serde(default)]
    pub ignore_query_params: Option<bool>,
    /// Maximum URLs returned (1 to 500, default 100).
    #[serde(default)]
    pub limit: Option<usize>,
    /// Disable Firecrawl `/v2/map` paid fallback.
    #[serde(default)]
    pub no_paid: bool,
}

/// Input parameters for the MCP `crawl` tool.
#[derive(Clone, Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
#[serde(deny_unknown_fields)]
pub struct CrawlToolParams {
    /// Seed HTTP(S) URL to crawl.
    pub url: String,
    /// Maximum pages fetched including the seed URL (defaults to
    /// `[crawl].max_pages`).
    #[serde(default)]
    pub max_pages: Option<usize>,
    /// Maximum BFS discovery depth (defaults to `[crawl].max_depth`).
    #[serde(default)]
    pub max_depth: Option<usize>,
    /// Maximum concurrent fetches (defaults to `[crawl].concurrency`).
    #[serde(default)]
    pub concurrency: Option<usize>,
    /// Restrict discovered links to child paths beneath the seed URL (defaults
    /// to `[crawl].child_prefix_only`).
    #[serde(default)]
    pub child_prefix_only: Option<bool>,
    /// Collapse query parameters when deduplicating URLs (defaults to
    /// `[crawl].ignore_query_params`).
    #[serde(default)]
    pub ignore_query_params: Option<bool>,
    /// Include subdomains of the seed host (default `false`).
    #[serde(default)]
    pub include_subdomains: Option<bool>,
    /// Disable paid fallback steps.
    #[serde(default)]
    pub no_paid: bool,
    /// Bypass fresh cache reads.
    #[serde(default)]
    pub refresh: bool,
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal helper forwards client, stores, slice bounds, and optional progress reporter"
)]
pub(crate) async fn run_batch_fetch(
    client: &LookupClient,
    pages: &SessionPageStore,
    artifacts: &SessionArtifactStore,
    urls: Vec<String>,
    call_opts: FetchCallOptions,
    offset: usize,
    length: usize,
    progress: Option<ProgressReporter>,
) -> Result<CallToolResult, McpError> {
    if urls.len() > MAX_BATCH_FETCH_URLS {
        return Err(McpError::invalid_params(
            format!("batch `urls` accepts at most {MAX_BATCH_FETCH_URLS} URLs per call"),
            None,
        ));
    }
    for url in &urls {
        if url.trim().is_empty() {
            return Err(McpError::invalid_params(
                "batch `urls` entries must not be empty",
                None,
            ));
        }
    }

    let total = urls.len();
    let slots = fetch_batch_concurrent(client, &urls, &call_opts, progress).await;

    let mut render_items: Vec<(BatchFetchEntry, Option<BTreeMap<String, DecisionAnswer>>)> =
        Vec::with_capacity(total);
    let mut results = Vec::with_capacity(total);
    let mut resource_links = Vec::new();
    let mut succeeded = 0usize;
    for (url, slot) in urls.into_iter().zip(slots) {
        let outcome =
            slot.unwrap_or_else(|| Err("batch fetch worker terminated unexpectedly".to_owned()));
        match outcome {
            Ok(result) => {
                succeeded += 1;
                let raw_decisions = result.decisions.clone();
                let stored = pages.insert(result);
                if stored.retained {
                    resource_links.push(ContentBlock::resource_link(page_resource(&stored)));
                }
                let output = FetchToolOutput::from_stored(stored, offset, length);
                let item = BatchFetchEntry::Page(Box::new(output));
                render_items.push((item.clone(), Some(raw_decisions)));
                results.push(item);
            }
            Err(error) => {
                let item = BatchFetchEntry::Error { url, error };
                render_items.push((item.clone(), None));
                results.push(item);
            }
        }
    }

    let failed = results.len().saturating_sub(succeeded);
    let payload = BatchFetchToolOutput {
        succeeded,
        failed,
        results,
        artifact_uri: None,
    };
    let mut structured = serde_json::to_value(&payload).unwrap_or(Value::Null);
    let (artifact_uri, artifact_link) = record_artifact_block(
        artifacts,
        "fetch",
        format!("batch fetch ({total} urls)"),
        &mut structured,
    );
    let text = render_batch_fetch_markdown(&render_items, artifact_uri.as_deref());
    let mut blocks = Vec::with_capacity(2 + resource_links.len());
    blocks.push(ContentBlock::text(text));
    blocks.extend(resource_links);
    if let Some(link) = artifact_link {
        blocks.push(link);
    }
    if succeeded == 0 {
        let mut res = CallToolResult::error(blocks);
        res.structured_content = Some(structured);
        Ok(res)
    } else {
        Ok(structured_success_with_blocks(blocks, structured))
    }
}

async fn fetch_batch_concurrent(
    client: &LookupClient,
    urls: &[String],
    call_opts: &FetchCallOptions,
    progress: Option<ProgressReporter>,
) -> Vec<Option<Result<FetchResult, String>>> {
    let total = urls.len();
    let concurrency = client
        .config()
        .crawl
        .concurrency
        .clamp(1, MAX_BATCH_FETCH_CONCURRENCY);
    let semaphore = Arc::new(Semaphore::new(concurrency));
    let mut set = JoinSet::new();
    for (idx, url) in urls.iter().enumerate() {
        let sem = Arc::clone(&semaphore);
        let sdk = client.clone();
        let opts = call_opts.clone();
        let target = url.clone();
        set.spawn(async move {
            let Ok(_permit) = sem.acquire_owned().await else {
                return (idx, target, Err("batch fetch worker cancelled".to_owned()));
            };
            let outcome = sdk
                .fetch(&target, opts)
                .await
                .map_err(|err| err.to_string());
            (idx, target, outcome)
        });
    }

    let mut slots: Vec<Option<Result<FetchResult, String>>> = vec![None; total];
    let mut completed = 0usize;
    while let Some(joined) = set.join_next().await {
        if let Ok((idx, target, outcome)) = joined {
            completed = completed.saturating_add(1);
            let status_word = if outcome.is_ok() { "fetched" } else { "failed" };
            if let Some(slot) = slots.get_mut(idx) {
                *slot = Some(outcome);
            }
            if let Some(reporter) = &progress {
                reporter
                    .report(completed, total, format!("{status_word} {target}"))
                    .await;
            }
        }
    }
    slots
}

pub(crate) async fn run_synthesize_tool(
    client: &LookupClient,
    artifacts: &SessionArtifactStore,
    params: SynthesizeToolParams,
) -> Result<CallToolResult, McpError> {
    let search_mode = match params.search_mode.as_deref() {
        Some(raw) => raw
            .parse::<ExaSearchMode>()
            .map_err(|err| McpError::invalid_params(err.to_string(), None))?,
        None => ExaSearchMode::Deep,
    };
    let exa_category = parse_optional_exa_category(params.exa_category.as_deref())?;
    let mut opts = SynthesizeCallOptions::new(params.query);
    opts.limit = params.limit.unwrap_or(10).clamp(1, 20);
    opts.include_domains = params.include_domains;
    opts.exclude_domains = params.exclude_domains;
    opts.since = params.since;
    opts.until = params.until;
    opts.search_mode = search_mode;
    opts.exa_category = exa_category;
    opts.exa_output_schema = params.output_schema;
    opts.additional_queries = params.additional_queries;
    opts.decisions = params.decisions;
    opts.paid = if params.no_paid { PaidMode::Disabled } else { PaidMode::Allowed };
    opts.cache_policy = if params.refresh { CachePolicy::Refresh } else { CachePolicy::Normal };

    match client.synthesize(opts).await {
        Ok(result) => {
            let title = format!("synthesize: {}", result.query);
            let output = SearchToolOutput::from(result.clone());
            let mut structured = serde_json::to_value(&output).unwrap_or(Value::Null);
            let (artifact_uri, artifact_link) =
                record_artifact_block(artifacts, "synthesize", title, &mut structured);
            let text = render_search_markdown(&result, artifact_uri.as_deref());
            let mut blocks = vec![ContentBlock::text(text)];
            if let Some(link) = artifact_link {
                blocks.push(link);
            }
            Ok(structured_success_with_blocks(blocks, structured))
        }
        Err(err) => Ok(tool_error("synthesize_failed", &err.to_string())),
    }
}

pub(crate) async fn run_map_tool(
    client: &LookupClient,
    artifacts: &SessionArtifactStore,
    params: MapToolParams,
) -> CallToolResult {
    let mut opts = MapCallOptions::default()
        .maybe_search(params.search)
        .with_include_paths(params.include_paths)
        .with_exclude_paths(params.exclude_paths)
        .with_limit(params.limit.unwrap_or(100).clamp(1, 500))
        .with_paid(if params.no_paid { PaidMode::Disabled } else { PaidMode::Allowed });
    opts.include_subdomains = params.include_subdomains.unwrap_or(false);
    opts.ignore_query_params = params.ignore_query_params.unwrap_or(true);
    match client.map(&params.url, opts).await {
        Ok(result) => {
            let title = format!("map: {}", result.url);
            let output = MapToolOutput::from(result.clone());
            let mut structured = serde_json::to_value(&output).unwrap_or(Value::Null);
            let (artifact_uri, artifact_link) =
                record_artifact_block(artifacts, "map", title, &mut structured);
            let text = render_map_markdown(&result, artifact_uri.as_deref());
            let mut blocks = vec![ContentBlock::text(text)];
            if let Some(link) = artifact_link {
                blocks.push(link);
            }
            structured_success_with_blocks(blocks, structured)
        }
        Err(err) => tool_error("map_failed", &err.to_string()),
    }
}

pub(crate) async fn run_crawl_tool(
    client: &LookupClient,
    artifacts: &SessionArtifactStore,
    params: CrawlToolParams,
    progress: Option<ProgressReporter>,
) -> CallToolResult {
    let mut opts = CrawlCallOptions::default()
        .maybe_max_pages(params.max_pages)
        .maybe_max_depth(params.max_depth)
        .maybe_concurrency(params.concurrency)
        .maybe_child_prefix_only(params.child_prefix_only)
        .maybe_ignore_query_params(params.ignore_query_params)
        .with_paid(if params.no_paid { PaidMode::Disabled } else { PaidMode::Allowed })
        .with_cache_policy(if params.refresh { CachePolicy::Refresh } else { CachePolicy::Normal });
    opts.include_subdomains = params.include_subdomains.unwrap_or(false);

    let crawl_res = if let Some(reporter) = progress {
        let (tx, mut rx) = mpsc::channel::<CrawlProgress>(64);
        let forwarder = tokio::spawn(async move {
            while let Some(update) = rx.recv().await {
                let detail = update.last_url.map_or_else(
                    || {
                        format!(
                            "crawled {} pages ({} failed)",
                            update.fetched_pages, update.failed_pages
                        )
                    },
                    |url| {
                        format!(
                            "crawled {} pages ({} failed): {url}",
                            update.fetched_pages, update.failed_pages
                        )
                    },
                );
                reporter
                    .report(update.completed, update.total, detail)
                    .await;
            }
        });
        let outcome = client
            .crawl_with_progress(&params.url, opts, Some(&tx))
            .await;
        drop(tx);
        let _ = forwarder.await;
        outcome
    } else {
        client.crawl(&params.url, opts).await
    };

    match crawl_res {
        Ok(result) => {
            let title = format!("crawl: {}", result.seed_url);
            let output = CrawlToolOutput::from(result.clone());
            let mut structured = serde_json::to_value(&output).unwrap_or(Value::Null);
            let (artifact_uri, artifact_link) =
                record_artifact_block(artifacts, "crawl", title, &mut structured);
            let text = render_crawl_markdown(&result, artifact_uri.as_deref());
            let mut blocks = vec![ContentBlock::text(text)];
            if let Some(link) = artifact_link {
                blocks.push(link);
            }
            structured_success_with_blocks(blocks, structured)
        }
        Err(err) => tool_error("crawl_failed", &err.to_string()),
    }
}
