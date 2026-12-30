//! MCP `docs` tool parameters and execution handler.

use std::time::Duration;

use lookup_core::{
    cache::{CachePolicy, PaidMode},
    client::{DocsCallOptions, LookupClient},
    config::{DocsProvider, MAX_INDEX_LIMIT},
    docs::{AlexandriaDocTool, DocsQuery},
};
use rmcp::{
    ErrorData as McpError,
    model::{CallToolResult, ContentBlock},
    schemars::JsonSchema,
};
use serde::Deserialize;
use serde_json::Value;

use crate::{
    record_artifact_block, render::render_docs_markdown, schema::DocsToolOutput,
    store::SessionArtifactStore, structured_success_with_blocks, tool_error,
};

/// Input parameters for the MCP `docs` tool.
#[derive(Clone, Debug, Default, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
#[serde(deny_unknown_fields)]
pub struct DocsToolParams {
    /// Library name, Rust crate name, Context7 ID (`/org/lib`), or GitHub
    /// repository (`owner/repo`).
    pub query: String,
    /// Optional symbol, API, or question focus within the documentation.
    #[serde(default)]
    pub topic: Option<String>,
    /// Optional pinned library or crate version.
    #[serde(default)]
    pub version: Option<String>,
    /// Optional catalogued Firecrawl Alexandria tool executed via
    /// `POST /scrape` (`devdocs`, `docs-rs`, `pkg-go-dev`, `github-releases`).
    #[serde(default)]
    pub alexandria_tool: Option<String>,
    /// Maximum hits to return (`1..=30`, default `[docs].default_limit`).
    #[serde(default)]
    pub limit: Option<u64>,
    /// Explicit documentation provider (`context7`, `docs-rs`, `deepwiki`,
    /// `alexandria`).
    #[serde(default)]
    pub provider: Option<String>,
    /// Request timeout in seconds (`1..=45`).
    #[serde(default)]
    pub timeout_secs: Option<u64>,
    /// Disable paid providers (skips Firecrawl `alexandria`).
    #[serde(default)]
    pub no_paid: bool,
    /// Bypass fresh cache reads.
    #[serde(default)]
    pub refresh: bool,
}

pub(crate) async fn run_docs_tool(
    client: &LookupClient,
    artifacts: &SessionArtifactStore,
    params: DocsToolParams,
) -> Result<CallToolResult, McpError> {
    let provider = match params.provider.as_deref() {
        Some(raw) => Some(
            raw.parse::<DocsProvider>()
                .map_err(|err| McpError::invalid_params(err.to_string(), None))?,
        ),
        None => None,
    };
    let alexandria_tool = match params.alexandria_tool.as_deref() {
        Some(raw) => Some(
            raw.parse::<AlexandriaDocTool>()
                .map_err(|err| McpError::invalid_params(err.to_string(), None))?,
        ),
        None => None,
    };
    let limit = params
        .limit
        .unwrap_or_else(|| client.config().docs.default_limit)
        .clamp(1, MAX_INDEX_LIMIT);
    let query = DocsQuery::new(params.query)
        .maybe_topic(params.topic)
        .maybe_version(params.version)
        .maybe_alexandria_tool(alexandria_tool)
        .with_limit(limit)
        .with_timeout(params.timeout_secs.map_or_else(
            || client.config().http.timeout,
            |s| Duration::from_secs(s.clamp(1, 45)),
        ));

    let opts = DocsCallOptions {
        query,
        provider,
        paid: if params.no_paid { PaidMode::Disabled } else { PaidMode::Allowed },
        cache_policy: if params.refresh { CachePolicy::Refresh } else { CachePolicy::Normal },
    };

    match client.docs(opts).await {
        Ok(result) => {
            let title = format!("docs ({}): {}", result.method, result.query);
            let output = DocsToolOutput::from(result.clone());
            let mut structured = serde_json::to_value(&output).unwrap_or(Value::Null);
            let (artifact_uri, artifact_link) =
                record_artifact_block(artifacts, "docs", title, &mut structured);
            let text = render_docs_markdown(&result, artifact_uri.as_deref());
            let mut blocks = vec![ContentBlock::text(text)];
            if let Some(link) = artifact_link {
                blocks.push(link);
            }
            Ok(structured_success_with_blocks(blocks, structured))
        }
        Err(err) => Ok(tool_error("docs_failed", &err.to_string())),
    }
}
