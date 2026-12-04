//! Knowledge, research, and standards site handlers (`stackoverflow`,
//! `wikipedia`, `arxiv`, and `rfc`).

use std::collections::HashMap;
use std::fmt::Write as _;

use serde::Deserialize;
use url::Url;
use yolowhtml::{Options as YoloOptions, process as yolo_process};

use super::{
    SiteContext, SiteMatch, SiteOutput, html_fragment_to_markdown, is_safe_segment, join_base,
    push_paragraph,
};
use crate::fetch::FetchResult;

pub(super) fn match_knowledge_site(host: &str, segments: &[&str]) -> Option<SiteMatch> {
    if let Some(site_param) = match_stackexchange_host(host)
        && matches!(segments.first().copied(), Some("questions" | "q"))
    {
        let question_id = segments.get(1)?.parse::<u64>().ok()?;
        return Some(SiteMatch::StackOverflow {
            site_param,
            question_id,
        });
    }

    if let Some(lang) = match_wikipedia_lang(host)
        && segments.first().copied() == Some("wiki")
        && let Some(title) = segments.get(1)
        && is_safe_segment(title)
    {
        return Some(SiteMatch::Wikipedia {
            lang,
            title: (*title).to_owned(),
        });
    }

    if (host == "arxiv.org" || host == "www.arxiv.org")
        && matches!(segments.first().copied(), Some("abs" | "pdf" | "html"))
        && segments.len() >= 2
        && segments[1..].iter().all(|s| is_safe_segment(s))
    {
        let raw = segments[1..].join("/");
        let id = raw.trim_end_matches(".pdf").to_owned();
        if !id.is_empty() {
            return Some(SiteMatch::Arxiv { id });
        }
    }

    if let Some(number) = match_rfc(host, segments) {
        return Some(SiteMatch::Rfc { number });
    }

    None
}

fn match_stackexchange_host(host: &str) -> Option<String> {
    let normalized = host.strip_prefix("www.").unwrap_or(host);
    match normalized {
        "stackoverflow.com" => Some("stackoverflow".to_owned()),
        "superuser.com" => Some("superuser".to_owned()),
        "serverfault.com" => Some("serverfault".to_owned()),
        "askubuntu.com" => Some("askubuntu".to_owned()),
        other => other
            .strip_suffix(".stackexchange.com")
            .filter(|sub| !sub.is_empty() && !sub.contains('.'))
            .map(ToOwned::to_owned),
    }
}

fn match_wikipedia_lang(host: &str) -> Option<String> {
    let prefix = host.strip_suffix(".wikipedia.org")?;
    let lang = prefix.strip_suffix(".m").unwrap_or(prefix);
    (!lang.is_empty() && lang.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'))
        .then(|| lang.to_owned())
}

fn match_rfc(host: &str, segments: &[&str]) -> Option<u32> {
    match host {
        "rfc-editor.org" | "www.rfc-editor.org" => {
            matches!(segments.first().copied(), Some("rfc" | "info"))
                .then(|| segments.get(1).copied().and_then(parse_rfc_segment))
                .flatten()
        }
        "datatracker.ietf.org" => {
            if segments.first().copied() != Some("doc") {
                return None;
            }
            if segments.get(1).copied() == Some("html") {
                parse_rfc_segment(segments.get(2)?)
            } else {
                parse_rfc_segment(segments.get(1)?)
            }
        }
        _ => None,
    }
}

fn parse_rfc_segment(seg: &str) -> Option<u32> {
    let lower = seg.to_ascii_lowercase();
    let stripped = lower
        .strip_prefix("rfc")?
        .trim_end_matches(".html")
        .trim_end_matches(".txt")
        .trim_end_matches(".pdf");
    stripped.parse::<u32>().ok()
}

#[derive(Deserialize)]
#[serde(bound(deserialize = "T: Deserialize<'de>"))]
struct StackResponse<T> {
    #[serde(default = "Vec::new")]
    items: Vec<T>,
}

#[derive(Deserialize)]
struct StackQuestion {
    title: String,
    body: Option<String>,
    score: Option<i64>,
    #[serde(default)]
    tags: Vec<String>,
}

#[derive(Deserialize)]
struct StackAnswer {
    answer_id: Option<u64>,
    body: Option<String>,
    score: Option<i64>,
    #[serde(default)]
    is_accepted: bool,
}

#[derive(Deserialize)]
struct StackCommentOwner {
    display_name: Option<String>,
}

#[derive(Deserialize)]
struct StackComment {
    post_id: Option<u64>,
    body: Option<String>,
    score: Option<i64>,
    owner: Option<StackCommentOwner>,
}

pub(super) async fn fetch_stackoverflow(
    ctx: &SiteContext<'_>,
    site_param: &str,
    question_id: u64,
) -> Option<FetchResult> {
    let q_url = join_base(
        &ctx.endpoints.stackexchange,
        &format!("/2.3/questions/{question_id}?site={site_param}&filter=withbody"),
    )?;
    let q_payload = ctx.fetch_text(&q_url, "application/json").await?;
    let mut truncated = q_payload.truncated;
    let q_env: StackResponse<StackQuestion> = serde_json::from_str(&q_payload.body).ok()?;
    let question = q_env.items.into_iter().next()?;

    let mut out = format!("# {}", decode_xml_entities(&question.title));
    let mut meta = vec![format!("- Site: {site_param}")];
    if let Some(score) = question.score {
        meta.push(format!("- Score: {score}"));
    }
    if !question.tags.is_empty() {
        meta.push(format!("- Tags: {}", question.tags.join(", ")));
    }
    push_paragraph(&mut out, &meta.join("\n"));
    if let Some(body_html) = question.body.as_deref() {
        push_paragraph(&mut out, &html_fragment_to_markdown(body_html, &q_url));
    }

    let (mut q_comments, q_comments_trunc) = fetch_stack_comments(
        ctx,
        &format!(
            "/2.3/questions/{question_id}/comments?site={site_param}&order=desc&sort=votes&pagesize=10&filter=withbody"
        ),
    )
    .await;
    truncated |= q_comments_trunc;
    q_comments.sort_by(|a, b| b.score.unwrap_or(0).cmp(&a.score.unwrap_or(0)));
    if let Some(rendered) = format_stack_comments(&q_comments, &q_url) {
        push_paragraph(&mut out, &rendered);
    }

    if let Some(a_url) = join_base(
        &ctx.endpoints.stackexchange,
        &format!(
            "/2.3/questions/{question_id}/answers?site={site_param}&order=desc&sort=votes&pagesize=5&filter=withbody"
        ),
    ) && let Some(a_payload) = ctx.fetch_text(&a_url, "application/json").await
        && let Ok(a_env) = serde_json::from_str::<StackResponse<StackAnswer>>(&a_payload.body)
    {
        truncated |= a_payload.truncated;
        let answers = a_env.items;
        let (comments_by_answer, batch_trunc) =
            fetch_answer_comments_map(ctx, site_param, &answers).await;
        truncated |= batch_trunc;

        for (idx, answer) in answers.into_iter().enumerate() {
            let Some(body_html) = answer.body.as_deref() else {
                continue;
            };
            let badge = if answer.is_accepted { " (accepted)" } else { "" };
            let score = answer
                .score
                .map_or_else(String::new, |s| format!(" — score {s}"));
            let mut section = String::new();
            let _ = writeln!(section, "## Answer #{}{badge}{score}", idx + 1);
            section.push('\n');
            section.push_str(&html_fragment_to_markdown(body_html, &a_url));
            if let Some(answer_id) = answer.answer_id
                && let Some(comments) = comments_by_answer.get(&answer_id)
                && let Some(rendered) = format_stack_comments(comments, &a_url)
            {
                push_paragraph(&mut section, &rendered);
            }
            push_paragraph(&mut out, &section);
        }
    }

    Some(ctx.build_result(SiteOutput {
        final_url: q_url,
        content_type: "text/markdown",
        method: "site:stackoverflow",
        body: out,
        truncated,
    }))
}

async fn fetch_answer_comments_map(
    ctx: &SiteContext<'_>,
    site_param: &str,
    answers: &[StackAnswer],
) -> (HashMap<u64, Vec<StackComment>>, bool) {
    let answer_ids: Vec<String> = answers
        .iter()
        .filter_map(|a| a.answer_id.map(|id| id.to_string()))
        .collect();
    let mut by_answer: HashMap<u64, Vec<StackComment>> = HashMap::new();
    if answer_ids.is_empty() {
        return (by_answer, false);
    }
    let joined_ids = answer_ids.join(";");
    let (batch_comments, truncated) = fetch_stack_comments(
        ctx,
        &format!(
            "/2.3/answers/{joined_ids}/comments?site={site_param}&order=desc&sort=votes&pagesize=30&filter=withbody"
        ),
    )
    .await;
    for comment in batch_comments {
        if let Some(post_id) = comment.post_id {
            by_answer.entry(post_id).or_default().push(comment);
        }
    }
    for list in by_answer.values_mut() {
        list.sort_by(|a, b| b.score.unwrap_or(0).cmp(&a.score.unwrap_or(0)));
    }
    (by_answer, truncated)
}

async fn fetch_stack_comments(
    ctx: &SiteContext<'_>,
    path_and_query: &str,
) -> (Vec<StackComment>, bool) {
    let Some(url) = join_base(&ctx.endpoints.stackexchange, path_and_query) else {
        return (Vec::new(), false);
    };
    let Some(payload) = ctx.fetch_text(&url, "application/json").await else {
        return (Vec::new(), false);
    };
    let items = serde_json::from_str::<StackResponse<StackComment>>(&payload.body)
        .map_or_else(|_err| Vec::new(), |env| env.items);
    (items, payload.truncated)
}

fn format_stack_comments(comments: &[StackComment], base_url: &Url) -> Option<String> {
    let mut lines = Vec::new();
    for comment in comments {
        let Some(body_html) = comment.body.as_deref() else {
            continue;
        };
        let body = collapse_ws(&html_fragment_to_markdown(body_html, base_url));
        if body.is_empty() {
            continue;
        }
        let author = comment
            .owner
            .as_ref()
            .and_then(|o| o.display_name.as_deref())
            .map(decode_xml_entities)
            .filter(|name| !name.trim().is_empty());
        let mut line = String::from("- ");
        match (author, comment.score) {
            (Some(name), Some(score)) => {
                let _ = write!(line, "**{name}** (score {score}): ");
            }
            (Some(name), None) => {
                let _ = write!(line, "**{name}**: ");
            }
            (None, Some(score)) => {
                let _ = write!(line, "(score {score}): ");
            }
            (None, None) => {}
        }
        line.push_str(&body);
        lines.push(line);
    }
    if lines.is_empty() {
        return None;
    }
    let mut rendered = String::from("### Comments");
    push_paragraph(&mut rendered, &lines.join("\n"));
    Some(rendered)
}

#[derive(Deserialize)]
struct WikipediaSummary {
    title: String,
    description: Option<String>,
    extract: Option<String>,
}

pub(super) async fn fetch_wikipedia(
    ctx: &SiteContext<'_>,
    lang: &str,
    title: &str,
) -> Option<FetchResult> {
    let base = ctx
        .endpoints
        .wikipedia
        .clone()
        .unwrap_or_else(|| format!("https://{lang}.wikipedia.org"));
    let summary_url = join_base(&base, &format!("/api/rest_v1/page/summary/{title}"))?;
    let summary_payload = ctx.fetch_text(&summary_url, "application/json").await?;
    let mut truncated = summary_payload.truncated;
    let summary: WikipediaSummary = serde_json::from_str(&summary_payload.body).ok()?;

    let mut out = format!("# {}", summary.title);
    if let Some(desc) = summary.description.as_deref() {
        push_paragraph(&mut out, &format!("*{desc}*"));
    }
    if let Some(extract) = summary.extract.as_deref() {
        push_paragraph(&mut out, extract);
    }

    if let Some(html_url) = join_base(&base, &format!("/api/rest_v1/page/html/{title}"))
        && let Some(html_payload) = ctx.fetch_text(&html_url, "text/html").await
    {
        truncated |= html_payload.truncated;
        let doc = yolo_process(
            &html_payload.body,
            &YoloOptions {
                base_url: Some(html_payload.final_url),
                only_main_content: true,
                ..YoloOptions::default()
            },
        );
        if !doc.markdown.trim().is_empty() {
            push_paragraph(&mut out, doc.markdown.trim());
        }
    }

    Some(ctx.build_result(SiteOutput {
        final_url: summary_url,
        content_type: "text/markdown",
        method: "site:wikipedia",
        body: out,
        truncated,
    }))
}

pub(super) async fn fetch_arxiv(ctx: &SiteContext<'_>, id: &str) -> Option<FetchResult> {
    let api_url = join_base(&ctx.endpoints.arxiv, &format!("/api/query?id_list={id}"))?;
    let payload = ctx
        .fetch_text(&api_url, "application/atom+xml, application/xml, text/xml")
        .await?;
    let entry = extract_first_tag_body(&payload.body, "entry")?;
    let title = collapse_ws(&decode_xml_entities(extract_first_tag_body(
        entry, "title",
    )?));
    let summary = collapse_ws(&decode_xml_entities(extract_first_tag_body(
        entry, "summary",
    )?));
    let published = extract_first_tag_body(entry, "published").map(str::trim);
    let updated = extract_first_tag_body(entry, "updated").map(str::trim);
    let authors = extract_all_tag_bodies(entry, "name")
        .into_iter()
        .map(|a| collapse_ws(&decode_xml_entities(a)))
        .filter(|a| !a.is_empty())
        .collect::<Vec<_>>();

    let mut out = format!("# {title} (arXiv:{id})");
    let mut meta = vec![format!("- PDF: https://arxiv.org/pdf/{id}")];
    if !authors.is_empty() {
        meta.push(format!("- Authors: {}", authors.join(", ")));
    }
    if let Some(pub_date) = published.filter(|d| !d.is_empty()) {
        meta.push(format!("- Published: {pub_date}"));
    }
    if let Some(upd_date) = updated.filter(|d| !d.is_empty()) {
        meta.push(format!("- Updated: {upd_date}"));
    }
    push_paragraph(&mut out, &meta.join("\n"));
    push_paragraph(&mut out, "## Abstract");
    push_paragraph(&mut out, &summary);
    Some(ctx.build_result(SiteOutput {
        final_url: api_url,
        content_type: "text/markdown",
        method: "site:arxiv",
        body: out,
        truncated: payload.truncated,
    }))
}

pub(super) async fn fetch_rfc(ctx: &SiteContext<'_>, number: u32) -> Option<FetchResult> {
    let txt_url = join_base(&ctx.endpoints.rfc_editor, &format!("/rfc/rfc{number}.txt"))?;
    let payload = ctx.fetch_text(&txt_url, "text/plain").await?;
    Some(ctx.build_result(SiteOutput {
        final_url: payload.final_url,
        content_type: "text/plain",
        method: "site:rfc",
        body: payload.body,
        truncated: payload.truncated,
    }))
}

fn find_tag_body<'a>(xml: &'a str, tag: &str) -> Option<(&'a str, &'a str)> {
    let open = format!("<{tag}");
    let close = format!("</{tag}>");
    let mut cursor = xml;
    while let Some(pos) = cursor.find(&open) {
        let after_name = &cursor[pos + open.len()..];
        let next = after_name.as_bytes().first().copied()?;
        if !matches!(next, b'>' | b' ' | b'\t' | b'\r' | b'\n' | b'/') {
            cursor = after_name;
            continue;
        }
        let gt = after_name.find('>')?;
        if after_name[..gt].ends_with('/') {
            cursor = &after_name[gt + 1..];
            continue;
        }
        let body_start = &after_name[gt + 1..];
        let end_pos = body_start.find(&close)?;
        return Some((&body_start[..end_pos], &body_start[end_pos + close.len()..]));
    }
    None
}

fn extract_first_tag_body<'a>(xml: &'a str, tag: &str) -> Option<&'a str> {
    find_tag_body(xml, tag).map(|(body, _rest)| body)
}

fn extract_all_tag_bodies<'a>(mut xml: &'a str, tag: &str) -> Vec<&'a str> {
    let mut results = Vec::new();
    while let Some((body, rest)) = find_tag_body(xml, tag) {
        results.push(body);
        xml = rest;
    }
    results
}

fn decode_xml_entities(input: &str) -> String {
    input
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", r#"""#)
        .replace("&#39;", "'")
        .replace("&apos;", "'")
}

fn collapse_ws(input: &str) -> String {
    input.split_whitespace().collect::<Vec<_>>().join(" ")
}
