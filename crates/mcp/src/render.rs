//! Clean Markdown and MCP `Resource` renderers for `lookup-mcp` tool responses.

use lookup_core::answer::AnswerResult;
use lookup_core::decisions::DecideResult;
use lookup_core::render::{
    append_decisions_section, render_answer_body_markdown, render_decide_body_markdown,
    render_search_body_markdown,
};
use lookup_core::search::SearchResult;
use rmcp::model::Resource;

use crate::FetchToolOutput;
use crate::store::StoredPage;
use crate::tools::BatchFetchItem;

/// Builds the MCP [`Resource`] metadata representing a retained session page
/// (`lookup-page://<id>`), shared by `resources/list` and `resource_link`
/// blocks in `fetch` responses.
#[must_use]
pub(crate) fn page_resource(page: &StoredPage) -> Resource {
    let mut res = Resource::new(page.uri.clone(), page.id.clone());
    res.title = Some(page.result.final_url.clone());
    res.mime_type = Some("text/markdown".to_owned());
    res.size = u64::try_from(page.result.body.len()).ok();
    res
}

/// Renders one `fetch` payload into concise Markdown text (header metadata,
/// continuation hint, optional `## Decisions`, optional `## Highlights`, and
/// body slice).
#[must_use]
pub(crate) fn render_fetch_markdown(payload: &FetchToolOutput) -> String {
    let mut lines = vec![
        format!("url: {}", payload.final_url),
        format!("method: {}", payload.method),
    ];
    if let Some(uri) = &payload.resource_uri {
        lines.push(format!("resource: {uri}"));
    }
    if !payload.notes.is_empty() {
        lines.push(format!("notes: {}", payload.notes.join("; ")));
    }
    if let Some(next) = payload.next_offset {
        if let Some(id) = &payload.page_id {
            lines.push(format!(
                r#"continuation: call fetch with page_id="{id}" offset={next}"#
            ));
        } else {
            lines.push(format!(
                r#"continuation: call fetch with url="{}" offset={next}"#,
                payload.final_url
            ));
        }
    }
    append_decisions_section(&mut lines, &payload.decisions);
    if let Some(highlights) = &payload.highlights {
        lines.push(String::new());
        lines.push("## Highlights".to_owned());
        lines.push(String::new());
        lines.push(highlights.clone());
    }
    if !payload.decisions.is_empty() || payload.highlights.is_some() {
        lines.push(String::new());
        lines.push("## Content".to_owned());
    }
    lines.push(String::new());
    lines.push(payload.body.clone());
    lines.join("\n")
}

/// Renders a batch `fetch` (`urls: [...]`) response into structured Markdown
/// preserving caller URL order.
#[must_use]
pub(crate) fn render_batch_fetch_markdown(items: &[BatchFetchItem]) -> String {
    let succeeded = items
        .iter()
        .filter(|item| matches!(item, BatchFetchItem::Page(_)))
        .count();
    let failed = items.len().saturating_sub(succeeded);
    let mut lines = vec![format!(
        "batch fetch: {succeeded} succeeded, {failed} failed ({} total)",
        items.len()
    )];
    for (idx, item) in items.iter().enumerate() {
        lines.push(String::new());
        match item {
            BatchFetchItem::Page(page) => {
                lines.push(format!("## {}. {}", idx + 1, page.final_url));
                lines.push(String::new());
                lines.push(render_fetch_markdown(page));
            }
            BatchFetchItem::Error { url, error } => {
                lines.push(format!("## {}. {url} (error)", idx + 1));
                lines.push(String::new());
                lines.push(format!("error: {error}"));
            }
        }
    }
    lines.join("\n")
}

/// Renders a `search` or `synthesize` result into clean Markdown covering
/// method, notes/warnings, optional synthesis + grounding, optional Decisions,
/// and ranked hits with Markdown links.
#[must_use]
pub(crate) fn render_search_markdown(result: &SearchResult) -> String {
    let mut lines = vec![format!(
        "method: {} ({} results)",
        result.method,
        result.results.len()
    )];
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
    lines.join("\n")
}

/// Renders an `answer` result into clean Markdown with notes and Markdown
/// source links.
#[must_use]
pub(crate) fn render_answer_markdown(result: &AnswerResult) -> String {
    let mut lines = vec![format!("method: {}", result.method)];
    if !result.notes.is_empty() {
        lines.push(format!("notes: {}", result.notes.join("; ")));
    }
    lines.push(String::new());
    lines.push(render_answer_body_markdown(&result.answer, &result.sources));
    lines.join("\n")
}

/// Renders a `decide` result into clean Markdown with provider/route metadata,
/// calibrated answers, and warnings.
#[must_use]
pub(crate) fn render_decide_markdown(result: &DecideResult) -> String {
    let mut lines = vec![format!(
        "provider: {} ({}, {} route, {} bytes)",
        result.provider, result.model, result.route, result.state_bytes
    )];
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
