//! MCP `map` and `crawl` tool schemas and handlers (`LKP-014`).

use std::fmt::Write as _;

use lookup_core::cache::{CachePolicy, PaidMode};
use lookup_core::client::{CrawlCallOptions, LookupClient, MapCallOptions};
use rmcp::model::CallToolResult;
use rmcp::schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;

use crate::{structured_success, tool_error};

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

pub(crate) async fn run_map_tool(client: &LookupClient, params: MapToolParams) -> CallToolResult {
    let opts = MapCallOptions {
        search: params.search,
        include_paths: params.include_paths,
        exclude_paths: params.exclude_paths,
        include_subdomains: params.include_subdomains.unwrap_or(false),
        ignore_query_params: params.ignore_query_params.unwrap_or(true),
        limit: params.limit.unwrap_or(100).clamp(1, 500),
        timeout: None,
        paid: if params.no_paid {
            PaidMode::Disabled
        } else {
            PaidMode::Allowed
        },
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
        paid: if params.no_paid {
            PaidMode::Disabled
        } else {
            PaidMode::Allowed
        },
        cache_policy: if params.refresh {
            CachePolicy::Refresh
        } else {
            CachePolicy::Normal
        },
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
