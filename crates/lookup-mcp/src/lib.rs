//! Model Context Protocol (MCP) server over [`lookup_core`] (`LKP-011`).
//!
//! Serves `fetch` (paginated with a bounded LRU [`SessionPageStore`] and
//! `lookup-page://<id>` resources), `search`, and `answer` over stdio via
//! [`rmcp`], returning both clean Markdown text and typed `structuredContent`.

pub mod store;
pub mod tools;

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;
use std::{error, fmt, future};

use lookup_core::cache::{CachePolicy, PaidMode};
use lookup_core::client::{AnswerCallOptions, FetchCallOptions, LookupClient, SearchCallOptions};
use lookup_core::config::{AnswerProvider, ExaSearchMode, PaidFetchProvider, SearchProvider};
use rmcp::handler::server::common::schema_for_type;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
    ListResourcesResult, ListToolsResult, PaginatedRequestParams, ReadResourceRequestParams,
    ReadResourceResponse, ReadResourceResult, Resource, ResourceContents, ServerCapabilities,
    ServerConfig, Tool,
};
use rmcp::schemars::JsonSchema;
use rmcp::service::{RequestContext, RoleServer};
use rmcp::{ErrorData as McpError, ServerHandler, ServiceExt as _, transport};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

pub use self::store::{PageSlice, SessionPageStore, StoredPage};
pub use self::tools::{CrawlToolParams, MapToolParams};

/// Error returned while running [`serve_stdio`].
#[derive(Debug)]
pub struct McpServeError(String);

impl fmt::Display for McpServeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl error::Error for McpServeError {}

/// Input parameters for the MCP `fetch` tool.
#[derive(Clone, Debug, Default, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
#[serde(deny_unknown_fields)]
pub struct FetchToolParams {
    /// Target HTTP(S) URL to fetch (provide either `url` or `page_id`).
    #[serde(default)]
    pub url: Option<String>,
    /// Existing `lookup-page://<id>` or page ID from an earlier `fetch` call
    /// to read a later slice without refetching.
    #[serde(default)]
    pub page_id: Option<String>,
    /// Starting character offset for pagination (default 0).
    #[serde(default)]
    pub offset: Option<usize>,
    /// Maximum characters to return (clamped to `[mcp].max_read_chars`).
    #[serde(default)]
    pub length: Option<usize>,
    /// Optional explicit paid provider (`exa`, `perplexity`, `firecrawl`).
    #[serde(default)]
    pub provider: Option<String>,
    /// Disable paid fallback steps.
    #[serde(default)]
    pub no_paid: bool,
    /// Bypass fresh cache reads and fetch upstream again.
    #[serde(default)]
    pub refresh: bool,
    /// Request timeout in seconds (1 to 45).
    #[serde(default)]
    pub timeout_secs: Option<u64>,
}

/// Input parameters for the MCP `search` tool.
#[derive(Clone, Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
#[serde(deny_unknown_fields)]
pub struct SearchToolParams {
    /// Search query string.
    pub query: String,
    /// Maximum hits to return (1 to 20, default 10).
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
    /// Exa search type (`lite`, `auto`, `deep`).
    #[serde(default, rename = "type")]
    pub search_type: Option<String>,
    /// Exa Decisions yes/no questions (`QUESTION` or `NAME=QUESTION`).
    #[serde(default)]
    pub decisions: Vec<String>,
    /// Optional explicit search provider (`exa`, `perplexity`, `duckduckgo`).
    #[serde(default)]
    pub provider: Option<String>,
    /// Disable paid search providers.
    #[serde(default)]
    pub no_paid: bool,
    /// Bypass fresh cache reads.
    #[serde(default)]
    pub refresh: bool,
}

/// Input parameters for the MCP `answer` tool.
#[derive(Clone, Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
#[serde(deny_unknown_fields)]
pub struct AnswerToolParams {
    /// Natural-language question to answer with web citations.
    pub question: String,
    /// Optional explicit answer provider (`perplexity`, `exa`).
    #[serde(default)]
    pub provider: Option<String>,
    /// Disable paid providers.
    #[serde(default)]
    pub no_paid: bool,
    /// Bypass fresh cache reads.
    #[serde(default)]
    pub refresh: bool,
}

/// MCP server backed by [`LookupClient`] and a bounded [`SessionPageStore`].
#[derive(Clone, Debug)]
pub struct LookupMcpServer {
    client: LookupClient,
    pages: Arc<SessionPageStore>,
    enabled_tools: Arc<HashSet<String>>,
}

impl LookupMcpServer {
    /// Constructs a new MCP server applying `[mcp]` limits and tool allowlist
    /// from `client.config()`.
    #[must_use]
    pub fn new(client: LookupClient) -> Self {
        let mcp = &client.config().mcp;
        let pages = Arc::new(SessionPageStore::new(
            mcp.max_session_pages,
            mcp.max_session_bytes,
        ));
        let enabled_tools = Arc::new(mcp.tools.iter().cloned().collect());
        Self {
            client,
            pages,
            enabled_tools,
        }
    }

    /// Returns the bounded session page store (useful for inspecting retained
    /// resources in tests).
    #[must_use]
    pub fn pages(&self) -> &SessionPageStore {
        &self.pages
    }

    /// Returns the enabled tool definitions according to `[mcp].tools`.
    #[must_use]
    pub fn advertised_tools(&self) -> Vec<Tool> {
        let mut tools = Vec::new();
        if self.enabled_tools.contains("fetch") {
            tools.push(Tool::new(
                "fetch",
                "Fetch a URL through free-first steps (then optional paid fallbacks), store the full page in the session LRU store, and return a paginated Markdown slice plus a lookup-page:// resource URI.",
                schema_for_type::<FetchToolParams>(),
            ));
        }
        if self.enabled_tools.contains("search") {
            tools.push(Tool::new(
                "search",
                "Search the web using Exa (lite/auto/deep + decisions), Perplexity (fast/web), or DuckDuckGo fallback, returning ranked hits, notes, and warnings.",
                schema_for_type::<SearchToolParams>(),
            ));
        }
        if self.enabled_tools.contains("answer") {
            tools.push(Tool::new(
                "answer",
                "Synthesize a cited answer to a factual question via Perplexity Agent or Exa /answer.",
                schema_for_type::<AnswerToolParams>(),
            ));
        }
        if self.enabled_tools.contains("map") {
            tools.push(Tool::new(
                "map",
                "Discover candidate URLs on a site from llms.txt, sitemap.xml, and 1-hop HTML links (with optional Firecrawl /v2/map fallback).",
                schema_for_type::<MapToolParams>(),
            ));
        }
        if self.enabled_tools.contains("crawl") {
            tools.push(Tool::new(
                "crawl",
                "Fetch a seed URL and bounded child pages (capped by max_pages, max_depth, child_prefix_only, and concurrency) through the free-first fetch pipeline.",
                schema_for_type::<CrawlToolParams>(),
            ));
        }
        tools
    }

    /// Executes the MCP `fetch` tool.
    ///
    /// # Errors
    ///
    /// Returns [`McpError`] only on invalid parameters; upstream fetch failures
    /// are returned as tool-level `CallToolResult::error`.
    pub async fn execute_fetch(&self, params: FetchToolParams) -> Result<CallToolResult, McpError> {
        let mcp = &self.client.config().mcp;
        let length = params
            .length
            .unwrap_or(mcp.default_read_chars)
            .clamp(1, mcp.max_read_chars);
        let offset = params.offset.unwrap_or(0);

        let stored = if let Some(page_id) = params.page_id.as_deref() {
            let Some(found) = self.pages.get(page_id) else {
                return Ok(tool_error(
                    "page_not_found",
                    &format!(
                        "page `{page_id}` is no longer in the session store; fetch the URL again"
                    ),
                ));
            };
            found
        } else {
            let Some(url) = params.url.as_deref().filter(|u| !u.trim().is_empty()) else {
                return Err(McpError::invalid_params(
                    "provide either `url` or `page_id`",
                    None,
                ));
            };
            let provider = match params.provider.as_deref() {
                Some(raw) => Some(
                    raw.parse::<PaidFetchProvider>()
                        .map_err(|err| McpError::invalid_params(err.to_string(), None))?,
                ),
                None => None,
            };
            let call_opts = FetchCallOptions {
                timeout: params
                    .timeout_secs
                    .map(|s| Duration::from_secs(s.clamp(1, 45))),
                provider,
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
            match self.client.fetch(url, call_opts).await {
                Ok(result) => self.pages.insert(result),
                Err(err) => return Ok(tool_error("fetch_failed", &err.to_string())),
            }
        };

        let slice = SessionPageStore::slice_body(&stored.result.body, offset, length);
        let payload = FetchToolOutput {
            page_id: stored.retained.then_some(stored.id),
            resource_uri: stored.retained.then_some(stored.uri),
            url: stored.result.url,
            final_url: stored.result.final_url,
            content_type: stored.result.content_type,
            method: stored.result.method,
            truncated: stored.result.truncated,
            notes: stored.result.notes,
            offset: slice.offset,
            total_chars: slice.total_chars,
            next_offset: slice.next_offset,
            body: slice.text,
        };
        let mut header_lines = vec![
            format!("url: {}", payload.final_url),
            format!("method: {}", payload.method),
        ];
        if let Some(uri) = &payload.resource_uri {
            header_lines.push(format!("resource: {uri}"));
        }
        if !payload.notes.is_empty() {
            header_lines.push(format!("notes: {}", payload.notes.join("; ")));
        }
        if let Some(next) = payload.next_offset {
            if let Some(id) = &payload.page_id {
                header_lines.push(format!(
                    r#"continuation: call fetch with page_id="{id}" offset={next}"#
                ));
            } else {
                header_lines.push(format!(
                    r#"continuation: call fetch with url="{}" offset={next}"#,
                    payload.final_url
                ));
            }
        }
        header_lines.push(String::new());
        header_lines.push(payload.body.clone());
        Ok(structured_success(
            header_lines.join("\n"),
            serde_json::to_value(&payload).unwrap_or(Value::Null),
        ))
    }

    /// Executes the MCP `search` tool.
    ///
    /// # Errors
    ///
    /// Returns [`McpError`] on invalid enum parameters.
    pub async fn execute_search(
        &self,
        params: SearchToolParams,
    ) -> Result<CallToolResult, McpError> {
        let provider = match params.provider.as_deref() {
            Some(raw) => Some(
                raw.parse::<SearchProvider>()
                    .map_err(|err| McpError::invalid_params(err.to_string(), None))?,
            ),
            None => None,
        };
        let search_type = match params.search_type.as_deref() {
            Some(raw) => Some(
                raw.parse::<ExaSearchMode>()
                    .map_err(|err| McpError::invalid_params(err.to_string(), None))?,
            ),
            None => None,
        };
        let mut opts = SearchCallOptions::new(params.query);
        opts.limit = params.limit.unwrap_or(10).clamp(1, 20);
        opts.include_domains = params.include_domains;
        opts.exclude_domains = params.exclude_domains;
        opts.since = params.since;
        opts.search_type = search_type;
        opts.decisions = params.decisions;
        opts.provider = provider;
        opts.paid = if params.no_paid {
            PaidMode::Disabled
        } else {
            PaidMode::Allowed
        };
        opts.cache_policy = if params.refresh {
            CachePolicy::Refresh
        } else {
            CachePolicy::Normal
        };

        match self.client.search(opts).await {
            Ok(result) => {
                let mut lines = vec![format!(
                    "method: {} ({} results)",
                    result.method,
                    result.results.len()
                )];
                for (idx, hit) in result.results.iter().enumerate() {
                    lines.push(format!("{}. {} — {}", idx + 1, hit.title, hit.url));
                    if !hit.snippet.trim().is_empty() {
                        lines.push(format!("   {}", hit.snippet.trim()));
                    }
                }
                let structured = serde_json::to_value(&result).unwrap_or(Value::Null);
                Ok(structured_success(lines.join("\n"), structured))
            }
            Err(err) => Ok(tool_error("search_failed", &err.to_string())),
        }
    }

    /// Executes the MCP `answer` tool.
    ///
    /// # Errors
    ///
    /// Returns [`McpError`] on invalid provider names.
    pub async fn execute_answer(
        &self,
        params: AnswerToolParams,
    ) -> Result<CallToolResult, McpError> {
        let provider = match params.provider.as_deref() {
            Some(raw) => Some(
                raw.parse::<AnswerProvider>()
                    .map_err(|err| McpError::invalid_params(err.to_string(), None))?,
            ),
            None => None,
        };
        let mut opts = AnswerCallOptions::new(params.question);
        opts.provider = provider;
        opts.paid = if params.no_paid {
            PaidMode::Disabled
        } else {
            PaidMode::Allowed
        };
        opts.cache_policy = if params.refresh {
            CachePolicy::Refresh
        } else {
            CachePolicy::Normal
        };

        match self.client.answer(opts).await {
            Ok(result) => {
                let mut lines = vec![
                    format!("method: {}", result.method),
                    String::new(),
                    result.answer.clone(),
                ];
                if !result.sources.is_empty() {
                    lines.push(String::new());
                    lines.push("## Sources".to_owned());
                    for (idx, src) in result.sources.iter().enumerate() {
                        lines.push(format!("{}. {} — {}", idx + 1, src.title, src.url));
                    }
                }
                let structured = serde_json::to_value(&result).unwrap_or(Value::Null);
                Ok(structured_success(lines.join("\n"), structured))
            }
            Err(err) => Ok(tool_error("answer_failed", &err.to_string())),
        }
    }

    /// Executes the MCP `map` tool.
    pub async fn execute_map(&self, params: MapToolParams) -> CallToolResult {
        tools::run_map_tool(&self.client, params).await
    }

    /// Executes the MCP `crawl` tool.
    pub async fn execute_crawl(&self, params: CrawlToolParams) -> CallToolResult {
        tools::run_crawl_tool(&self.client, params).await
    }
}

#[derive(Serialize)]
struct FetchToolOutput {
    #[serde(skip_serializing_if = "Option::is_none")]
    page_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    resource_uri: Option<String>,
    url: String,
    final_url: String,
    content_type: String,
    method: String,
    truncated: bool,
    notes: Vec<String>,
    offset: usize,
    total_chars: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    next_offset: Option<usize>,
    body: String,
}

pub(crate) fn structured_success(text: String, structured: Value) -> CallToolResult {
    let mut res = CallToolResult::success(vec![ContentBlock::text(text)]);
    res.structured_content = Some(structured);
    res
}

pub(crate) fn tool_error(code: &str, message: &str) -> CallToolResult {
    let mut res = CallToolResult::error(vec![ContentBlock::text(format!("{code}: {message}"))]);
    res.structured_content = Some(json!({ "error": code, "message": message }));
    res
}

fn decode_args<T: for<'de> Deserialize<'de>>(
    args: Option<Map<String, Value>>,
) -> Result<T, McpError> {
    let value = Value::Object(args.unwrap_or_default());
    serde_json::from_value(value).map_err(|err| McpError::invalid_params(err.to_string(), None))
}

impl ServerHandler for LookupMcpServer {
    fn get_info(&self) -> ServerConfig {
        let caps = ServerCapabilities::builder()
            .enable_tools()
            .enable_resources()
            .build();
        ServerConfig::new(caps)
            .with_server_info(Implementation::new("lookup", env!("CARGO_PKG_VERSION")))
            .with_instructions(
                "Free-first web fetch, search, and cited answer server. Use `search` to find sources, `fetch` to read pages (with `page_id` + `offset` pagination or `lookup-page://<id>` resources), and `answer` for narrow cited questions.",
            )
    }

    fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> impl Future<Output = Result<ListToolsResult, McpError>> + Send + '_ {
        future::ready(Ok(ListToolsResult::with_all_items(self.advertised_tools())))
    }

    fn get_tool(&self, name: &str) -> Option<Tool> {
        self.advertised_tools()
            .into_iter()
            .find(|tool| tool.name == name)
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        let name = request.name.as_ref();
        if !self.enabled_tools.contains(name) {
            return Err(McpError::invalid_params(
                format!("tool `{name}` is not enabled in `[mcp].tools`"),
                None,
            ));
        }
        let result = match name {
            "fetch" => self.execute_fetch(decode_args(request.arguments)?).await?,
            "search" => self.execute_search(decode_args(request.arguments)?).await?,
            "answer" => self.execute_answer(decode_args(request.arguments)?).await?,
            "map" => self.execute_map(decode_args(request.arguments)?).await,
            "crawl" => self.execute_crawl(decode_args(request.arguments)?).await,
            other => {
                return Err(McpError::invalid_params(
                    format!("unknown tool `{other}`"),
                    None,
                ));
            }
        };
        Ok(CallToolResponse::from(result))
    }

    fn list_resources(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> impl Future<Output = Result<ListResourcesResult, McpError>> + Send + '_ {
        let items = self
            .pages
            .list()
            .into_iter()
            .map(|page| {
                let mut res = Resource::new(page.uri, page.id);
                res.title = Some(page.result.final_url);
                res.mime_type = Some("text/markdown".to_owned());
                res.size = u64::try_from(page.result.body.len()).ok();
                res
            })
            .collect();
        future::ready(Ok(ListResourcesResult::with_all_items(items)))
    }

    fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> impl Future<Output = Result<ReadResourceResponse, McpError>> + Send + '_ {
        let Some(page) = self.pages.get(&request.uri) else {
            return future::ready(Err(McpError::resource_not_found(
                format!("unknown page resource `{}`", request.uri),
                None,
            )));
        };
        let contents =
            ResourceContents::text(page.result.body, page.uri).with_mime_type("text/markdown");
        future::ready(Ok(ReadResourceResponse::from(ReadResourceResult::new(
            vec![contents],
        ))))
    }
}

/// Serves [`LookupMcpServer`] over process stdin/stdout until the MCP peer
/// closes the stream.
///
/// # Errors
///
/// Returns [`McpServeError`] if the stdio transport or MCP service fails.
pub async fn serve_stdio(client: LookupClient) -> Result<(), McpServeError> {
    let server = LookupMcpServer::new(client);
    let service = server
        .serve(transport::stdio())
        .await
        .map_err(|err| McpServeError(format!("failed to start MCP server: {err}")))?;
    service
        .waiting()
        .await
        .map_err(|err| McpServeError(format!("MCP server failed: {err}")))?;
    Ok(())
}
