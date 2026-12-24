//! Typed MCP `2026-07-28` tool output schemas (`outputSchema`) and
//! conversions from `lookup-core` domain types.
//!
//! Every MCP tool serializes its `structuredContent` directly from one of
//! these structs and advertises the matching JSON Schema via
//! [`rmcp::model::Tool::with_output_schema`], keeping `lookup-core` free of
//! `schemars` while preventing schema drift.

use std::collections::BTreeMap;

use lookup_core::answer::{AnswerResult, AnswerSource};
use lookup_core::cache::CallTelemetry;
use lookup_core::crawl::{CrawlResult, CrawledPage};
use lookup_core::decisions::{DecideResult, DecideUsage, DecisionAnswer, DecisionWarning};
use lookup_core::map::{MapLink, MapResult};
use lookup_core::search::{
    SearchHit, SearchResult, SearchSynthesis, SynthesisCitation, SynthesisGrounding,
};
use rmcp::schemars::JsonSchema;
use serde::Serialize;

use crate::store::{SessionPageStore, StoredPage};

/// Per-call cache, latency, and real upstream cost telemetry.
#[derive(Clone, Debug, PartialEq, Serialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct TelemetryOutput {
    /// Cache resolution status (`hit`, `stale`, `revalidated`, `miss`, or
    /// `bypass`).
    pub cache_status: String,
    /// Measured wall-clock duration in milliseconds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    /// Upstream spend in USD billed for this call (`0.0` on cache hits of a
    /// previously paid call; omitted on free calls or unpriced providers).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
    /// Upstream spend in USD avoided by serving from cache or conditional
    /// revalidation.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub avoided_cost_usd: Option<f64>,
}

impl From<CallTelemetry> for TelemetryOutput {
    fn from(value: CallTelemetry) -> Self {
        Self {
            cache_status: value.cache_status.as_str().to_owned(),
            duration_ms: value.duration_ms,
            cost_usd: value.cost_usd,
            avoided_cost_usd: value.avoided_cost_usd,
        }
    }
}

/// Calibrated typed decision answer exposed inside MCP structured outputs.
#[derive(Clone, Debug, PartialEq, Serialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum DecisionOutput {
    /// Calibrated yes/no probability answer.
    Noul {
        /// Probability of yes/true in `[0.0, 1.0]`.
        probability: f64,
        /// Calibrated discrete verdict (`yes`, `no`, or `unsettled`).
        verdict: String,
        /// `true` when `verdict == "unsettled"`.
        unsettled: bool,
    },
    /// Calibrated discrete choice answer.
    Choice {
        /// Winning choice label.
        choice: String,
        /// Provider-reported confidence in `[0.0, 1.0]`.
        confidence: f64,
        /// `true` when confidence falls below the calibration threshold.
        unsettled: bool,
        /// Per-choice probability distribution keyed by choice label.
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        probabilities: BTreeMap<String, f64>,
    },
    /// Calibrated rubric score answer.
    Score {
        /// Probability-weighted expected score.
        score: f64,
        /// Provider-reported confidence in `[0.0, 1.0]`.
        confidence: f64,
        /// `true` when confidence falls below the calibration threshold.
        unsettled: bool,
        /// Score level index (`"0"`, `"1"`, ...) mapped to rubric text.
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        legend: BTreeMap<String, String>,
        /// Per-level probability distribution keyed by level index.
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        probabilities: BTreeMap<String, f64>,
    },
    /// Provider refused or could not evaluate the question.
    Refusal {
        /// Optional refusal detail.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
        /// Always `true` for refusals.
        unsettled: bool,
    },
}

impl From<DecisionAnswer> for DecisionOutput {
    fn from(answer: DecisionAnswer) -> Self {
        match answer {
            DecisionAnswer::Noul {
                probability,
                verdict,
                unsettled,
            } => Self::Noul {
                probability,
                verdict: verdict.to_string(),
                unsettled,
            },
            DecisionAnswer::Choice {
                choice,
                confidence,
                unsettled,
                probabilities,
            } => Self::Choice {
                choice,
                confidence,
                unsettled,
                probabilities,
            },
            DecisionAnswer::Score {
                score,
                confidence,
                unsettled,
                legend,
                probabilities,
            } => Self::Score {
                score,
                confidence,
                unsettled,
                legend,
                probabilities,
            },
            DecisionAnswer::Refusal { reason, unsettled } => Self::Refusal { reason, unsettled },
        }
    }
}

pub(crate) fn convert_decisions(
    decisions: BTreeMap<String, DecisionAnswer>,
) -> BTreeMap<String, DecisionOutput> {
    decisions
        .into_iter()
        .map(|(name, answer)| (name, DecisionOutput::from(answer)))
        .collect()
}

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
    /// Normalized URL originally requested.
    pub url: String,
    /// Final URL after redirects or alternate probes.
    pub final_url: String,
    /// Resolved response content type.
    #[serde(rename = "content_type")]
    pub mime: String,
    /// Fetch step that produced `body`.
    pub method: String,
    /// Whether the fetched response hit the byte cap and was truncated.
    pub truncated: bool,
    /// Optional query-focused highlight excerpts returned alongside `body`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub highlights: Option<String>,
    /// Typed calibrated decision answers evaluated over the full page body.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub decisions: BTreeMap<String, DecisionOutput>,
    /// Diagnostic notes (fallback notices, skipped providers).
    pub notes: Vec<String>,
    /// Starting character offset of `body`.
    pub offset: usize,
    /// Total character length of the full stored page body.
    pub total_chars: usize,
    /// Next character offset when more page content remains.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_offset: Option<usize>,
    /// Paginated UTF-8 Markdown or text body slice.
    pub body: String,
    /// Per-call cache, latency, and real upstream cost telemetry.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub telemetry: Option<TelemetryOutput>,
}

impl FetchToolOutput {
    /// Projects a [`StoredPage`] into a sliced [`FetchToolOutput`].
    #[must_use]
    pub(crate) fn from_stored(stored: StoredPage, offset: usize, length: usize) -> Self {
        let slice = SessionPageStore::slice_body(&stored.result.body, offset, length);
        Self {
            page_id: stored.retained.then_some(stored.id),
            resource_uri: stored.retained.then_some(stored.uri),
            artifact_uri: None,
            url: stored.result.url,
            final_url: stored.result.final_url,
            mime: stored.result.mime,
            method: stored.result.method,
            truncated: stored.result.truncated,
            highlights: stored.result.highlights,
            decisions: convert_decisions(stored.result.decisions),
            notes: stored.result.notes,
            offset: slice.offset,
            total_chars: slice.total_chars,
            next_offset: slice.next_offset,
            body: slice.text,
            telemetry: stored.result.telemetry.map(TelemetryOutput::from),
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
    /// Canonical session artifact resource URI `lookup://artifacts/<id>`.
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
    pub decisions: Option<BTreeMap<String, DecisionOutput>>,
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
    pub telemetry: Option<TelemetryOutput>,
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

/// One ranked search result hit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct SearchHitOutput {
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

impl From<SearchHit> for SearchHitOutput {
    fn from(hit: SearchHit) -> Self {
        Self {
            title: hit.title,
            url: hit.url,
            snippet: hit.snippet,
            published_date: hit.published_date,
        }
    }
}

/// One supporting citation inside Exa synthesis field-level grounding.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct SynthesisCitationOutput {
    /// Source page title.
    pub title: String,
    /// Source page URL.
    pub url: String,
}

impl From<SynthesisCitation> for SynthesisCitationOutput {
    fn from(cite: SynthesisCitation) -> Self {
        Self {
            title: cite.title,
            url: cite.url,
        }
    }
}

/// Field-level grounding item returned by Exa synthesis.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct SynthesisGroundingOutput {
    /// Field path inside synthesized output.
    pub field: String,
    /// Model-reported reliability (`low`, `medium`, or `high`).
    pub confidence: String,
    /// Supporting source citations for this field.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub citations: Vec<SynthesisCitationOutput>,
}

impl From<SynthesisGrounding> for SynthesisGroundingOutput {
    fn from(item: SynthesisGrounding) -> Self {
        Self {
            field: item.field,
            confidence: item.confidence,
            citations: item
                .citations
                .into_iter()
                .map(SynthesisCitationOutput::from)
                .collect(),
        }
    }
}

/// Structured synthesis payload decoded from Exa synthesis responses.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct SearchSynthesisOutput {
    /// Synthesized Markdown prose (or formatted JSON).
    pub content: String,
    /// Field-level grounding citations and confidence values.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub grounding: Vec<SynthesisGroundingOutput>,
}

impl From<SearchSynthesis> for SearchSynthesisOutput {
    fn from(syn: SearchSynthesis) -> Self {
        Self {
            content: syn.content,
            grounding: syn
                .grounding
                .into_iter()
                .map(SynthesisGroundingOutput::from)
                .collect(),
        }
    }
}

/// Structured output for MCP `search` and `synthesize` tools.
#[derive(Clone, Debug, PartialEq, Serialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct SearchToolOutput {
    /// Query string submitted.
    pub query: String,
    /// Provider and mode that produced the results.
    pub method: String,
    /// Ranked search hits.
    pub results: Vec<SearchHitOutput>,
    /// Typed calibrated decision answers keyed by question name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub decisions: BTreeMap<String, DecisionOutput>,
    /// Structured Exa synthesis output and field-level grounding, when
    /// returned.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub synthesis: Option<SearchSynthesisOutput>,
    /// Diagnostic notes (skipped providers, warnings, notices).
    pub notes: Vec<String>,
    /// Canonical session artifact resource URI (`lookup://artifacts/<id>`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub artifact_uri: Option<String>,
    /// Per-call cache, latency, and real upstream cost telemetry.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub telemetry: Option<TelemetryOutput>,
}

impl From<SearchResult> for SearchToolOutput {
    fn from(res: SearchResult) -> Self {
        Self {
            query: res.query,
            method: res.method,
            results: res.results.into_iter().map(SearchHitOutput::from).collect(),
            decisions: convert_decisions(res.decisions),
            synthesis: res.synthesis.map(SearchSynthesisOutput::from),
            notes: res.notes,
            artifact_uri: None,
            telemetry: res.telemetry.map(TelemetryOutput::from),
        }
    }
}

/// One cited source returned beside an answer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct AnswerSourceOutput {
    /// Source title.
    pub title: String,
    /// Source URL.
    pub url: String,
}

impl From<AnswerSource> for AnswerSourceOutput {
    fn from(src: AnswerSource) -> Self {
        Self {
            title: src.title,
            url: src.url,
        }
    }
}

/// Structured output for the MCP `answer` tool.
#[derive(Clone, Debug, PartialEq, Serialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct AnswerToolOutput {
    /// Original question.
    pub question: String,
    /// Provider that answered the question.
    pub method: String,
    /// Synthesized answer prose.
    pub answer: String,
    /// Cited sources supporting the answer.
    pub sources: Vec<AnswerSourceOutput>,
    /// Diagnostic notes (skipped providers).
    pub notes: Vec<String>,
    /// Canonical session artifact resource URI (`lookup://artifacts/<id>`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub artifact_uri: Option<String>,
    /// Per-call cache, latency, and real upstream cost telemetry.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub telemetry: Option<TelemetryOutput>,
}

impl From<AnswerResult> for AnswerToolOutput {
    fn from(res: AnswerResult) -> Self {
        Self {
            question: res.question,
            method: res.method,
            answer: res.answer,
            sources: res
                .sources
                .into_iter()
                .map(AnswerSourceOutput::from)
                .collect(),
            notes: res.notes,
            artifact_uri: None,
            telemetry: res.telemetry.map(TelemetryOutput::from),
        }
    }
}

/// One discovered URL returned by the MCP `map` tool.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct MapLinkOutput {
    /// Normalized absolute HTTP(S) URL.
    pub url: String,
    /// Optional title or anchor text associated with this URL.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Discovery source (`llms-txt`, `sitemap`, `html-links`, or
    /// `firecrawl-map`).
    pub source: String,
}

impl From<MapLink> for MapLinkOutput {
    fn from(link: MapLink) -> Self {
        Self {
            url: link.url,
            title: link.title,
            source: link.source,
        }
    }
}

/// Structured output for the MCP `map` tool.
#[derive(Clone, Debug, PartialEq, Serialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct MapToolOutput {
    /// Normalized seed URL.
    pub url: String,
    /// Discovery method summary (`free-map` or `firecrawl-map`).
    pub method: String,
    /// Filtered, deduplicated, and bounded URLs.
    pub links: Vec<MapLinkOutput>,
    /// Diagnostic notes (fallback notices, skipped sources).
    pub notes: Vec<String>,
    /// Canonical session artifact resource URI (`lookup://artifacts/<id>`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub artifact_uri: Option<String>,
    /// Per-call cache, latency, and real upstream cost telemetry.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub telemetry: Option<TelemetryOutput>,
}

impl From<MapResult> for MapToolOutput {
    fn from(res: MapResult) -> Self {
        Self {
            url: res.url,
            method: res.method,
            links: res.links.into_iter().map(MapLinkOutput::from).collect(),
            notes: res.notes,
            artifact_uri: None,
            telemetry: res.telemetry.map(TelemetryOutput::from),
        }
    }
}

/// One page fetched during a bounded MCP `crawl`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct CrawledPageOutput {
    /// Normalized requested URL.
    pub url: String,
    /// Final URL after redirects or probes.
    pub final_url: String,
    /// BFS depth from seed (`0` for the seed URL).
    pub depth: usize,
    /// Fetch method that succeeded.
    pub method: String,
    /// Extracted Markdown or text content.
    pub body: String,
    /// Whether the response body hit the byte cap.
    pub truncated: bool,
    /// Per-page diagnostic notes.
    pub notes: Vec<String>,
}

impl From<CrawledPage> for CrawledPageOutput {
    fn from(page: CrawledPage) -> Self {
        Self {
            url: page.url,
            final_url: page.final_url,
            depth: page.depth,
            method: page.method,
            body: page.body,
            truncated: page.truncated,
            notes: page.notes,
        }
    }
}

/// Structured output for the MCP `crawl` tool.
#[derive(Clone, Debug, PartialEq, Serialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct CrawlToolOutput {
    /// Normalized seed URL.
    pub seed_url: String,
    /// Pages fetched within configured bounds, ordered by `(depth, url)`.
    pub pages: Vec<CrawledPageOutput>,
    /// Count of candidate URLs failed or skipped due to errors.
    pub failed_pages: usize,
    /// Diagnostic notes covering budget cutoffs or failed pages.
    pub notes: Vec<String>,
    /// Canonical session artifact resource URI (`lookup://artifacts/<id>`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub artifact_uri: Option<String>,
    /// Per-call cache, latency, and real upstream cost telemetry.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub telemetry: Option<TelemetryOutput>,
}

impl From<CrawlResult> for CrawlToolOutput {
    fn from(res: CrawlResult) -> Self {
        Self {
            seed_url: res.seed_url,
            pages: res.pages.into_iter().map(CrawledPageOutput::from).collect(),
            failed_pages: res.failed_pages,
            notes: res.notes,
            artifact_uri: None,
            telemetry: res.telemetry.map(TelemetryOutput::from),
        }
    }
}

/// Token usage reported by a decider provider.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct DecideUsageOutput {
    /// Billable input tokens evaluated.
    pub input_tokens: u64,
    /// Output tokens generated.
    pub output_tokens: u64,
}

impl From<DecideUsage> for DecideUsageOutput {
    fn from(usage: DecideUsage) -> Self {
        Self {
            input_tokens: usage.input_tokens,
            output_tokens: usage.output_tokens,
        }
    }
}

/// Structured warning emitted alongside decision answers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct DecisionWarningOutput {
    /// Machine-readable warning code.
    pub code: String,
    /// Human-readable explanation.
    pub message: String,
}

impl From<DecisionWarning> for DecisionWarningOutput {
    fn from(warn: DecisionWarning) -> Self {
        Self {
            code: warn.code,
            message: warn.message,
        }
    }
}

/// Structured output for the MCP `decide` tool.
#[derive(Clone, Debug, PartialEq, Serialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct DecideToolOutput {
    /// Provider that answered (`typesafe` or `perplexity`).
    pub provider: String,
    /// Model name echoed by the provider.
    pub model: String,
    /// Routing tier used (`short` or `long`).
    pub route: String,
    /// UTF-8 byte length of the evaluated `state`.
    pub state_bytes: usize,
    /// Calibrated answers keyed by question name.
    pub answers: BTreeMap<String, DecisionOutput>,
    /// Token usage when reported by the provider.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<DecideUsageOutput>,
    /// Structured warnings (for example `long_context_danger_zone`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<DecisionWarningOutput>,
    /// Diagnostic notes (skipped providers, failover notices).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
    /// Canonical session artifact resource URI (`lookup://artifacts/<id>`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub artifact_uri: Option<String>,
    /// Per-call cache, latency, and real upstream cost telemetry.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub telemetry: Option<TelemetryOutput>,
}

impl From<DecideResult> for DecideToolOutput {
    fn from(res: DecideResult) -> Self {
        Self {
            provider: res.provider,
            model: res.model,
            route: res.route.to_string(),
            state_bytes: res.state_bytes,
            answers: convert_decisions(res.answers),
            usage: res.usage.map(DecideUsageOutput::from),
            warnings: res
                .warnings
                .into_iter()
                .map(DecisionWarningOutput::from)
                .collect(),
            notes: res.notes,
            artifact_uri: None,
            telemetry: res.telemetry.map(TelemetryOutput::from),
        }
    }
}
