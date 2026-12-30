//! Clean Markdown, telemetry, and MCP `2026-07-28` `Resource` /
//! `ResourceTemplate` renderers for `lookup-mcp` tool responses.

use std::{collections::BTreeMap, fmt::Write as _};

use lookup_core::{
    answer::AnswerResult,
    cache::CallTelemetry,
    code::CodeResult,
    crawl::CrawlResult,
    decisions::{DecideResult, DecisionAnswer},
    docs::DocsResult,
    firecrawl_batch::FirecrawlExtractResult,
    map::MapResult,
    pkg::PkgResult,
    render::{
        append_decisions_section, render_alexandria_tools_markdown, render_answer_body_markdown,
        render_code_body_markdown, render_decide_body_markdown, render_docs_body_markdown,
        render_extract_body_markdown, render_pkg_body_markdown, render_research_body_markdown,
        render_search_body_markdown,
    },
    research::ResearchResult,
    search::SearchResult,
};
use rmcp::model::{Annotations, Resource, ResourceTemplate, Role};

use crate::{
    schema::{BatchFetchEntry, FetchToolOutput},
    store::{ARTIFACT_URI_PREFIX, ArtifactMeta, PAGE_URI_PREFIX, SessionArtifactStore, StoredPage},
};

/// Builds the MCP [`Resource`] metadata representing a retained session page
/// (`lookup://pages/<id>`), shared by `resources/list` and `resource_link`
/// blocks in `fetch` responses.
#[must_use]
pub(crate) fn page_resource(page: &StoredPage) -> Resource {
    let mut annotations = Annotations::default()
        .with_audience(vec![Role::User, Role::Assistant])
        .with_priority(0.8);
    if !page.created_at.is_empty() {
        annotations.last_modified = Some(page.created_at.clone());
    }
    let mut res = Resource::new(page.uri.clone(), page.id.clone())
        .with_title(page.result.final_url.clone())
        .with_description("Full fetched Markdown body retained for this MCP session")
        .with_mime_type("text/markdown")
        .with_annotations(annotations);
    if let Ok(size) = u64::try_from(page.result.body.len()) {
        res = res.with_size(size);
    }
    res
}

/// Builds the MCP [`Resource`] metadata representing a retained JSON call
/// artifact (`lookup://artifacts/<id>`), shared by `resources/list` and
/// `resource_link` blocks.
#[must_use]
pub(crate) fn artifact_resource(artifact: &ArtifactMeta) -> Resource {
    let mut annotations = Annotations::default()
        .with_audience(vec![Role::Assistant])
        .with_priority(0.3);
    if !artifact.created_at.is_empty() {
        annotations.last_modified = Some(artifact.created_at.clone());
    }
    let mut res = Resource::new(artifact.uri.clone(), artifact.id.clone())
        .with_title(artifact.title.clone())
        .with_description(format!(
            "Structured JSON snapshot for MCP `{}` call",
            artifact.tool
        ))
        .with_mime_type("application/json")
        .with_annotations(annotations);
    if let Ok(size) = u64::try_from(artifact.bytes) {
        res = res.with_size(size);
    }
    res
}

/// Builds the MCP `2026-07-28` [`ResourceTemplate`] definitions advertised by
/// `resources/templates/list`.
#[must_use]
pub(crate) fn resource_templates(artifacts: &SessionArtifactStore) -> Vec<ResourceTemplate> {
    let mut templates = vec![
        ResourceTemplate::new(format!("{PAGE_URI_PREFIX}{{id}}"), "session-page")
            .with_title("Session Page")
            .with_description(
                "Full fetched Markdown page retained in the bounded session LRU store",
            )
            .with_mime_type("text/markdown")
            .with_annotations(
                Annotations::default()
                    .with_audience(vec![Role::User, Role::Assistant])
                    .with_priority(0.8),
            ),
    ];
    if artifacts.is_enabled() {
        templates.push(
            ResourceTemplate::new(format!("{ARTIFACT_URI_PREFIX}{{id}}"), "call-artifact")
                .with_title("Call Artifact")
                .with_description(
                    "Bounded secret-free structured JSON snapshot of a completed lookup tool call",
                )
                .with_mime_type("application/json")
                .with_annotations(
                    Annotations::default()
                        .with_audience(vec![Role::Assistant])
                        .with_priority(0.3),
                ),
        );
    }
    templates
}

/// Formats one honest telemetry metadata line for Markdown headers.
#[must_use]
pub(crate) fn format_telemetry_line(telemetry: &CallTelemetry) -> String {
    let mut parts = vec![format!("cache={}", telemetry.cache_status.as_str())];
    if let Some(ms) = telemetry.duration_ms {
        parts.push(format!("{ms}ms"));
    }
    match (telemetry.cost_usd, telemetry.avoided_cost_usd) {
        (Some(cost), Some(avoided)) => {
            parts.push(format!("cost=${cost:.4} (avoided ${avoided:.4})"));
        }
        (Some(cost), None) => {
            parts.push(format!("cost=${cost:.4}"));
        }
        (None, Some(avoided)) => {
            parts.push(format!("avoided=${avoided:.4}"));
        }
        (None, None) => {}
    }
    format!("telemetry: {}", parts.join(", "))
}

fn format_core_telemetry(telemetry: Option<CallTelemetry>) -> Option<String> {
    telemetry.map(|value| format_telemetry_line(&value))
}

/// Renders one `fetch` payload into concise Markdown text (header metadata,
/// telemetry, continuation hint, optional `## Decisions`, optional
/// `## Highlights`, and body slice).
#[must_use]
pub(crate) fn render_fetch_markdown(
    payload: &FetchToolOutput,
    decisions: &BTreeMap<String, DecisionAnswer>,
) -> String {
    let mut lines = vec![
        format!("url: {}", payload.result.final_url),
        format!("method: {}", payload.result.method),
    ];
    if let Some(telemetry) = &payload.result.telemetry {
        lines.push(format_telemetry_line(telemetry));
    }
    if let Some(uri) = &payload.resource_uri {
        lines.push(format!("resource: {uri}"));
    }
    if let Some(artifact_uri) = &payload.artifact_uri {
        lines.push(format!("artifact: {artifact_uri}"));
    }
    if !payload.result.notes.is_empty() {
        lines.push(format!("notes: {}", payload.result.notes.join("; ")));
    }
    if let Some(next) = payload.window.next_offset {
        if let Some(id) = &payload.page_id {
            lines.push(format!(
                r#"continuation: call fetch with page_id="{id}" offset={next}"#
            ));
        } else {
            lines.push(format!(
                r#"continuation: call fetch with url="{}" offset={next}"#,
                payload.result.final_url
            ));
        }
    }
    append_decisions_section(&mut lines, decisions);
    if let Some(highlights) = &payload.result.highlights {
        lines.push(String::new());
        lines.push("## Highlights".to_owned());
        lines.push(String::new());
        lines.push(highlights.clone());
    }
    if !decisions.is_empty() || payload.result.highlights.is_some() {
        lines.push(String::new());
        lines.push("## Content".to_owned());
    }
    lines.push(String::new());
    lines.push(payload.result.body.clone());
    lines.join("\n")
}

/// Renders a batch `fetch` (`urls: [...]`) response into structured Markdown
/// preserving caller URL order.
#[must_use]
pub(crate) fn render_batch_fetch_markdown(
    items: &[(BatchFetchEntry, Option<BTreeMap<String, DecisionAnswer>>)],
    artifact_uri: Option<&str>,
) -> String {
    let succeeded = items
        .iter()
        .filter(|(item, _)| matches!(item, BatchFetchEntry::Page(_)))
        .count();
    let failed = items.len().saturating_sub(succeeded);
    let mut lines = vec![format!(
        "batch fetch: {succeeded} succeeded, {failed} failed ({} total)",
        items.len()
    )];
    if let Some(uri) = artifact_uri {
        lines.push(format!("artifact: {uri}"));
    }
    let empty_decisions = BTreeMap::new();
    for (idx, (item, decisions)) in items.iter().enumerate() {
        lines.push(String::new());
        match item {
            BatchFetchEntry::Page(page) => {
                lines.push(format!("## {}. {}", idx + 1, page.result.final_url));
                lines.push(String::new());
                lines.push(render_fetch_markdown(
                    page,
                    decisions.as_ref().unwrap_or(&empty_decisions),
                ));
            }
            BatchFetchEntry::Error { url, error } => {
                lines.push(format!("## {}. {url} (error)", idx + 1));
                lines.push(String::new());
                lines.push(format!("error: {error}"));
            }
        }
    }
    lines.join("\n")
}

/// Renders a `search` or `synthesize` result into clean Markdown covering
/// method, telemetry, notes/warnings, optional synthesis + grounding, optional
/// Decisions, and ranked hits with Markdown links.
#[must_use]
pub(crate) fn render_search_markdown(result: &SearchResult, artifact_uri: Option<&str>) -> String {
    let mut lines = vec![format!(
        "method: {} ({} results)",
        result.method,
        result.results.len()
    )];
    if let Some(line) = format_core_telemetry(result.telemetry) {
        lines.push(line);
    }
    if let Some(uri) = artifact_uri {
        lines.push(format!("artifact: {uri}"));
    }
    if !result.notes.is_empty() {
        lines.push(format!("notes: {}", result.notes.join("; ")));
    }
    let body = render_search_body_markdown(
        &result.results,
        &result.decisions,
        result.synthesis.as_ref(),
    );
    if !body.is_empty() {
        lines.push(String::new());
        lines.push(body);
    }
    let tools_md = render_alexandria_tools_markdown(&result.tools);
    if !tools_md.is_empty() {
        lines.push(String::new());
        lines.push(tools_md);
    }
    lines.join("\n")
}

/// Renders an `answer` result into clean Markdown with telemetry, notes, and
/// Markdown source links.
#[must_use]
pub(crate) fn render_answer_markdown(result: &AnswerResult, artifact_uri: Option<&str>) -> String {
    let mut lines = vec![format!("method: {}", result.method)];
    if let Some(line) = format_core_telemetry(result.telemetry) {
        lines.push(line);
    }
    if let Some(uri) = artifact_uri {
        lines.push(format!("artifact: {uri}"));
    }
    if !result.notes.is_empty() {
        lines.push(format!("notes: {}", result.notes.join("; ")));
    }
    lines.push(String::new());
    lines.push(render_answer_body_markdown(&result.answer, &result.sources));
    lines.join("\n")
}

/// Renders a `map` result into clean Markdown with telemetry and discovered
/// URLs.
#[must_use]
pub(crate) fn render_map_markdown(result: &MapResult, artifact_uri: Option<&str>) -> String {
    let mut lines = vec![format!(
        "method: {} ({} urls)",
        result.method,
        result.links.len()
    )];
    if let Some(line) = format_core_telemetry(result.telemetry) {
        lines.push(line);
    }
    if let Some(uri) = artifact_uri {
        lines.push(format!("artifact: {uri}"));
    }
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
    lines.join("\n")
}

/// Renders a `crawl` result into clean Markdown with telemetry and ordered
/// pages.
#[must_use]
pub(crate) fn render_crawl_markdown(result: &CrawlResult, artifact_uri: Option<&str>) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "seed: {} ({} pages fetched, {} failed)",
        result.seed_url,
        result.pages.len(),
        result.failed_pages
    );
    if let Some(line) = format_core_telemetry(result.telemetry) {
        let _ = writeln!(out, "{line}");
    }
    if let Some(uri) = artifact_uri {
        let _ = writeln!(out, "artifact: {uri}");
    }
    if !result.notes.is_empty() {
        let _ = writeln!(out, "notes: {}", result.notes.join("; "));
    }
    for (idx, page) in result.pages.iter().enumerate() {
        out.push('\n');
        let _ = writeln!(
            out,
            "## Page {} (depth {}, {}): {}",
            idx + 1,
            page.depth,
            page.page.method,
            page.page.final_url,
        );
        out.push('\n');
        out.push_str(&page.page.body);
        out.push('\n');
    }
    out
}

/// Renders a `decide` result into clean Markdown with provider/route metadata,
/// telemetry, calibrated answers, and warnings.
#[must_use]
pub(crate) fn render_decide_markdown(result: &DecideResult, artifact_uri: Option<&str>) -> String {
    let mut lines = vec![format!(
        "provider: {} ({}, {} route, {} bytes)",
        result.provider, result.model, result.route, result.state_bytes
    )];
    if let Some(line) = format_core_telemetry(result.telemetry) {
        lines.push(line);
    }
    if let Some(uri) = artifact_uri {
        lines.push(format!("artifact: {uri}"));
    }
    if let Some(usage) = result.usage {
        lines.push(format!(
            "usage: {} input tokens, {} output tokens",
            usage.input_tokens, usage.output_tokens
        ));
    }
    if !result.notes.is_empty() {
        lines.push(format!("notes: {}", result.notes.join("; ")));
    }
    let body = render_decide_body_markdown(result);
    if !body.is_empty() {
        lines.push(String::new());
        lines.push(body);
    }
    lines.join("\n")
}

/// Renders a `code` result into clean Markdown with engine metadata,
/// telemetry, notes, and fenced code hit snippets.
#[must_use]
pub(crate) fn render_code_markdown(result: &CodeResult, artifact_uri: Option<&str>) -> String {
    let mut lines = vec![format!(
        "method: {} ({}, {} results)",
        result.method,
        result.scope.as_str(),
        result.results.len()
    )];
    if let Some(line) = format_core_telemetry(result.telemetry) {
        lines.push(line);
    }
    if let Some(uri) = artifact_uri {
        lines.push(format!("artifact: {uri}"));
    }
    if !result.notes.is_empty() {
        lines.push(format!("notes: {}", result.notes.join("; ")));
    }
    let body = render_code_body_markdown(&result.results);
    if !body.is_empty() {
        lines.push(String::new());
        lines.push(body);
    }
    lines.join("\n")
}

/// Renders a `pkg` result into clean Markdown with provider metadata,
/// telemetry, notes, and structured package/advisory entries.
#[must_use]
pub(crate) fn render_pkg_markdown(result: &PkgResult, artifact_uri: Option<&str>) -> String {
    let mut lines = vec![format!(
        "method: {} ({} results)",
        result.method,
        result.results.len()
    )];
    if let Some(line) = format_core_telemetry(result.telemetry) {
        lines.push(line);
    }
    if let Some(uri) = artifact_uri {
        lines.push(format!("artifact: {uri}"));
    }
    if !result.notes.is_empty() {
        lines.push(format!("notes: {}", result.notes.join("; ")));
    }
    let body = render_pkg_body_markdown(&result.results);
    if !body.is_empty() {
        lines.push(String::new());
        lines.push(body);
    }
    lines.join("\n")
}

/// Renders a `docs` result into clean Markdown with provider metadata,
/// telemetry, notes, and documentation snippets.
#[must_use]
pub(crate) fn render_docs_markdown(result: &DocsResult, artifact_uri: Option<&str>) -> String {
    let mut lines = vec![format!(
        "method: {} ({} results)",
        result.method,
        result.results.len()
    )];
    if let Some(line) = format_core_telemetry(result.telemetry) {
        lines.push(line);
    }
    if let Some(uri) = artifact_uri {
        lines.push(format!("artifact: {uri}"));
    }
    if !result.notes.is_empty() {
        lines.push(format!("notes: {}", result.notes.join("; ")));
    }
    let body = render_docs_body_markdown(&result.results);
    if !body.is_empty() {
        lines.push(String::new());
        lines.push(body);
    }
    lines.join("\n")
}

/// Renders a Firecrawl `extract` result into clean Markdown with job metadata,
/// notes, and extracted JSON block.
#[must_use]
pub(crate) fn render_extract_markdown(
    result: &FirecrawlExtractResult,
    artifact_uri: Option<&str>,
) -> String {
    let mut lines = vec![format!(
        "job_id: {} ({} fields)",
        result.job_id,
        result.extracted.len()
    )];
    if let Some(tokens) = result.tokens_used {
        lines.push(format!("tokens_used: {tokens}"));
    }
    if let Some(uri) = artifact_uri {
        lines.push(format!("artifact: {uri}"));
    }
    if !result.notes.is_empty() {
        lines.push(format!("notes: {}", result.notes.join("; ")));
    }
    let body = render_extract_body_markdown(result);
    if !body.is_empty() {
        lines.push(String::new());
        lines.push(body);
    }
    lines.join("\n")
}

/// Renders a unified `research` result into clean Markdown with provider/mode
/// metadata, citations, and optional structured output.
#[must_use]
pub(crate) fn render_research_markdown(
    result: &ResearchResult,
    artifact_uri: Option<&str>,
) -> String {
    let mut lines = vec![format!(
        "provider: {} ({}, status: {}, id: {})",
        result.provider.as_str(),
        result.mode.as_str(),
        result.status,
        result.id
    )];
    if let Some(model) = &result.model {
        lines.push(format!("model: {model}"));
    }
    if let Some(cost) = result.cost_usd {
        lines.push(format!("cost_usd: {cost:.6}"));
    }
    if let Some(uri) = artifact_uri {
        lines.push(format!("artifact: {uri}"));
    }
    let body = render_research_body_markdown(result);
    if !body.is_empty() {
        lines.push(String::new());
        lines.push(body);
    }
    lines.join("\n")
}
