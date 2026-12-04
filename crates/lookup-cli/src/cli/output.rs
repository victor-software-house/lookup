//! Presentation types for `lookup` commands (`text`, `json`, `markdown`).

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt::Write as _;

use ctl_core::prelude::*;
use lookup_core::crawl::{CrawlResult, CrawledPage};
use lookup_core::credentials::ProviderStatus;
use lookup_core::map::{MapLink, MapResult};
use serde::Serialize;
use url::Url;

use crate::answer::{AnswerResult, AnswerSource};
use crate::fetch::FetchResult;
use crate::search::{SearchHit, SearchResult, SearchSynthesis};

/// Unified command output rendered by `ctl-core`.
#[derive(Debug, Serialize)]
#[serde(untagged)]
pub enum CommandOutput {
    /// Result of `lookup fetch`.
    Fetch(FetchOutput),
    /// Result of `lookup map`.
    Map(MapOutput),
    /// Result of `lookup crawl` or `lookup fetch --subpages`.
    Crawl(CrawlOutput),
    /// Result of `lookup search`.
    Search(SearchOutput),
    /// Result of `lookup answer`.
    Answer(AnswerOutput),
    /// Result of `lookup auth status`.
    AuthStatus(AuthStatusOutput),
    /// Result of `lookup cache path`.
    CachePath(CachePathOutput),
    /// Result of `lookup cache prune`.
    CachePrune(CachePruneOutput),
    /// Short status reply (`auth set/delete`, `cache clear`, `daemon`).
    Message(StatusOutput),
    /// Empty output used when stdio was owned by `lookup mcp`.
    Empty,
}

impl Present for CommandOutput {
    fn present(&self) -> Document {
        match self {
            Self::Fetch(out) => out.present(),
            Self::Map(out) => out.present(),
            Self::Crawl(out) => out.present(),
            Self::Search(out) => out.present(),
            Self::Answer(out) => out.present(),
            Self::AuthStatus(out) => out.present(),
            Self::CachePath(out) => out.present(),
            Self::CachePrune(out) => out.present(),
            Self::Message(out) => out.present(),
            Self::Empty => Document::new(),
        }
    }
}

/// Output payload for `lookup fetch`.
#[derive(Debug, Serialize)]
pub struct FetchOutput {
    /// Normalized requested URL.
    pub url: String,
    /// Final URL after redirects or alternate probes.
    pub final_url: String,
    /// Resolved media type.
    pub content_type: String,
    /// Free or paid fetch method that succeeded.
    pub method: String,
    /// Whether the body was truncated.
    pub truncated: bool,
    /// Optional query-focused highlight excerpts returned alongside
    /// [`Self::body`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub highlights: Option<String>,
    /// Diagnostic notes.
    pub notes: Vec<String>,
    /// Extracted body content.
    pub body: String,
}

impl From<FetchResult> for FetchOutput {
    fn from(result: FetchResult) -> Self {
        Self {
            url: result.url,
            final_url: result.final_url,
            content_type: result.content_type,
            method: result.method,
            truncated: result.truncated,
            highlights: result.highlights,
            notes: result.notes,
            body: result.body,
        }
    }
}

impl Present for FetchOutput {
    fn present(&self) -> Document {
        let mut fields = Fields::new()
            .row("url", self.url.as_str())
            .row("final_url", self.final_url.as_str())
            .row("content_type", self.content_type.as_str())
            .row("method", self.method.as_str());
        if self.truncated {
            fields = fields.row("truncated", "true");
        }
        if !self.notes.is_empty() {
            fields = fields.row("notes", self.notes.join("; "));
        }
        let body = self.highlights.as_ref().map_or_else(
            || Cow::Borrowed(self.body.as_str()),
            |highlights| {
                Cow::Owned(
                    [
                        "## Highlights",
                        "",
                        highlights.as_str(),
                        "",
                        "## Content",
                        "",
                        self.body.as_str(),
                    ]
                    .join("\n"),
                )
            },
        );
        Document::new().fields(fields).verbatim(body.as_ref())
    }
}

/// Output payload for `lookup search` and `lookup synthesize`.
#[derive(Debug, Serialize)]
pub struct SearchOutput {
    /// Query submitted.
    pub query: String,
    /// Provider and mode that answered.
    pub method: String,
    /// Ranked hits.
    pub results: Vec<SearchHit>,
    /// Exa Decisions answers keyed by question name, when present.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub decisions: BTreeMap<String, String>,
    /// Structured Exa synthesis output and field-level grounding, when
    /// present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub synthesis: Option<SearchSynthesis>,
    /// Diagnostic notes (skipped providers, Exa warnings and notices).
    pub notes: Vec<String>,
}

impl From<SearchResult> for SearchOutput {
    fn from(result: SearchResult) -> Self {
        Self {
            query: result.query,
            method: result.method,
            results: result.results,
            decisions: result.decisions,
            synthesis: result.synthesis,
            notes: result.notes,
        }
    }
}

impl Present for SearchOutput {
    fn present(&self) -> Document {
        let mut fields = Fields::new()
            .row("query", self.query.as_str())
            .row("method", self.method.as_str())
            .row("results", self.results.len().to_string());
        if !self.notes.is_empty() {
            fields = fields.row("notes", self.notes.join("; "));
        }
        let body = render_search_markdown(&self.results, &self.decisions, self.synthesis.as_ref());
        Document::new().fields(fields).verbatim(body)
    }
}

fn format_markdown_link(title: &str, url: &str) -> String {
    let collapsed = title.split_whitespace().collect::<Vec<_>>().join(" ");
    let safe_title = collapsed
        .replace('\\', "\\\\")
        .replace('[', "\\[")
        .replace(']', "\\]");
    match Url::parse(url.trim()) {
        Ok(parsed) if matches!(parsed.scheme(), "http" | "https") => {
            format!("[{safe_title}](<{}>)", parsed.as_str())
        }
        Ok(_) | Err(_) => safe_title,
    }
}

fn render_search_markdown(
    results: &[SearchHit],
    decisions: &BTreeMap<String, String>,
    synthesis: Option<&SearchSynthesis>,
) -> String {
    let mut lines = Vec::new();
    if let Some(syn) = synthesis {
        lines.push("## Synthesis".to_owned());
        lines.push(String::new());
        lines.push(syn.content.clone());
        if !syn.grounding.is_empty() {
            lines.push(String::new());
            lines.push("### Grounding".to_owned());
            for item in &syn.grounding {
                let cites = item
                    .citations
                    .iter()
                    .map(|c| format_markdown_link(&c.title, &c.url))
                    .collect::<Vec<_>>()
                    .join(", ");
                if cites.is_empty() {
                    lines.push(format!(
                        "- `{}` (confidence: {})",
                        item.field, item.confidence
                    ));
                } else {
                    lines.push(format!(
                        "- `{}` (confidence: {}): {cites}",
                        item.field, item.confidence
                    ));
                }
            }
        }
        lines.push(String::new());
    }
    if !decisions.is_empty() {
        lines.push("## Decisions".to_owned());
        for (name, verdict) in decisions {
            lines.push(format!("- {name}: {verdict}"));
        }
        lines.push(String::new());
    }
    if !results.is_empty() && (synthesis.is_some() || !decisions.is_empty()) {
        lines.push("## Results".to_owned());
        lines.push(String::new());
    }
    for (idx, hit) in results.iter().enumerate() {
        let link = format_markdown_link(&hit.title, &hit.url);
        lines.push(format!("{}. {link}", idx + 1));
        if let Some(date) = &hit.published_date {
            lines.push(format!("   Published: {date}"));
        }
        if !hit.snippet.trim().is_empty() {
            lines.push(format!("   {}", hit.snippet.trim()));
        }
    }
    lines.join("\n")
}

/// Output payload for `lookup answer`.
#[derive(Debug, Serialize)]
pub struct AnswerOutput {
    /// Original question.
    pub question: String,
    /// Provider that answered.
    pub method: String,
    /// Answer prose.
    pub answer: String,
    /// Supporting sources.
    pub sources: Vec<AnswerSource>,
    /// Diagnostic notes.
    pub notes: Vec<String>,
}

impl From<AnswerResult> for AnswerOutput {
    fn from(result: AnswerResult) -> Self {
        Self {
            question: result.question,
            method: result.method,
            answer: result.answer,
            sources: result.sources,
            notes: result.notes,
        }
    }
}

impl Present for AnswerOutput {
    fn present(&self) -> Document {
        let mut fields = Fields::new()
            .row("question", self.question.as_str())
            .row("method", self.method.as_str())
            .row("sources", self.sources.len().to_string());
        if !self.notes.is_empty() {
            fields = fields.row("notes", self.notes.join("; "));
        }
        let mut verbatim = self.answer.clone();
        if !self.sources.is_empty() {
            verbatim.push('\n');
            verbatim.push('\n');
            verbatim.push_str("## Sources");
            for (idx, src) in self.sources.iter().enumerate() {
                verbatim.push('\n');
                let link = format_markdown_link(&src.title, &src.url);
                let _ = write!(verbatim, "{}. {link}", idx + 1);
            }
        }
        Document::new().fields(fields).verbatim(verbatim)
    }
}

/// Output payload for `lookup cache path`.
#[derive(Debug, Serialize)]
pub struct CachePathOutput {
    /// Cache directory path.
    pub path: String,
    /// Number of stored entries.
    pub entries: u64,
    /// Total bytes on disk.
    pub bytes: u64,
}

impl Present for CachePathOutput {
    fn present(&self) -> Document {
        Document::new().fields(
            Fields::new()
                .row("path", self.path.as_str())
                .row("entries", self.entries.to_string())
                .row("bytes", self.bytes.to_string()),
        )
    }
}

/// Output payload for `lookup cache prune`.
#[derive(Debug, Serialize)]
pub struct CachePruneOutput {
    /// Cache directory path.
    pub path: String,
    /// Entries before pruning.
    pub before_entries: u64,
    /// Entries after pruning.
    pub after_entries: u64,
    /// Bytes before pruning.
    pub before_bytes: u64,
    /// Bytes after pruning.
    pub after_bytes: u64,
    /// Entries removed due to expiry.
    pub expired_removed: u64,
    /// Entries removed due to staleness/inactivity.
    pub unused_removed: u64,
    /// Entries removed to meet the byte cap.
    pub capacity_removed: u64,
}

impl Present for CachePruneOutput {
    fn present(&self) -> Document {
        Document::new().fields(
            Fields::new()
                .row("path", self.path.as_str())
                .row("before_entries", self.before_entries.to_string())
                .row("after_entries", self.after_entries.to_string())
                .row("expired_removed", self.expired_removed.to_string())
                .row("unused_removed", self.unused_removed.to_string())
                .row("capacity_removed", self.capacity_removed.to_string()),
        )
    }
}

/// Output payload for `lookup map`.
#[derive(Debug, Serialize)]
pub struct MapOutput {
    /// Normalized seed URL.
    pub url: String,
    /// Discovery method (`free-map` or `firecrawl-map`).
    pub method: String,
    /// Discovered URLs.
    pub links: Vec<MapLink>,
    /// Diagnostic notes.
    pub notes: Vec<String>,
}

impl From<MapResult> for MapOutput {
    fn from(result: MapResult) -> Self {
        Self {
            url: result.url,
            method: result.method,
            links: result.links,
            notes: result.notes,
        }
    }
}

impl Present for MapOutput {
    fn present(&self) -> Document {
        let mut fields = Fields::new()
            .row("url", self.url.as_str())
            .row("method", self.method.as_str())
            .row("links", self.links.len().to_string());
        if !self.notes.is_empty() {
            fields = fields.row("notes", self.notes.join("; "));
        }
        let mut body = String::new();
        for (idx, link) in self.links.iter().enumerate() {
            if idx > 0 {
                body.push('\n');
            }
            match link.title.as_deref() {
                Some(title) => {
                    let _ = write!(
                        body,
                        "{}. {} ({})",
                        idx + 1,
                        format_markdown_link(title, &link.url),
                        link.source
                    );
                }
                None => {
                    let _ = write!(body, "{}. {} ({})", idx + 1, link.url, link.source);
                }
            }
        }
        Document::new().fields(fields).verbatim(body)
    }
}

/// Output payload for `lookup crawl` and `lookup fetch --subpages`.
#[derive(Debug, Serialize)]
pub struct CrawlOutput {
    /// Normalized seed URL.
    pub seed_url: String,
    /// Pages fetched within bounds.
    pub pages: Vec<CrawledPage>,
    /// Count of failed or skipped URLs.
    pub failed_pages: usize,
    /// Diagnostic notes.
    pub notes: Vec<String>,
}

impl From<CrawlResult> for CrawlOutput {
    fn from(result: CrawlResult) -> Self {
        Self {
            seed_url: result.seed_url,
            pages: result.pages,
            failed_pages: result.failed_pages,
            notes: result.notes,
        }
    }
}

impl Present for CrawlOutput {
    fn present(&self) -> Document {
        let mut fields = Fields::new()
            .row("seed_url", self.seed_url.as_str())
            .row("pages", self.pages.len().to_string())
            .row("failed_pages", self.failed_pages.to_string());
        if !self.notes.is_empty() {
            fields = fields.row("notes", self.notes.join("; "));
        }
        let mut body = String::new();
        for (idx, page) in self.pages.iter().enumerate() {
            if idx > 0 {
                body.push('\n');
                body.push('\n');
            }
            let _ = writeln!(
                body,
                "## Page {} (depth {}, {}): {}",
                idx + 1,
                page.depth,
                page.method,
                page.final_url
            );
            body.push('\n');
            body.push_str(&page.body);
        }
        Document::new().fields(fields).verbatim(body)
    }
}

/// Output payload for `lookup auth status`. Never includes secret values.
#[derive(Debug, Serialize)]
pub struct AuthStatusOutput {
    /// Per-provider availability and non-sensitive source metadata.
    pub providers: Vec<ProviderStatus>,
}

impl Present for AuthStatusOutput {
    fn present(&self) -> Document {
        let mut fields = Fields::new();
        for entry in &self.providers {
            let state = if entry.configured { "configured" } else { "missing" };
            fields = fields.row(
                entry.provider.as_str(),
                format!("{state} ({}, {})", entry.source, entry.env_var),
            );
        }
        Document::new().fields(fields)
    }
}

/// Output payload for status commands (`auth set/delete`, `cache clear`,
/// `daemon`).
#[derive(Debug, Serialize)]
pub struct StatusOutput {
    /// Status string.
    pub status: String,
    /// Optional path associated with the action.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

impl Present for StatusOutput {
    fn present(&self) -> Document {
        let mut fields = Fields::new().row("status", self.status.as_str());
        if let Some(path) = &self.path {
            fields = fields.row("path", path.as_str());
        }
        Document::new().fields(fields)
    }
}
