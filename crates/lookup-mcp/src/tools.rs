//! MCP `synthesize`, batch `fetch`, `map`, and `crawl` tool schemas and
//! handlers (`LKP-014`, `LKP-016`).

use std::fmt::Write as _;
use std::sync::Arc;

use lookup_core::cache::{CachePolicy, PaidMode};
use lookup_core::client::{
    CrawlCallOptions, FetchCallOptions, LookupClient, MapCallOptions, SynthesizeCallOptions,
};
use lookup_core::config::ExaSearchMode;
use lookup_core::fetch::FetchResult;
use rmcp::ErrorData as McpError;
use rmcp::model::{CallToolResult, ContentBlock};
use rmcp::schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

use crate::render::{page_resource, render_batch_fetch_markdown, render_search_markdown};
use crate::store::SessionPageStore;
use crate::{FetchToolOutput, structured_success, structured_success_with_blocks, tool_error};

/// Maximum URLs accepted in one batch `fetch` (`urls: [...]`) call.
pub const MAX_BATCH_FETCH_URLS: usize = 20;

/// Maximum concurrent upstream fetches executed by one batch `fetch` call.
const MAX_BATCH_FETCH_CONCURRENCY: usize = 8;

/// Input parameters for the MCP `synthesize` tool.
#[derive(Clone, Debug, Deserialize, JsonSchema)]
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
    /// Exa search type (`deep` default, or `auto`; `lite` is rejected).
    #[serde(default, rename = "type")]
    pub search_type: Option<String>,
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

/// One entry in a batch `fetch` (`urls: [...]`) structured result.
#[derive(Serialize)]
#[serde(tag = "status", rename_all = "lowercase")]
pub(crate) enum BatchFetchItem {
    /// Page fetched and sliced cleanly.
    Page(Box<FetchToolOutput>),
    /// Per-URL fetch failure.
    Error {
        /// Original requested URL.
        url: String,
        /// Human-readable error message.
        error: String,
    },
}

pub(crate) async fn run_batch_fetch(
    client: &LookupClient,
    pages: &SessionPageStore,
    urls: Vec<String>,
    call_opts: FetchCallOptions,
    offset: usize,
    length: usize,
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
                return (idx, Err("batch fetch worker cancelled".to_owned()));
            };
            let outcome = sdk
                .fetch(&target, opts)
                .await
                .map_err(|err| err.to_string());
            (idx, outcome)
        });
    }

    let mut slots: Vec<Option<Result<FetchResult, String>>> = vec![None; urls.len()];
    while let Some(joined) = set.join_next().await {
        if let Ok((idx, outcome)) = joined
            && let Some(slot) = slots.get_mut(idx)
        {
            *slot = Some(outcome);
        }
    }

    let mut items = Vec::with_capacity(urls.len());
    let mut resource_links = Vec::new();
    let mut succeeded = 0usize;
    for (url, slot) in urls.into_iter().zip(slots) {
        let outcome =
            slot.unwrap_or_else(|| Err("batch fetch worker terminated unexpectedly".to_owned()));
        match outcome {
            Ok(result) => {
                succeeded += 1;
                let stored = pages.insert(result);
                if stored.retained {
                    resource_links.push(ContentBlock::resource_link(page_resource(&stored)));
                }
                let output = FetchToolOutput::from_stored(stored, offset, length);
                items.push(BatchFetchItem::Page(Box::new(output)));
            }
            Err(error) => items.push(BatchFetchItem::Error { url, error }),
        }
    }

    let text = render_batch_fetch_markdown(&items);
    let structured = json!({
        "succeeded": succeeded,
        "failed": items.len().saturating_sub(succeeded),
        "results": items,
    });
    let mut blocks = Vec::with_capacity(1 + resource_links.len());
    blocks.push(ContentBlock::text(text));
    blocks.extend(resource_links);
    if succeeded == 0 {
        let mut res = CallToolResult::error(blocks);
        res.structured_content = Some(structured);
        Ok(res)
    } else {
        Ok(structured_success_with_blocks(blocks, structured))
    }
}

pub(crate) async fn run_synthesize_tool(
    client: &LookupClient,
    params: SynthesizeToolParams,
) -> Result<CallToolResult, McpError> {
    let search_type = match params.search_type.as_deref() {
        Some(raw) => raw
            .parse::<ExaSearchMode>()
            .map_err(|err| McpError::invalid_params(err.to_string(), None))?,
        None => ExaSearchMode::Deep,
    };
    let mut opts = SynthesizeCallOptions::new(params.query);
    opts.limit = params.limit.unwrap_or(10).clamp(1, 20);
    opts.include_domains = params.include_domains;
    opts.exclude_domains = params.exclude_domains;
    opts.since = params.since;
    opts.search_type = search_type;
    opts.decisions = params.decisions;
    opts.paid = if params.no_paid { PaidMode::Disabled } else { PaidMode::Allowed };
    opts.cache_policy = if params.refresh { CachePolicy::Refresh } else { CachePolicy::Normal };

    match client.synthesize(opts).await {
        Ok(result) => {
            let text = render_search_markdown(&result);
            let structured = serde_json::to_value(&result).unwrap_or(Value::Null);
            Ok(structured_success(text, structured))
        }
        Err(err) => Ok(tool_error("synthesize_failed", &err.to_string())),
    }
}

pub(crate) async fn run_map_tool(client: &LookupClient, params: MapToolParams) -> CallToolResult {
    let opts = MapCallOptions {
        search: params.search,
        include_paths: params.include_paths,
        exclude_paths: params.exclude_paths,
        include_subdomains: params.include_subdomains.unwrap_or(false),
        ignore_query_params: params.ignore_query_params.unwrap_or(true),
        limit: params.limit.unwrap_or(100).clamp(1, 500),
        timeout: None,
        paid: if params.no_paid { PaidMode::Disabled } else { PaidMode::Allowed },
    };
    match client.map(&params.url, opts).await {
        Ok(result) => {
            let mut lines = vec![format!(
                "method: {} ({} urls)",
                result.method,
                result.links.len()
            )];
            if !result.notes.is_empty() {
                lines.push(format!("notes: {}", result.notes.join("; ")));
            }
            for (idx, link) in result.links.iter().enumerate() {
                match link.title.as_deref() {
                    Some(title) => lines.push(format!(
                        "{}. {} — {} ({})",
                        idx + 1,
                        title,
                        link.url,
                        link.source
                    )),
                    None => lines.push(format!("{}. {} ({})", idx + 1, link.url, link.source)),
                }
            }
            let structured = serde_json::to_value(&result).unwrap_or(Value::Null);
            structured_success(lines.join("\n"), structured)
        }
        Err(err) => tool_error("map_failed", &err.to_string()),
    }
}

pub(crate) async fn run_crawl_tool(
    client: &LookupClient,
    params: CrawlToolParams,
) -> CallToolResult {
    let opts = CrawlCallOptions {
        max_pages: params.max_pages,
        max_depth: params.max_depth,
        concurrency: params.concurrency,
        child_prefix_only: params.child_prefix_only,
        ignore_query_params: params.ignore_query_params,
        include_subdomains: params.include_subdomains.unwrap_or(false),
        provider: None,
        timeout: None,
        paid: if params.no_paid { PaidMode::Disabled } else { PaidMode::Allowed },
        cache_policy: if params.refresh { CachePolicy::Refresh } else { CachePolicy::Normal },
    };
    match client.crawl(&params.url, opts).await {
        Ok(result) => {
            let mut out = String::new();
            let _ = writeln!(
                out,
                "seed: {} ({} pages fetched, {} failed)",
                result.seed_url,
                result.pages.len(),
                result.failed_pages
            );
            for (idx, page) in result.pages.iter().enumerate() {
                out.push('\n');
                let _ = writeln!(
                    out,
                    "## Page {} (depth {}, {}): {}",
                    idx + 1,
                    page.depth,
                    page.method,
                    page.final_url,
                );
                out.push('\n');
                out.push_str(&page.body);
                out.push('\n');
            }
            let structured = serde_json::to_value(&result).unwrap_or(Value::Null);
            structured_success(out, structured)
        }
        Err(err) => tool_error("crawl_failed", &err.to_string()),
    }
}
