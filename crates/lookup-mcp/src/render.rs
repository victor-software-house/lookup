//! Clean Markdown and MCP `Resource` renderers for `lookup-mcp` tool responses.

use lookup_core::answer::AnswerResult;
use lookup_core::search::{SearchResult, SearchSynthesis};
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
/// continuation hint, optional `## Highlights`, and body slice).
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
    if let Some(highlights) = &payload.highlights {
        lines.push(String::new());
        lines.push("## Highlights".to_owned());
        lines.push(String::new());
        lines.push(highlights.clone());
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
/// method, notes/warnings, optional synthesis + grounding, optional Exa
/// Decisions, and ranked hits with Markdown links.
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
    if let Some(synthesis) = &result.synthesis {
        append_synthesis_section(&mut lines, synthesis);
    }
    if !result.decisions.is_empty() {
        lines.push(String::new());
        lines.push("## Decisions".to_owned());
        for (name, verdict) in &result.decisions {
            lines.push(format!("- {name}: {verdict}"));
        }
    }
    if !result.results.is_empty() {
        lines.push(String::new());
        if result.synthesis.is_some() || !result.decisions.is_empty() {
            lines.push("## Results".to_owned());
            lines.push(String::new());
        }
        for (idx, hit) in result.results.iter().enumerate() {
            let link = format_markdown_link(&hit.title, &hit.url);
            lines.push(format!("{}. {link}", idx + 1));
            if let Some(date) = &hit.published_date {
                lines.push(format!("   Published: {date}"));
            }
            if !hit.snippet.trim().is_empty() {
                lines.push(format!("   {}", hit.snippet.trim()));
            }
        }
    }
    lines.join("\n")
}

fn append_synthesis_section(lines: &mut Vec<String>, synthesis: &SearchSynthesis) {
    lines.push(String::new());
    lines.push("## Synthesis".to_owned());
    lines.push(String::new());
    lines.push(synthesis.content.clone());
    if !synthesis.grounding.is_empty() {
        lines.push(String::new());
        lines.push("### Grounding".to_owned());
        for item in &synthesis.grounding {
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
    lines.push(result.answer.clone());
    if !result.sources.is_empty() {
        lines.push(String::new());
        lines.push("## Sources".to_owned());
        for (idx, src) in result.sources.iter().enumerate() {
            let link = format_markdown_link(&src.title, &src.url);
            lines.push(format!("{}. {link}", idx + 1));
        }
    }
    lines.join("\n")
}

fn format_markdown_link(title: &str, url: &str) -> String {
    let collapsed = title.split_whitespace().collect::<Vec<_>>().join(" ");
    let safe_title = collapsed
        .replace('\\', "\\\\")
        .replace('[', "\\[")
        .replace(']', "\\]");
    let trimmed = url.trim();
    let is_http = trimmed.starts_with("https://") || trimmed.starts_with("http://");
    if is_http && !trimmed.chars().any(char::is_whitespace) && !trimmed.contains('>') {
        let label = if safe_title.is_empty() { trimmed } else { safe_title.as_str() };
        format!("[{label}](<{trimmed}>)")
    } else {
        safe_title
    }
}
