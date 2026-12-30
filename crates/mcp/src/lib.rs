//! Model Context Protocol (MCP `2026-07-28`) server over [`lookup_core`].
//!
//! Serves `fetch`, `search`, `synthesize`, `answer`, `map`, `crawl`, and
//! `decide` over stdio via [`rmcp`], advertising semantic `ToolAnnotations`,
//! typed `outputSchema`, RFC 3986 `lookup://pages/{id}` and
//! `lookup://artifacts/{id}` resources and templates with `Annotations`,
//! real upstream cost/cache/latency telemetry, and `notifications/progress` on
//! multi-page `fetch` and `crawl` operations.

pub mod code;
pub mod decide;
pub mod docs;
mod handler;
pub mod pkg;
pub mod render;
pub mod research;
pub mod schema;
pub mod store;
pub mod tools;

use std::{collections::HashSet, sync::Arc, time::Duration};

use lookup_core::{
    cache::{CachePolicy, CacheStatus, CallTelemetry, PaidMode},
    client::{AnswerCallOptions, DecideCallOptions, FetchCallOptions, LookupClient},
    config::{AnswerProvider, DecideProvider, PaidFetchProvider},
    decisions::parse_decision_specs,
};
use rmcp::{
    ErrorData as McpError,
    handler::server::common::schema_for_type,
    model::{
        CallToolResult, ContentBlock, ProgressNotificationParam, ProgressToken, Tool,
        ToolAnnotations,
    },
    schemars::JsonSchema,
    service::{Peer, RequestContext, RoleServer},
};
use serde::Deserialize;
use serde_json::{Value, json};

pub use self::{
    code::CodeToolParams,
    decide::DecideToolParams,
    docs::DocsToolParams,
    handler::{McpServeError, serve_stdio},
    pkg::PkgToolParams,
    research::{ExtractToolParams, ResearchToolParams},
    store::{
        ARTIFACT_URI_PREFIX, ArtifactMeta, LEGACY_PAGE_URI_PREFIX, PAGE_URI_PREFIX, PageSlice,
        SessionArtifactStore, SessionPageStore, StoredArtifact, StoredPage,
    },
    tools::{CrawlToolParams, MapToolParams, SynthesizeToolParams},
};
use self::{
    render::{
        artifact_resource, page_resource, render_answer_markdown, render_fetch_markdown,
        render_search_markdown,
    },
    schema::{
        AnswerToolOutput, CodeToolOutput, CrawlToolOutput, DecideToolOutput, DocsToolOutput,
        FetchOutputSchema, FetchToolOutput, MapToolOutput, PkgToolOutput, SearchToolOutput,
    },
};

/// Helper forwarding incremental MCP `notifications/progress` messages when
/// the client supplied a `_meta.progressToken` on the request.
#[derive(Clone, Debug)]
pub(crate) struct ProgressReporter {
    peer: Peer<RoleServer>,
    token: ProgressToken,
}

impl ProgressReporter {
    pub(crate) fn from_context(context: &RequestContext<RoleServer>) -> Option<Self> {
        let token = context.meta.get_progress_token()?;
        Some(Self {
            peer: context.peer.clone(),
            token,
        })
    }

    pub(crate) async fn report(&self, completed: usize, total: usize, message: String) {
        let progress = u32::try_from(completed).map_or_else(|_| f64::from(u32::MAX), f64::from);
        let total_units = u32::try_from(total).map_or_else(|_| f64::from(u32::MAX), f64::from);
        let param = ProgressNotificationParam::new(self.token.clone(), progress)
            .with_total(total_units)
            .with_message(message);
        let _ = self.peer.notify_progress(param).await;
    }
}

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
    /// Existing `lookup://pages/<id>` (or legacy `lookup-page://<id>`) URI or
    /// page ID from an earlier `fetch` call to read a later slice without
    /// refetching.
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
    /// Optional inline `noul` criteria evaluated by Perplexity `/v1/context`.
    #[serde(default)]
    pub context_criteria: Vec<String>,
    /// Optional post-fetch typed decision specs (`noul`, `choice`, `score`, or
    /// JSON) evaluated against the full page body in one batched call.
    #[serde(default)]
    pub decide: Vec<String>,
    /// Optional explicit decider provider (`typesafe`, `perplexity`,
    /// `parallel`) for `decide`.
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
#[derive(Clone, Debug, Default, Deserialize, JsonSchema)]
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
    /// Inclusive publication date ceiling (`YYYY-MM-DD`; Exa and Perplexity).
    #[serde(default)]
    pub until: Option<String>,
    /// Exa search type (`instant`, `fast`, `lite`, `auto`, `deep-lite`,
    /// `deep`, `deep-reasoning`).
    #[serde(default, rename = "type")]
    pub search_mode: Option<String>,
    /// Optional Exa category filter (`company`, `publication`, `news`,
    /// `personal-site`, `financial-report`, `people`).
    #[serde(default)]
    pub exa_category: Option<String>,
    /// Optional custom JSON object `outputSchema` for Exa synthesis (<= 8
    /// properties, depth <= 5).
    #[serde(default)]
    pub output_schema: Option<String>,
    /// Inclusive lower bound on Exa crawl date (`YYYY-MM-DD`; Exa only).
    #[serde(default)]
    pub crawled_since: Option<String>,
    /// Inclusive upper bound on Exa crawl date (`YYYY-MM-DD`; Exa only).
    #[serde(default)]
    pub crawled_until: Option<String>,
    /// Optional system prompt steering Exa deep search synthesis (Exa only).
    #[serde(default)]
    pub system_prompt: Option<String>,
    /// Extra query variants (up to 10; Exa deep modes or Parallel
    /// `search_queries`).
    #[serde(default)]
    pub additional_queries: Vec<String>,
    /// Optional Perplexity recency window (`hour`, `day`, `week`, `month`,
    /// `year`).
    #[serde(default)]
    pub recency: Option<String>,
    /// Optional Perplexity ISO-639-1 language filters.
    #[serde(default)]
    pub languages: Vec<String>,
    /// Optional Perplexity ISO-3166-1 country filter.
    #[serde(default)]
    pub country: Option<String>,
    /// Inclusive lower bound on page last-updated date (`YYYY-MM-DD`;
    /// Perplexity only).
    #[serde(default)]
    pub updated_since: Option<String>,
    /// Inclusive upper bound on page last-updated date (`YYYY-MM-DD`;
    /// Perplexity only).
    #[serde(default)]
    pub updated_until: Option<String>,
    /// Optional geographic location hint (`advanced_settings.location`;
    /// Parallel only).
    #[serde(default)]
    pub location: Option<String>,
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
    /// `firecrawl`, `duckduckgo`).
    #[serde(default)]
    pub provider: Option<String>,
    /// Firecrawl search sources (`web`, `news`, `images`, `papers`,
    /// `alexandria`; Firecrawl only).
    #[serde(default)]
    pub sources: Vec<String>,
    /// Firecrawl category filters (`developer`, `gov`, `research`, `pdf`;
    /// Firecrawl only).
    #[serde(default)]
    pub categories: Vec<String>,
    /// Firecrawl search lane (`instant` or `ultra`; Firecrawl only).
    #[serde(default)]
    pub lane: Option<String>,
    /// Include 0-credit Alexandria domain-matched tool contracts (Firecrawl
    /// only).
    #[serde(default)]
    pub domain_tools: Option<bool>,
    /// Optional US jurisdiction filter for Firecrawl `/search/gov`.
    #[serde(default)]
    pub gov_jurisdiction: Option<String>,
    /// Optional `CourtListener` court ID filter for Firecrawl `/search/gov`.
    #[serde(default)]
    pub gov_court: Option<String>,
    /// Optional paper author filters for Firecrawl `/search/research/papers`.
    #[serde(default)]
    pub paper_authors: Vec<String>,
    /// Optional paper category filters for Firecrawl `/search/research/papers`.
    #[serde(default)]
    pub paper_categories: Vec<String>,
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
    /// Optional explicit answer provider (`perplexity`, `exa`, `parallel`).
    #[serde(default)]
    pub provider: Option<String>,
    /// Disable paid providers.
    #[serde(default)]
    pub no_paid: bool,
    /// Bypass fresh cache reads.
    #[serde(default)]
    pub refresh: bool,
}

/// MCP server backed by [`LookupClient`], a bounded [`SessionPageStore`], and
/// a bounded [`SessionArtifactStore`].
#[derive(Clone, Debug)]
pub struct LookupMcpServer {
    client: LookupClient,
    pages: Arc<SessionPageStore>,
    artifacts: Arc<SessionArtifactStore>,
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
        let artifacts = Arc::new(if mcp.retain_artifacts {
            SessionArtifactStore::new(mcp.max_session_artifacts, mcp.max_session_artifact_bytes)
        } else {
            SessionArtifactStore::disabled()
        });
        let enabled_tools = Arc::new(mcp.tools.iter().cloned().collect());
        Self {
            client,
            pages,
            artifacts,
            enabled_tools,
        }
    }

    /// Returns the bounded session page store (useful for inspecting retained
    /// `lookup://pages/{id}` resources in tests).
    #[must_use]
    pub fn pages(&self) -> &SessionPageStore {
        &self.pages
    }

    /// Returns the bounded session artifact store (useful for inspecting
    /// retained `lookup://artifacts/{id}` resources in tests).
    #[must_use]
    pub fn artifacts(&self) -> &SessionArtifactStore {
        &self.artifacts
    }

    /// Returns the enabled tool definitions according to `[mcp].tools`, with
    /// MCP `2026-07-28` titles, semantic `ToolAnnotations`, and typed
    /// `outputSchema`.
    #[must_use]
    pub fn advertised_tools(&self) -> Vec<Tool> {
        let mut tools = Vec::new();
        if self.enabled_tools.contains("fetch") {
            tools.push(build_tool::<FetchToolParams, FetchOutputSchema>(
                "fetch",
                "Fetch Web Page",
                "Fetch one URL or a bounded batch of URLs through free-first steps (then optional paid fallbacks), store full pages in the session LRU store, and return paginated Markdown slices (offset/length or offset/until) plus lookup://pages/{id} resource_link entries.",
                ToolBehavior::IdempotentWeb,
            ));
        }
        if self.enabled_tools.contains("search") {
            tools.push(build_tool::<SearchToolParams, SearchToolOutput>(
                "search",
                "Web Search",
                "Search the web using Exa (lite/auto/deep + additional_queries + decisions; multi-claim decisions and additional_queries auto-route Exa to type=deep unless type is explicit), Perplexity (fast/web), Parallel, or DuckDuckGo fallback, returning ranked hits, decisions, telemetry, notes, and warnings.",
                ToolBehavior::IdempotentWeb,
            ));
        }
        if self.enabled_tools.contains("code") {
            tools.push(build_tool::<CodeToolParams, CodeToolOutput>(
                "code",
                "Public Code Search",
                "Search public source code, repositories, issues, and commits trying free grep.app MCP first, then GitHub REST, Sourcegraph SSE, GitLab v4, and optional Firecrawl developer search.",
                ToolBehavior::IdempotentWeb,
            ));
        }
        if self.enabled_tools.contains("pkg") {
            tools.push(build_tool::<PkgToolParams, PkgToolOutput>(
                "pkg",
                "Package & Advisory Search",
                "Search free developer package registries (crates-io, npm, pkg-go-dev, deps-dev) and OSV.dev security advisories.",
                ToolBehavior::IdempotentWeb,
            ));
        }
        if self.enabled_tools.contains("docs") {
            tools.push(build_tool::<DocsToolParams, DocsToolOutput>(
                "docs",
                "Library Documentation Lookup",
                "Look up versioned library docs, docs.rs rustdoc JSON, DeepWiki repo wikis, and optional Firecrawl Alexandria developer docsets.",
                ToolBehavior::IdempotentWeb,
            ));
        }
        if self.enabled_tools.contains("synthesize") {
            tools.push(build_tool::<SynthesizeToolParams, SearchToolOutput>(
                "synthesize",
                "Synthesize Research Brief",
                "Synthesize a grounded Markdown brief across Exa deep (or auto) search results with optional additional_queries variants, returning synthesis prose, field-level grounding citations, telemetry, and supporting hits.",
                ToolBehavior::DynamicWeb,
            ));
        }
        if self.enabled_tools.contains("answer") {
            tools.push(build_tool::<AnswerToolParams, AnswerToolOutput>(
                "answer",
                "Cited Web Answer",
                "Synthesize a cited answer to a factual question via Perplexity Agent or Exa /answer.",
                ToolBehavior::DynamicWeb,
            ));
        }
        if self.enabled_tools.contains("map") {
            tools.push(build_tool::<MapToolParams, MapToolOutput>(
                "map",
                "Map Site URLs",
                "Discover candidate URLs on a site from llms.txt, sitemap.xml, and 1-hop HTML links (with optional Firecrawl /v2/map fallback).",
                ToolBehavior::IdempotentWeb,
            ));
        }
        if self.enabled_tools.contains("crawl") {
            tools.push(build_tool::<CrawlToolParams, CrawlToolOutput>(
                "crawl",
                "Bounded Site Crawl",
                "Fetch a seed URL and bounded child pages (capped by max_pages, max_depth, child_prefix_only, and concurrency) through the free-first fetch pipeline.",
                ToolBehavior::IdempotentWeb,
            ));
        }
        if self.enabled_tools.contains("decide") {
            tools.push(build_tool::<DecideToolParams, DecideToolOutput>(
                "decide",
                "Evaluate Typed Decisions",
                "Evaluate typed System-1 decision questions (noul, choice, score) over inline state text or a retained lookup://pages/{id} resource in one batched call with short-vs-long context routing and calibrated unsettled detection.",
                ToolBehavior::LocalOnly,
            ));
        }
        research::append_tools(&self.enabled_tools, &mut tools);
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
        self.execute_fetch_with_progress(params, None).await
    }

    async fn execute_fetch_with_progress(
        &self,
        params: FetchToolParams,
        progress: Option<ProgressReporter>,
    ) -> Result<CallToolResult, McpError> {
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
        match (has_url, has_urls, has_page) {
            (false, true, false) => {
                let call_opts = build_fetch_call_opts(&params)?;
                return tools::run_batch_fetch(
                    &self.client,
                    &self.pages,
                    &self.artifacts,
                    params.urls,
                    call_opts,
                    offset,
                    length,
                    progress,
                )
                .await;
            }
            (true, false, false) | (false, false, true) => {}
            _ => {
                return Err(McpError::invalid_params(
                    "provide exactly one of `url`, `urls`, or `page_id`",
                    None,
                ));
            }
        }

        let mut stored = if let Some(page_id) = params.page_id.as_deref() {
            let Some(mut found) = self.pages.get(page_id) else {
                return Ok(tool_error(
                    "page_not_found",
                    &format!(
                        "page `{page_id}` is no longer in the session store; fetch the URL again"
                    ),
                ));
            };
            CallTelemetry::apply_cache_outcome(&mut found.result.telemetry, CacheStatus::Hit);
            CallTelemetry::set_duration(
                &mut found.result.telemetry,
                Duration::ZERO,
                CacheStatus::Hit,
            );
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
        let raw_decisions = stored.result.decisions.clone();
        let title = format!("fetch: {}", stored.result.final_url);
        let mut payload = FetchToolOutput::from_stored(stored, offset, length);
        let mut structured = serde_json::to_value(&payload).unwrap_or(Value::Null);
        let (artifact_uri, artifact_link) =
            record_artifact_block(&self.artifacts, "fetch", title, &mut structured);
        payload.artifact_uri = artifact_uri;
        let text = render_fetch_markdown(&payload, &raw_decisions);
        let mut blocks = vec![ContentBlock::text(text)];
        if let Some(link) = resource_link {
            blocks.push(link);
        }
        if let Some(link) = artifact_link {
            blocks.push(link);
        }
        Ok(structured_success_with_blocks(blocks, structured))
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
        let opts = tools::build_search_call_opts(params)?;

        match self.client.search(opts).await {
            Ok(result) => {
                let title = format!("search: {}", result.query);
                let output = SearchToolOutput::from(result.clone());
                let mut structured = serde_json::to_value(&output).unwrap_or(Value::Null);
                let (artifact_uri, artifact_link) =
                    record_artifact_block(&self.artifacts, "search", title, &mut structured);
                let text = render_search_markdown(&result, artifact_uri.as_deref());
                let mut blocks = vec![ContentBlock::text(text)];
                if let Some(link) = artifact_link {
                    blocks.push(link);
                }
                Ok(structured_success_with_blocks(blocks, structured))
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
        tools::run_synthesize_tool(&self.client, &self.artifacts, params).await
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
                let title = format!("answer: {}", result.question);
                let output = AnswerToolOutput::from(result.clone());
                let mut structured = serde_json::to_value(&output).unwrap_or(Value::Null);
                let (artifact_uri, artifact_link) =
                    record_artifact_block(&self.artifacts, "answer", title, &mut structured);
                let text = render_answer_markdown(&result, artifact_uri.as_deref());
                let mut blocks = vec![ContentBlock::text(text)];
                if let Some(link) = artifact_link {
                    blocks.push(link);
                }
                Ok(structured_success_with_blocks(blocks, structured))
            }
            Err(err) => Ok(tool_error("answer_failed", &err.to_string())),
        }
    }

    /// Executes the MCP `map` tool.
    pub async fn execute_map(&self, params: MapToolParams) -> CallToolResult {
        tools::run_map_tool(&self.client, &self.artifacts, params).await
    }

    /// Executes the MCP `crawl` tool.
    pub async fn execute_crawl(&self, params: CrawlToolParams) -> CallToolResult {
        tools::run_crawl_tool(&self.client, &self.artifacts, params, None).await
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
        decide::run_decide_tool(&self.client, &self.pages, &self.artifacts, params).await
    }

    /// Executes the MCP `code` tool.
    ///
    /// # Errors
    ///
    /// Returns [`McpError`] on invalid scope or provider names.
    pub async fn execute_code(&self, params: CodeToolParams) -> Result<CallToolResult, McpError> {
        code::run_code_tool(&self.client, &self.artifacts, params).await
    }

    /// Executes the MCP `pkg` tool.
    ///
    /// # Errors
    ///
    /// Returns [`McpError`] on invalid ecosystem or provider names.
    pub async fn execute_pkg(&self, params: PkgToolParams) -> Result<CallToolResult, McpError> {
        pkg::run_pkg_tool(&self.client, &self.artifacts, params).await
    }

    /// Executes the MCP `docs` tool.
    ///
    /// # Errors
    ///
    /// Returns [`McpError`] on invalid provider names.
    pub async fn execute_docs(&self, params: DocsToolParams) -> Result<CallToolResult, McpError> {
        docs::run_docs_tool(&self.client, &self.artifacts, params).await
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
    Ok(FetchCallOptions::default()
        .maybe_timeout(
            params
                .timeout_secs
                .map(|s| Duration::from_secs(s.clamp(1, 45))),
        )
        .maybe_provider(provider)
        .with_paid(if params.no_paid { PaidMode::Disabled } else { PaidMode::Allowed })
        .with_cache_policy(if params.refresh { CachePolicy::Refresh } else { CachePolicy::Normal })
        .maybe_highlights_query(params.highlights_query.clone())
        .maybe_highlights_max_tokens(params.highlights_max_tokens)
        .with_context_criteria(params.context_criteria.clone())
        .with_decide(params.decide.clone())
        .maybe_decide_provider(decide_provider))
}

pub(crate) fn record_artifact_block(
    artifacts: &SessionArtifactStore,
    tool: &str,
    title: String,
    structured: &mut Value,
) -> (Option<String>, Option<ContentBlock>) {
    let Some(stored) = artifacts.insert(tool, title, structured) else {
        return (None, None);
    };
    if !stored.retained {
        return (None, None);
    }
    if let Some(obj) = structured.as_object_mut() {
        obj.insert(
            "artifact_uri".to_owned(),
            Value::String(stored.meta.uri.clone()),
        );
    }
    let link = ContentBlock::resource_link(artifact_resource(&stored.meta));
    (Some(stored.meta.uri), Some(link))
}

#[derive(Clone, Copy)]
pub(crate) enum ToolBehavior {
    IdempotentWeb,
    DynamicWeb,
    LocalOnly,
}

pub(crate) fn build_tool<In: JsonSchema + 'static, Out: JsonSchema + 'static>(
    name: &'static str,
    title: &'static str,
    description: &'static str,
    behavior: ToolBehavior,
) -> Tool {
    let (idempotent, open_world) = match behavior {
        ToolBehavior::IdempotentWeb => (true, true),
        ToolBehavior::DynamicWeb => (false, true),
        ToolBehavior::LocalOnly => (false, false),
    };
    Tool::new(name, description, schema_for_type::<In>())
        .with_title(title)
        .annotate(
            ToolAnnotations::with_title(title)
                .read_only(true)
                .destructive(false)
                .idempotent(idempotent)
                .open_world(open_world),
        )
        .with_output_schema::<Out>()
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
