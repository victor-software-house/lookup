//! Shared Markdown rendering and text helpers used across `lookup-core`,
//! `lookup`, and `lookup-mcp`.

use std::{
    collections::{BTreeMap, HashSet},
    fmt::Write as _,
};

use url::Url;

use crate::{
    answer::AnswerSource,
    code::CodeHit,
    decisions::{DecideResult, DecisionAnswer},
    docs::DocsHit,
    firecrawl_batch::FirecrawlExtractResult,
    firecrawl_search::AlexandriaToolContract,
    pkg::PkgHit,
    research::ResearchResult,
    search::{SearchHit, SearchResult, SearchSynthesis},
};

/// Joins non-empty text blocks with blank lines (`\n\n`).
#[must_use]
pub fn join_paragraphs(parts: &[String]) -> String {
    let mut blocks = Vec::with_capacity(parts.len().saturating_mul(2));
    for (idx, part) in parts.iter().enumerate() {
        if idx > 0 {
            blocks.push("");
        }
        blocks.push(part.as_str());
    }
    blocks.join("\n")
}

/// Formats an escaped Markdown link `[title](<url>)` when `url` is a valid
/// HTTP(S) URL, or returns the escaped title text otherwise.
#[must_use]
pub fn format_markdown_link(title: &str, url: &str) -> String {
    let collapsed = title.split_whitespace().collect::<Vec<_>>().join(" ");
    let safe_title = collapsed
        .replace('\\', "\\\\")
        .replace('[', "\\[")
        .replace(']', "\\]");
    let trimmed = url.trim();
    match Url::parse(trimmed) {
        Ok(parsed)
            if matches!(parsed.scheme(), "http" | "https")
                && !trimmed.chars().any(char::is_whitespace)
                && !trimmed.contains('>') =>
        {
            let label = if safe_title.is_empty() { parsed.as_str() } else { safe_title.as_str() };
            format!("[{label}](<{}>)", parsed.as_str())
        }
        Ok(_) | Err(_) => safe_title,
    }
}

/// Appends a `## Decisions` section when `decisions` is non-empty.
pub fn append_decisions_section(
    lines: &mut Vec<String>,
    decisions: &BTreeMap<String, DecisionAnswer>,
) {
    if decisions.is_empty() {
        return;
    }
    if !lines.is_empty() {
        lines.push(String::new());
    }
    lines.push("## Decisions".to_owned());
    for (name, answer) in decisions {
        lines.push(format!("- {name}: {}", answer.summary()));
    }
}

/// Appends a `## Synthesis` and optional `### Grounding` section.
pub fn append_synthesis_section(lines: &mut Vec<String>, synthesis: &SearchSynthesis) {
    if !lines.is_empty() {
        lines.push(String::new());
    }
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

/// Renders the Markdown body (optional synthesis, optional decisions, and
/// ranked hits) shared by `lookup search`, `lookup synthesize`, and MCP
/// `search`/`synthesize`.
#[must_use]
pub fn render_search_body_markdown(
    results: &[SearchHit],
    decisions: &BTreeMap<String, DecisionAnswer>,
    synthesis: Option<&SearchSynthesis>,
) -> String {
    let mut lines = Vec::new();
    if let Some(syn) = synthesis {
        append_synthesis_section(&mut lines, syn);
    }
    append_decisions_section(&mut lines, decisions);
    if !results.is_empty() {
        if !lines.is_empty() {
            lines.push(String::new());
        }
        if synthesis.is_some() || !decisions.is_empty() {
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
    }
    lines.join("\n")
}

/// Renders discovered 0-credit Alexandria tool contracts as a Markdown
/// section (`## Alexandria Tools`), returning an empty string when none exist.
#[must_use]
pub fn render_alexandria_tools_markdown(tools: &[AlexandriaToolContract]) -> String {
    if tools.is_empty() {
        return String::new();
    }
    let mut lines = vec!["## Alexandria Tools".to_owned(), String::new()];
    for tool in tools {
        let mut entry = format!(
            "- `{}` / `{}`: {}",
            tool.provider, tool.capability, tool.description
        );
        if let Some(cost) = tool.credits_cost {
            let unit = if tool.per_record == Some(true) { "credits/record" } else { "credits" };
            let _ = write!(entry, " ({cost} {unit})");
        }
        lines.push(entry);
    }
    lines.join("\n")
}

/// Renders an answer prose block plus optional numbered `## Sources` list.
#[must_use]
pub fn render_answer_body_markdown(answer: &str, sources: &[AnswerSource]) -> String {
    let mut lines = vec![answer.to_owned()];
    if !sources.is_empty() {
        lines.push(String::new());
        lines.push("## Sources".to_owned());
        for (idx, src) in sources.iter().enumerate() {
            let link = format_markdown_link(&src.title, &src.url);
            lines.push(format!("{}. {link}", idx + 1));
        }
    }
    lines.join("\n")
}

/// Renders a [`DecideResult`] answer list and optional warnings into Markdown.
#[must_use]
pub fn render_decide_body_markdown(result: &DecideResult) -> String {
    let mut lines = Vec::new();
    for (name, answer) in &result.answers {
        lines.push(format!("- {name}: {}", answer.summary()));
    }
    if !result.warnings.is_empty() {
        if !lines.is_empty() {
            lines.push(String::new());
        }
        lines.push("## Warnings".to_owned());
        for warn in &result.warnings {
            lines.push(format!("- `{}`: {}", warn.code, warn.message));
        }
    }
    lines.join("\n")
}

/// Renders ranked [`CodeHit`] matches into clean Markdown shared by `lookup
/// code` and MCP `code`.
#[must_use]
pub fn render_code_body_markdown(results: &[CodeHit]) -> String {
    if results.is_empty() {
        return String::new();
    }
    let mut lines = Vec::new();
    for (idx, hit) in results.iter().enumerate() {
        if idx > 0 {
            lines.push(String::new());
        }
        let link = format_markdown_link(&hit.title, &hit.url);
        let mut header = format!("{}. {link}", idx + 1);
        if let Some(line) = hit.line {
            let _ = write!(header, " (L{line})");
        }
        if let Some(lang) = hit.language.as_deref().filter(|s| !s.is_empty()) {
            let _ = write!(header, " [{lang}]");
        }
        lines.push(header);
        if !hit.snippet.trim().is_empty() {
            let fence_lang = hit
                .language
                .as_deref()
                .map_or_else(String::new, |lang| lang.trim().to_ascii_lowercase());
            lines.push(format!("```{fence_lang}"));
            lines.push(hit.snippet.trim().to_owned());
            lines.push("```".to_owned());
        }
    }
    lines.join("\n")
}

/// Renders ranked [`PkgHit`] records into clean Markdown shared by `lookup pkg`
/// and MCP `pkg`.
#[must_use]
pub fn render_pkg_body_markdown(results: &[PkgHit]) -> String {
    if results.is_empty() {
        return String::new();
    }
    let mut lines = Vec::new();
    for (idx, hit) in results.iter().enumerate() {
        if idx > 0 {
            lines.push(String::new());
        }
        let label = hit
            .version
            .as_deref()
            .map_or_else(|| hit.name.clone(), |ver| format!("{} {ver}", hit.name));
        let link = format_markdown_link(&label, &hit.url);
        lines.push(format!("{}. {link} [{}]", idx + 1, hit.ecosystem));
        if !hit.description.trim().is_empty() {
            lines.push(format!("   {}", hit.description.trim()));
        }
        let mut meta = Vec::new();
        if let Some(lic) = hit.license.as_deref().filter(|s| !s.is_empty()) {
            meta.push(format!("license: {lic}"));
        }
        if let Some(dl) = hit.downloads {
            meta.push(format!("downloads: {dl}"));
        }
        if let Some(repo) = hit.repository.as_deref().filter(|s| !s.is_empty()) {
            meta.push(format!("repo: {repo}"));
        }
        if !meta.is_empty() {
            lines.push(format!("   {}", meta.join(" | ")));
        }
        for adv in &hit.advisories {
            let mut row = format!("   - Advisory `{}`: {}", adv.id, adv.summary);
            if let Some(fixed) = adv.fixed_in.as_deref().filter(|s| !s.is_empty()) {
                let _ = write!(row, " (fixed in {fixed})");
            }
            lines.push(row);
        }
    }
    lines.join("\n")
}

/// Renders ranked [`DocsHit`] records into clean Markdown shared by
/// `lookup docs` and MCP `docs`.
#[must_use]
pub fn render_docs_body_markdown(results: &[DocsHit]) -> String {
    if results.is_empty() {
        return String::new();
    }
    let mut lines = Vec::new();
    for (idx, hit) in results.iter().enumerate() {
        if idx > 0 {
            lines.push(String::new());
        }
        let link = format_markdown_link(&hit.title, &hit.url);
        let mut header = format!("{}. {link}", idx + 1);
        if let Some(category) = hit.category.as_deref().filter(|s| !s.is_empty()) {
            let _ = write!(header, " [{category}]");
        }
        if let Some(ver) = hit.version.as_deref().filter(|s| !s.is_empty()) {
            let _ = write!(header, " ({ver})");
        }
        lines.push(header);
        if !hit.snippet.trim().is_empty() {
            lines.push(hit.snippet.trim().to_owned());
        }
    }
    lines.join("\n")
}

/// Formats a compact plain-text state from [`SearchResult`] for post-search
/// `lookup search --decide` evaluation.
#[must_use]
pub fn format_search_evidence(result: &SearchResult) -> String {
    let mut parts = vec![format!("Query: {}", result.query)];
    if let Some(syn) = &result.synthesis {
        parts.push(["Synthesis:", syn.content.as_str()].join("\n"));
    }
    for (idx, hit) in result.results.iter().enumerate() {
        let mut lines = vec![format!("{}. {} ({})", idx + 1, hit.title, hit.url)];
        if let Some(date) = &hit.published_date {
            lines.push(format!("Published: {date}"));
        }
        if !hit.snippet.trim().is_empty() {
            lines.push(hit.snippet.trim().to_owned());
        }
        parts.push(lines.join("\n"));
    }
    join_paragraphs(&parts)
}

/// Renders a [`FirecrawlExtractResult`] JSON body into pretty Markdown shared
/// by `lookup extract` and MCP `extract`.
#[must_use]
pub fn render_extract_body_markdown(result: &FirecrawlExtractResult) -> String {
    serde_json::to_string_pretty(&result.extracted).map_or_else(
        |_| String::new(),
        |json| ["```json", json.as_str(), "```"].join("\n"),
    )
}

/// Renders a [`ResearchResult`] body, optional structured JSON payload, and
/// supporting citations into Markdown shared by `lookup research` and MCP
/// `research`.
#[must_use]
pub fn render_research_body_markdown(result: &ResearchResult) -> String {
    let mut sections = Vec::new();
    let trimmed = result.content.trim();
    let pretty_structured = result
        .structured
        .as_ref()
        .and_then(|value| serde_json::to_string_pretty(value).ok());
    if !trimmed.is_empty() && pretty_structured.as_deref() != Some(trimmed) {
        sections.push(trimmed.to_owned());
    }
    if let Some(pretty) = pretty_structured {
        sections.push(
            [
                "## Structured Output",
                "",
                "```json",
                pretty.as_str(),
                "```",
            ]
            .join("\n"),
        );
    }
    if !result.citations.is_empty() {
        let mut seen = HashSet::new();
        let mut lines = vec!["## Citations".to_owned(), String::new()];
        for (idx, cite) in result
            .citations
            .iter()
            .enumerate()
            .filter(|(_, cite)| seen.insert(cite.url.as_str()))
        {
            let label = cite
                .title
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(cite.url.as_str());
            lines.push(format!(
                "{}. {}",
                idx + 1,
                format_markdown_link(label, &cite.url)
            ));
        }
        sections.push(lines.join("\n"));
    }
    join_paragraphs(&sections)
}
