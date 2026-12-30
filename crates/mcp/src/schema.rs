//! Typed MCP `2026-07-28` tool output schemas (`outputSchema`) composed
//! directly over `lookup-core` domain types.
//!
//! Every MCP tool serializes its `structuredContent` directly from one of
//! these wrappers and advertises the matching JSON Schema via
//! [`rmcp::model::Tool::with_output_schema`], eliminating shadow DTOs and
//! preventing schema drift.

use std::collections::BTreeMap;

use lookup_core::{
    answer::AnswerResult,
    cache::CallTelemetry,
    code::CodeResult,
    crawl::CrawlResult,
    decisions::{DecideResult, DecisionAnswer},
    docs::DocsResult,
    fetch::FetchResult,
    firecrawl_batch::FirecrawlExtractResult,
    map::MapResult,
    pkg::PkgResult,
    research::ResearchResult,
    search::SearchResult,
};
use rmcp::schemars::JsonSchema;
use serde::Serialize;

use crate::store::{PageWindow, SessionPageStore, StoredPage};

/// Structured output for a single-page MCP `fetch` call.
#[derive(Clone, Debug, PartialEq, Serialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct FetchToolOutput {
    /// Session-scoped page identifier when retained (`p1`, `p2`, ...).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub page_id: Option<String>,
    /// Canonical session page resource URI (`lookup://pages/<id>`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resource_uri: Option<String>,
    /// Canonical session artifact resource URI (`lookup://artifacts/<id>`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub artifact_uri: Option<String>,
    /// Flattened core fetch payload with `body` sliced to the requested window.
    #[serde(flatten)]
    pub result: FetchResult,
    /// Character pagination window for `body`.
    #[serde(flatten)]
    pub window: PageWindow,
}

impl FetchToolOutput {
    /// Projects a [`StoredPage`] into a sliced [`FetchToolOutput`].
    #[must_use]
    pub(crate) fn from_stored(mut stored: StoredPage, offset: usize, length: usize) -> Self {
        let slice = SessionPageStore::slice_body(&stored.result.body, offset, length);
        stored.result.body = slice.text;
        stored.result.etag = None;
        stored.result.last_modified = None;
        Self {
            page_id: stored.retained.then_some(stored.id),
            resource_uri: stored.retained.then_some(stored.uri),
            artifact_uri: None,
            result: stored.result,
            window: slice.window,
        }
    }
}

/// One entry inside a batch `fetch` (`urls: [...]`) structured result.
#[derive(Clone, Debug, PartialEq, Serialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
#[serde(tag = "status", rename_all = "lowercase")]
pub enum BatchFetchEntry {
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

/// Structured output for a batch `fetch` (`urls: [...]`) call.
#[derive(Clone, Debug, PartialEq, Serialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct BatchFetchToolOutput {
    /// Count of URLs fetched successfully.
    pub succeeded: usize,
    /// Count of URLs that failed.
    pub failed: usize,
    /// Ordered per-URL results matching the caller's `urls` array.
    pub results: Vec<BatchFetchEntry>,
    /// Canonical session artifact resource URI (`lookup://artifacts/<id>`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub artifact_uri: Option<String>,
}

/// Unified MCP `outputSchema` object for the `fetch` tool covering both
/// single-page responses (`url` / `page_id`) and batch responses (`urls`).
///
/// Keeping root JSON Schema `type: "object"` satisfies strict MCP `2026-07-28`
/// validators on both single and batch invocations.
#[derive(Clone, Debug, Serialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct FetchOutputSchema {
    /// Session-scoped page identifier (single mode).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub page_id: Option<String>,
    /// Canonical session page resource URI `lookup://pages/<id>` (single mode).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resource_uri: Option<String>,
    /// Canonical session artifact resource URI (`lookup://artifacts/<id>`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub artifact_uri: Option<String>,
    /// Normalized URL originally requested (single mode).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Final URL after redirects or probes (single mode).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub final_url: Option<String>,
    /// Resolved response content type (single mode).
    #[serde(rename = "content_type", skip_serializing_if = "Option::is_none")]
    pub mime: Option<String>,
    /// Winning fetch step (single mode).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
    /// Whether the response body hit the byte cap (single mode).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub truncated: Option<bool>,
    /// Optional query-focused highlight excerpts (single mode).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub highlights: Option<String>,
    /// Calibrated decision answers keyed by question name (single mode).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decisions: Option<BTreeMap<String, DecisionAnswer>>,
    /// Diagnostic notes (single mode).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notes: Option<Vec<String>>,
    /// Starting character offset of `body` (single mode).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub offset: Option<usize>,
    /// Total character length of the full stored page (single mode).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_chars: Option<usize>,
    /// Next character offset when more content remains (single mode).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_offset: Option<usize>,
    /// Paginated UTF-8 Markdown or text body slice (single mode).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    /// Per-call cache, latency, and real upstream cost telemetry (single mode).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub telemetry: Option<CallTelemetry>,
    /// Count of URLs fetched successfully (batch mode).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub succeeded: Option<usize>,
    /// Count of URLs that failed (batch mode).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failed: Option<usize>,
    /// Ordered per-URL results (batch mode).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub results: Option<Vec<BatchFetchEntry>>,
}

/// Structured output for MCP `search` and `synthesize` tools.
#[derive(Clone, Debug, PartialEq, Serialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct SearchToolOutput {
    /// Core search result payload.
    #[serde(flatten)]
    pub result: SearchResult,
    /// Canonical session artifact resource URI (`lookup://artifacts/<id>`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub artifact_uri: Option<String>,
}

impl From<SearchResult> for SearchToolOutput {
    fn from(result: SearchResult) -> Self {
        Self {
            result,
            artifact_uri: None,
        }
    }
}

/// Structured output for the MCP `answer` tool.
#[derive(Clone, Debug, PartialEq, Serialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct AnswerToolOutput {
    /// Core cited answer payload.
    #[serde(flatten)]
    pub result: AnswerResult,
    /// Canonical session artifact resource URI (`lookup://artifacts/<id>`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub artifact_uri: Option<String>,
}

impl From<AnswerResult> for AnswerToolOutput {
    fn from(result: AnswerResult) -> Self {
        Self {
            result,
            artifact_uri: None,
        }
    }
}

/// Structured output for the MCP `map` tool.
#[derive(Clone, Debug, PartialEq, Serialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct MapToolOutput {
    /// Core map discovery payload.
    #[serde(flatten)]
    pub result: MapResult,
    /// Canonical session artifact resource URI (`lookup://artifacts/<id>`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub artifact_uri: Option<String>,
}

impl From<MapResult> for MapToolOutput {
    fn from(result: MapResult) -> Self {
        Self {
            result,
            artifact_uri: None,
        }
    }
}

/// Structured output for the MCP `crawl` tool.
#[derive(Clone, Debug, PartialEq, Serialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct CrawlToolOutput {
    /// Core bounded crawl payload.
    #[serde(flatten)]
    pub result: CrawlResult,
    /// Canonical session artifact resource URI (`lookup://artifacts/<id>`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub artifact_uri: Option<String>,
}

impl From<CrawlResult> for CrawlToolOutput {
    fn from(result: CrawlResult) -> Self {
        Self {
            result,
            artifact_uri: None,
        }
    }
}

/// Structured output for the MCP `decide` tool.
#[derive(Clone, Debug, PartialEq, Serialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct DecideToolOutput {
    /// Core typed decision payload.
    #[serde(flatten)]
    pub result: DecideResult,
    /// Canonical session artifact resource URI (`lookup://artifacts/<id>`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub artifact_uri: Option<String>,
}

impl From<DecideResult> for DecideToolOutput {
    fn from(result: DecideResult) -> Self {
        Self {
            result,
            artifact_uri: None,
        }
    }
}

/// Structured output for the MCP `code` tool.
#[derive(Clone, Debug, PartialEq, Serialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct CodeToolOutput {
    /// Core multi-engine code search payload.
    #[serde(flatten)]
    pub result: CodeResult,
    /// Canonical session artifact resource URI (`lookup://artifacts/<id>`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub artifact_uri: Option<String>,
}

impl From<CodeResult> for CodeToolOutput {
    fn from(result: CodeResult) -> Self {
        Self {
            result,
            artifact_uri: None,
        }
    }
}

/// Structured output for the MCP `pkg` tool.
#[derive(Clone, Debug, PartialEq, Serialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct PkgToolOutput {
    /// Core package/advisory lookup payload.
    #[serde(flatten)]
    pub result: PkgResult,
    /// Canonical session artifact resource URI (`lookup://artifacts/<id>`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub artifact_uri: Option<String>,
}

impl From<PkgResult> for PkgToolOutput {
    fn from(result: PkgResult) -> Self {
        Self {
            result,
            artifact_uri: None,
        }
    }
}

/// Structured output for the MCP `docs` tool.
#[derive(Clone, Debug, PartialEq, Serialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct DocsToolOutput {
    /// Core documentation lookup payload.
    #[serde(flatten)]
    pub result: DocsResult,
    /// Canonical session artifact resource URI (`lookup://artifacts/<id>`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub artifact_uri: Option<String>,
}

impl From<DocsResult> for DocsToolOutput {
    fn from(result: DocsResult) -> Self {
        Self {
            result,
            artifact_uri: None,
        }
    }
}

/// Structured output for the MCP `extract` tool.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct ExtractToolOutput {
    /// Core Firecrawl `/extract` payload.
    #[serde(flatten)]
    pub result: FirecrawlExtractResult,
    /// Canonical session artifact resource URI (`lookup://artifacts/<id>`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub artifact_uri: Option<String>,
}

impl From<FirecrawlExtractResult> for ExtractToolOutput {
    fn from(result: FirecrawlExtractResult) -> Self {
        Self {
            result,
            artifact_uri: None,
        }
    }
}

/// Structured output for the MCP `research` tool.
#[derive(Clone, Debug, PartialEq, Serialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct ResearchToolOutput {
    /// Core unified research payload.
    #[serde(flatten)]
    pub result: ResearchResult,
    /// Canonical session artifact resource URI (`lookup://artifacts/<id>`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub artifact_uri: Option<String>,
}

impl From<ResearchResult> for ResearchToolOutput {
    fn from(result: ResearchResult) -> Self {
        Self {
            result,
            artifact_uri: None,
        }
    }
}
