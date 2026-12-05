//! Model Context Protocol (MCP) server over [`lookup_core`] (`LKP-011`,
//! `LKP-016`).
//!
//! Serves `fetch` (single URL, batch `urls`, `offset`/`until` pagination,
//! bounded LRU [`SessionPageStore`], and `lookup-page://<id>` `resource_link`
//! content blocks), `search`, `synthesize`, `answer`, `map`, and `crawl` over
//! stdio via [`rmcp`], returning clean Markdown text and typed
//! `structuredContent`.

pub mod decide;
pub mod render;
pub mod store;
pub mod tools;

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;
use std::time::Duration;
use std::{error, fmt, future};

use lookup_core::cache::{CachePolicy, PaidMode};
use lookup_core::client::{
    AnswerCallOptions, DecideCallOptions, FetchCallOptions, LookupClient, SearchCallOptions,
};
use lookup_core::config::{
    AnswerProvider, DecideProvider, ExaSearchMode, PaidFetchProvider, SearchProvider,
};
use lookup_core::decisions::{DecisionAnswer, parse_decision_specs};
use rmcp::handler::server::common::schema_for_type;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
    ListResourcesResult, ListToolsResult, PaginatedRequestParams, ReadResourceRequestParams,
    ReadResourceResponse, ReadResourceResult, ResourceContents, ServerCapabilities, ServerConfig,
    Tool,
};
use rmcp::schemars::JsonSchema;
use rmcp::service::{RequestContext, RoleServer};
use rmcp::{ErrorData as McpError, ServerHandler, ServiceExt as _, transport};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

pub use self::decide::DecideToolParams;
use self::render::{
    page_resource, render_answer_markdown, render_fetch_markdown, render_search_markdown,
};
pub use self::store::{PageSlice, SessionPageStore, StoredPage};
pub use self::tools::{CrawlToolParams, MapToolParams, SynthesizeToolParams};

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
    /// Target HTTP(S) URL to fetch (provide one of `url`, `urls`, or
    /// `page_id`).
    #[serde(default)]
    pub url: Option<String>,
    /// Batch of HTTP(S) URLs to fetch concurrently with bounded concurrency
    /// (1 to 20 URLs; mutually exclusive with `url` and `page_id`).
    #[serde(default)]
    pub urls: Vec<String>,
    /// Existing `lookup-page://<id>` or page ID from an earlier `fetch` call
    /// to read a later slice without refetching.
    #[serde(default)]
    pub page_id: Option<String>,
    /// Starting character offset for pagination (default 0).
    #[serde(default)]
    pub offset: Option<usize>,
    /// Maximum characters to return (clamped to `[mcp].max_read_chars`;
    /// mutually exclusive with `until`).
    #[serde(default)]
    pub length: Option<usize>,
    /// Exclusive end character offset for range pagination (`until > offset`;
    /// mutually exclusive with `length`).
    #[serde(default)]
    pub until: Option<usize>,
    /// Optional query-focused highlight prompt forwarded to providers that
    /// return excerpts alongside full Markdown (such as Perplexity Context).
    #[serde(default)]
    pub highlights_query: Option<String>,
    /// Optional per-URL token budget for highlight extraction.
    #[serde(default)]
    pub highlights_max_tokens: Option<u64>,
    /// Optional post-fetch typed decision specs (`noul`, `choice`, `score`, or
    /// JSON) evaluated against the full page body in one batched call.
    #[serde(default)]
    pub decide: Vec<String>,
    /// Optional explicit decider provider (`typesafe`, `perplexity`) for
    /// `decide`.
    #[serde(default)]
    pub decide_provider: Option<String>,
    /// Optional explicit paid provider (`exa`, `perplexity`, `firecrawl`,
    /// `parallel`).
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
    /// Exa inline Decisions questions (`noul`, `choice`, `score`, or JSON).
    #[serde(default)]
    pub decisions: Vec<String>,
    /// Optional post-search typed decision specs evaluated over the returned
    /// hits via standalone decider providers (`typesafe`, `perplexity`).
    #[serde(default)]
    pub decide: Vec<String>,
    /// Optional explicit decider provider (`typesafe`, `perplexity`) for
    /// `decide`.
    #[serde(default)]
    pub decide_provider: Option<String>,
    /// Optional explicit search provider (`exa`, `perplexity`, `parallel`,
    /// `duckduckgo`).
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
                "Fetch one URL or a bounded batch of URLs through free-first steps (then optional paid fallbacks), store full pages in the session LRU store, and return paginated Markdown slices (offset/length or offset/until) plus lookup-page:// resource_link entries.",
                schema_for_type::<FetchToolParams>(),
            ));
        }
        if self.enabled_tools.contains("search") {
            tools.push(Tool::new(
                "search",
                "Search the web using Exa (lite/auto/deep + decisions), Perplexity (fast/web), or DuckDuckGo fallback, returning ranked hits, decisions, notes, and warnings.",
                schema_for_type::<SearchToolParams>(),
            ));
        }
        if self.enabled_tools.contains("synthesize") {
            tools.push(Tool::new(
                "synthesize",
                "Synthesize a grounded Markdown brief across Exa deep (or auto) search results, returning synthesis prose, field-level grounding citations, and supporting hits.",
                schema_for_type::<SynthesizeToolParams>(),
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
        if self.enabled_tools.contains("decide") {
            tools.push(Tool::new(
                "decide",
                "Evaluate typed System-1 decision questions (noul, choice, score) over inline state text or a retained lookup-page:// resource in one batched call with short-vs-long context routing and calibrated unsettled detection.",
                schema_for_type::<DecideToolParams>(),
            ));
        }
        tools
    }

    /// Executes the MCP `fetch` tool (single `url`, batch `urls`, or cached
    /// `page_id` slice).
    ///
    /// # Errors
    ///
    /// Returns [`McpError`] only on invalid parameters; upstream fetch failures
    /// are returned as tool-level `CallToolResult::error`.
    pub async fn execute_fetch(&self, params: FetchToolParams) -> Result<CallToolResult, McpError> {
        let mcp = &self.client.config().mcp;
        let offset = params.offset.unwrap_or(0);
        let length = SessionPageStore::resolve_slice_length(
            offset,
            params.length,
            params.until,
            mcp.default_read_chars,
            mcp.max_read_chars,
        )
        .map_err(|msg| McpError::invalid_params(msg, None))?;

        let has_url = params.url.as_deref().is_some_and(|u| !u.trim().is_empty());
        let has_urls = !params.urls.is_empty();
        let has_page = params
            .page_id
            .as_deref()
            .is_some_and(|id| !id.trim().is_empty());
        let modes = usize::from(has_url) + usize::from(has_urls) + usize::from(has_page);
        if modes != 1 {
            return Err(McpError::invalid_params(
                "provide exactly one of `url`, `urls`, or `page_id`",
                None,
            ));
        }

        if has_urls {
            let call_opts = build_fetch_call_opts(&params)?;
            return tools::run_batch_fetch(
                &self.client,
                &self.pages,
                params.urls,
                call_opts,
                offset,
                length,
            )
            .await;
        }

        let mut stored = if let Some(page_id) = params.page_id.as_deref() {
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
            let url = params.url.as_deref().unwrap_or_default();
            let call_opts = build_fetch_call_opts(&params)?;
            match self.client.fetch(url, call_opts).await {
                Ok(result) => self.pages.insert(result),
                Err(err) => return Ok(tool_error("fetch_failed", &err.to_string())),
            }
        };
        if has_page
            && !params.decide.is_empty()
            && let Some(err_res) = self.apply_page_decisions(&params, &mut stored).await?
        {
            return Ok(err_res);
        }

        let resource_link = stored
            .retained
            .then(|| ContentBlock::resource_link(page_resource(&stored)));
        let payload = FetchToolOutput::from_stored(stored, offset, length);
        let text = render_fetch_markdown(&payload);
        let mut blocks = vec![ContentBlock::text(text)];
        if let Some(link) = resource_link {
            blocks.push(link);
        }
        Ok(structured_success_with_blocks(
            blocks,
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
        let decide_provider = parse_optional_decide_provider(params.decide_provider.as_deref())?;
        let mut opts = SearchCallOptions::new(params.query);
        opts.limit = params.limit.unwrap_or(10).clamp(1, 20);
        opts.include_domains = params.include_domains;
        opts.exclude_domains = params.exclude_domains;
        opts.since = params.since;
        opts.search_type = search_type;
        opts.decisions = params.decisions;
        opts.decide = params.decide;
        opts.decide_provider = decide_provider;
        opts.provider = provider;
        opts.paid = if params.no_paid { PaidMode::Disabled } else { PaidMode::Allowed };
        opts.cache_policy = if params.refresh { CachePolicy::Refresh } else { CachePolicy::Normal };

        match self.client.search(opts).await {
            Ok(result) => {
                let text = render_search_markdown(&result);
                let structured = serde_json::to_value(&result).unwrap_or(Value::Null);
                Ok(structured_success(text, structured))
            }
            Err(err) => Ok(tool_error("search_failed", &err.to_string())),
        }
    }

    /// Executes the MCP `synthesize` tool.
    ///
    /// # Errors
    ///
    /// Returns [`McpError`] on invalid enum parameters.
    pub async fn execute_synthesize(
        &self,
        params: SynthesizeToolParams,
    ) -> Result<CallToolResult, McpError> {
        tools::run_synthesize_tool(&self.client, params).await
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
        opts.paid = if params.no_paid { PaidMode::Disabled } else { PaidMode::Allowed };
        opts.cache_policy = if params.refresh { CachePolicy::Refresh } else { CachePolicy::Normal };

        match self.client.answer(opts).await {
            Ok(result) => {
                let text = render_answer_markdown(&result);
                let structured = serde_json::to_value(&result).unwrap_or(Value::Null);
                Ok(structured_success(text, structured))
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

    /// Executes the MCP `decide` tool.
    ///
    /// # Errors
    ///
    /// Returns [`McpError`] on invalid parameters or malformed question specs.
    pub async fn execute_decide(
        &self,
        params: DecideToolParams,
    ) -> Result<CallToolResult, McpError> {
        decide::run_decide_tool(&self.client, &self.pages, params).await
    }

    async fn apply_page_decisions(
        &self,
        params: &FetchToolParams,
        stored: &mut StoredPage,
    ) -> Result<Option<CallToolResult>, McpError> {
        let decide_provider = parse_optional_decide_provider(params.decide_provider.as_deref())?;
        let questions = parse_decision_specs(&params.decide)
            .map_err(|msg| McpError::invalid_params(msg, None))?;
        let decision_opts = DecideCallOptions {
            state: stored.result.body.clone(),
            questions,
            provider: decide_provider,
            model: None,
            timeout: params
                .timeout_secs
                .map(|secs| Duration::from_secs(secs.clamp(1, 60))),
            paid: if params.no_paid { PaidMode::Disabled } else { PaidMode::Allowed },
            cache_policy: if params.refresh { CachePolicy::Refresh } else { CachePolicy::Normal },
        };
        match self.client.decide(decision_opts).await {
            Ok(res) => {
                res.append_notes_into(&mut stored.result.notes);
                stored.result.decisions = res.answers;
                Ok(None)
            }
            Err(err) => Ok(Some(tool_error("decide_failed", &err.to_string()))),
        }
    }
}

fn parse_optional_decide_provider(raw: Option<&str>) -> Result<Option<DecideProvider>, McpError> {
    raw.map_or(Ok(None), |value| {
        value
            .parse::<DecideProvider>()
            .map(Some)
            .map_err(|err| McpError::invalid_params(err.to_string(), None))
    })
}

fn build_fetch_call_opts(params: &FetchToolParams) -> Result<FetchCallOptions, McpError> {
    let provider = match params.provider.as_deref() {
        Some(raw) => Some(
            raw.parse::<PaidFetchProvider>()
                .map_err(|err| McpError::invalid_params(err.to_string(), None))?,
        ),
        None => None,
    };
    let decide_provider = parse_optional_decide_provider(params.decide_provider.as_deref())?;
    Ok(FetchCallOptions {
        timeout: params
            .timeout_secs
            .map(|s| Duration::from_secs(s.clamp(1, 45))),
        provider,
        paid: if params.no_paid { PaidMode::Disabled } else { PaidMode::Allowed },
        cache_policy: if params.refresh { CachePolicy::Refresh } else { CachePolicy::Normal },
        highlights_query: params.highlights_query.clone(),
        highlights_max_tokens: params.highlights_max_tokens,
        decide: params.decide.clone(),
        decide_provider,
    })
}

#[derive(Serialize)]
pub(crate) struct FetchToolOutput {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) page_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) resource_uri: Option<String>,
    pub(crate) url: String,
    pub(crate) final_url: String,
    pub(crate) content_type: String,
    pub(crate) method: String,
    pub(crate) truncated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) highlights: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) decisions: BTreeMap<String, DecisionAnswer>,
    pub(crate) notes: Vec<String>,
    pub(crate) offset: usize,
    pub(crate) total_chars: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) next_offset: Option<usize>,
    pub(crate) body: String,
}

impl FetchToolOutput {
    pub(crate) fn from_stored(stored: StoredPage, offset: usize, length: usize) -> Self {
        let slice = SessionPageStore::slice_body(&stored.result.body, offset, length);
        Self {
            page_id: stored.retained.then_some(stored.id),
            resource_uri: stored.retained.then_some(stored.uri),
            url: stored.result.url,
            final_url: stored.result.final_url,
            content_type: stored.result.content_type,
            method: stored.result.method,
            truncated: stored.result.truncated,
            highlights: stored.result.highlights,
            decisions: stored.result.decisions,
            notes: stored.result.notes,
            offset: slice.offset,
            total_chars: slice.total_chars,
            next_offset: slice.next_offset,
            body: slice.text,
        }
    }
}

pub(crate) fn structured_success(text: String, structured: Value) -> CallToolResult {
    structured_success_with_blocks(vec![ContentBlock::text(text)], structured)
}

pub(crate) fn structured_success_with_blocks(
    blocks: Vec<ContentBlock>,
    structured: Value,
) -> CallToolResult {
    let mut res = CallToolResult::success(blocks);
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
                "Free-first web fetch, search, synthesis, cited answer, and typed decision server. Use `search` to find sources, `fetch` to read one or more pages (with `offset`/`length` or `offset`/`until` pagination, optional `decide` specs, and `lookup-page://<id>` resources), `decide` to evaluate typed noul/choice/score questions over text or a retained page, `synthesize` for Exa deep synthesis with grounding, and `answer` for narrow cited questions.",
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
            "synthesize" => {
                self.execute_synthesize(decode_args(request.arguments)?)
                    .await?
            }
            "answer" => self.execute_answer(decode_args(request.arguments)?).await?,
            "map" => self.execute_map(decode_args(request.arguments)?).await,
            "crawl" => self.execute_crawl(decode_args(request.arguments)?).await,
            "decide" => self.execute_decide(decode_args(request.arguments)?).await?,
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
        let items = self.pages.list().iter().map(page_resource).collect();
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
