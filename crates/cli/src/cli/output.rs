//! Presentation types for `lookup` commands (`text`, `json`, `markdown`).

use std::collections::BTreeMap;
use std::fmt::Write as _;

use ctl_core::prelude::*;
use ctl_core::shell::Script;
use lookup_core::cache::CallTelemetry;
use lookup_core::crawl::CrawlResult;
use lookup_core::credentials::ProviderStatus;
use lookup_core::decisions::{DecideResult, DecisionAnswer};
use lookup_core::map::MapResult;
use lookup_core::render::{
    append_decisions_section, format_markdown_link, render_answer_body_markdown,
    render_decide_body_markdown, render_search_body_markdown,
};
use serde::Serialize;

use crate::answer::AnswerResult;
use crate::fetch::FetchResult;
use crate::search::SearchResult;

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
    /// Result of `lookup search` or `lookup synthesize`.
    Search(SearchOutput),
    /// Result of `lookup answer`.
    Answer(AnswerOutput),
    /// Result of `lookup decide`.
    Decide(DecideOutput),
    /// Result of `lookup auth status`.
    AuthStatus(AuthStatusOutput),
    /// Result of `lookup cache path`.
    CachePath(CachePathOutput),
    /// Result of `lookup cache prune`.
    CachePrune(CachePruneOutput),
    /// Short status reply (`auth set/delete`, `cache clear`, `daemon`).
    Message(StatusOutput),
    /// Shell completion script emitted by `lookup completion <shell>`.
    Script(Script),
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
            Self::Decide(out) => out.present(),
            Self::AuthStatus(out) => out.present(),
            Self::CachePath(out) => out.present(),
            Self::CachePrune(out) => out.present(),
            Self::Message(out) => out.present(),
            Self::Script(script) => script.present(),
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
    /// Typed calibrated decision answers evaluated against the full page body
    /// when `--decide` is passed.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub decisions: BTreeMap<String, DecisionAnswer>,
    /// Diagnostic notes.
    pub notes: Vec<String>,
    /// Per-call cache, latency, and real upstream cost telemetry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub telemetry: Option<CallTelemetry>,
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
            decisions: result.decisions,
            notes: result.notes,
            telemetry: result.telemetry,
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
        let mut lines = Vec::new();
        append_decisions_section(&mut lines, &self.decisions);
        if let Some(highlights) = &self.highlights {
            if !lines.is_empty() {
                lines.push(String::new());
            }
            lines.push("## Highlights".to_owned());
            lines.push(String::new());
            lines.push(highlights.clone());
        }
        let body = if lines.is_empty() {
            self.body.clone()
        } else {
            lines.push(String::new());
            lines.push("## Content".to_owned());
            lines.push(String::new());
            lines.push(self.body.clone());
            lines.join("\n")
        };
        Document::new().fields(fields).verbatim(body)
    }
}

/// Output payload for `lookup search` and `lookup synthesize`.
#[derive(Debug, Serialize)]
#[serde(transparent)]
pub struct SearchOutput(pub SearchResult);

impl From<SearchResult> for SearchOutput {
    fn from(result: SearchResult) -> Self {
        Self(result)
    }
}

impl Present for SearchOutput {
    fn present(&self) -> Document {
        let res = &self.0;
        let mut fields = Fields::new()
            .row("query", res.query.as_str())
            .row("method", res.method.as_str())
            .row("results", res.results.len().to_string());
        if !res.notes.is_empty() {
            fields = fields.row("notes", res.notes.join("; "));
        }
        let body =
            render_search_body_markdown(&res.results, &res.decisions, res.synthesis.as_ref());
        Document::new().fields(fields).verbatim(body)
    }
}

/// Output payload for `lookup answer`.
#[derive(Debug, Serialize)]
#[serde(transparent)]
pub struct AnswerOutput(pub AnswerResult);

impl From<AnswerResult> for AnswerOutput {
    fn from(result: AnswerResult) -> Self {
        Self(result)
    }
}

impl Present for AnswerOutput {
    fn present(&self) -> Document {
        let res = &self.0;
        let mut fields = Fields::new()
            .row("question", res.question.as_str())
            .row("method", res.method.as_str())
            .row("sources", res.sources.len().to_string());
        if !res.notes.is_empty() {
            fields = fields.row("notes", res.notes.join("; "));
        }
        let body = render_answer_body_markdown(&res.answer, &res.sources);
        Document::new().fields(fields).verbatim(body)
    }
}

/// Output payload for `lookup decide`.
#[derive(Debug, Serialize)]
#[serde(transparent)]
pub struct DecideOutput(pub DecideResult);

impl From<DecideResult> for DecideOutput {
    fn from(result: DecideResult) -> Self {
        Self(result)
    }
}

impl Present for DecideOutput {
    fn present(&self) -> Document {
        let res = &self.0;
        let mut fields = Fields::new()
            .row("provider", res.provider.as_str())
            .row("model", res.model.as_str())
            .row("route", res.route.to_string())
            .row("state_bytes", res.state_bytes.to_string())
            .row("answers", res.answers.len().to_string());
        if let Some(usage) = res.usage {
            fields = fields.row(
                "usage",
                format!("{} in / {} out", usage.input_tokens, usage.output_tokens),
            );
        }
        if !res.notes.is_empty() {
            fields = fields.row("notes", res.notes.join("; "));
        }
        let body = render_decide_body_markdown(res);
        Document::new().fields(fields).verbatim(body)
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
#[serde(transparent)]
pub struct MapOutput(pub MapResult);

impl From<MapResult> for MapOutput {
    fn from(result: MapResult) -> Self {
        Self(result)
    }
}

impl Present for MapOutput {
    fn present(&self) -> Document {
        let res = &self.0;
        let mut fields = Fields::new()
            .row("url", res.url.as_str())
            .row("method", res.method.as_str())
            .row("links", res.links.len().to_string());
        if !res.notes.is_empty() {
            fields = fields.row("notes", res.notes.join("; "));
        }
        let mut body = String::new();
        for (idx, link) in res.links.iter().enumerate() {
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
#[serde(transparent)]
pub struct CrawlOutput(pub CrawlResult);

impl From<CrawlResult> for CrawlOutput {
    fn from(result: CrawlResult) -> Self {
        Self(result)
    }
}

impl Present for CrawlOutput {
    fn present(&self) -> Document {
        let res = &self.0;
        let mut fields = Fields::new()
            .row("seed_url", res.seed_url.as_str())
            .row("pages", res.pages.len().to_string())
            .row("failed_pages", res.failed_pages.to_string());
        if !res.notes.is_empty() {
            fields = fields.row("notes", res.notes.join("; "));
        }
        let mut body = String::new();
        for (idx, page) in res.pages.iter().enumerate() {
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
