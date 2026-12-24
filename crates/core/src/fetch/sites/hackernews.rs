//! Hacker News Firebase API site handler (`site:hackernews`).
//!
//! Matches `news.ycombinator.com/item?id=<u64>`, fetches the item JSON from
//! `/v0/item/{id}.json`, and fetches a bounded comment tree (top-level comments
//! plus one level of replies) concurrently via `JoinSet`.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::time::Duration;

use serde::Deserialize;
use tokio::task::JoinSet;
use url::Url;

use super::{SiteContext, SiteOutput, html_fragment_to_markdown, join_base, push_paragraph};
use crate::fetch::FetchResult;
use crate::http::{HttpOutcome, HttpRequestOptions, get_text_with};

const MAX_TOP_LEVEL_COMMENTS: usize = 20;
const MAX_REPLIES_PER_COMMENT: usize = 6;
const MAX_TOTAL_COMMENTS: usize = 40;
const MAX_CONCURRENT_FETCHES: usize = 8;

pub(super) fn match_hackernews(host: &str, segments: &[&str], url: &Url) -> Option<u64> {
    if host != "news.ycombinator.com" || segments != ["item"] {
        return None;
    }
    url.query_pairs()
        .find_map(|(key, val)| (key == "id").then(|| val.parse::<u64>().ok()).flatten())
}

#[derive(Deserialize)]
struct HnEntry {
    id: u64,
    #[serde(rename = "type")]
    category: Option<String>,
    by: Option<String>,
    title: Option<String>,
    url: Option<String>,
    text: Option<String>,
    parent: Option<u64>,
    score: Option<i64>,
    descendants: Option<u64>,
    #[serde(default)]
    kids: Vec<u64>,
    #[serde(default)]
    deleted: bool,
    #[serde(default)]
    dead: bool,
}

pub(super) async fn fetch_hackernews(ctx: &SiteContext<'_>, item_id: u64) -> Option<FetchResult> {
    let item_url = join_base(
        &ctx.endpoints.hackernews,
        &format!("/v0/item/{item_id}.json"),
    )?;
    let payload = ctx.fetch_text(&item_url, "application/json").await?;
    let mut truncated = payload.truncated;
    let root: HnEntry = serde_json::from_str(&payload.body).ok()?;
    if root.deleted || root.dead {
        return None;
    }

    let mut out = root
        .title
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map_or_else(
            || format!("# Hacker News item {item_id}"),
            |t| format!("# {t}"),
        );

    let mut meta = Vec::new();
    if let Some(category) = root.category.as_deref() {
        meta.push(format!("- Type: {category}"));
    }
    if let Some(by) = root.by.as_deref() {
        meta.push(format!("- Author: {by}"));
    }
    if let Some(score) = root.score {
        meta.push(format!("- Score: {score}"));
    }
    if let Some(descendants) = root.descendants {
        meta.push(format!("- Comments: {descendants}"));
    }
    if let Some(parent) = root.parent {
        meta.push(format!(
            "- Parent: https://news.ycombinator.com/item?id={parent}"
        ));
    }
    if let Some(link) = root.url.as_deref() {
        meta.push(format!("- Link: {link}"));
    }
    if !meta.is_empty() {
        push_paragraph(&mut out, &meta.join("\n"));
    }
    if let Some(text) = root.text.as_deref() {
        push_paragraph(&mut out, &html_fragment_to_markdown(text, &item_url));
    }

    let top_ids: Vec<u64> = root
        .kids
        .iter()
        .copied()
        .take(MAX_TOP_LEVEL_COMMENTS)
        .collect();
    let (top_map, top_trunc) = fetch_hn_entries(ctx, &top_ids).await;
    truncated |= top_trunc;

    let remaining_budget = MAX_TOTAL_COMMENTS.saturating_sub(top_ids.len());
    let mut reply_ids = Vec::new();
    for top_id in &top_ids {
        if let Some(comment) = top_map.get(top_id) {
            for &kid in comment.kids.iter().take(MAX_REPLIES_PER_COMMENT) {
                if reply_ids.len() >= remaining_budget {
                    break;
                }
                reply_ids.push(kid);
            }
        }
    }
    let (reply_map, reply_trunc) = fetch_hn_entries(ctx, &reply_ids).await;
    truncated |= reply_trunc;

    if let Some(comments_md) = render_hn_comments(&top_ids, &top_map, &reply_map, &item_url) {
        push_paragraph(&mut out, &comments_md);
    }

    Some(ctx.build_result(SiteOutput {
        final_url: item_url,
        mime: "text/markdown",
        method: "site:hackernews",
        body: out,
        truncated,
    }))
}

fn render_hn_comments(
    top_ids: &[u64],
    top_map: &HashMap<u64, HnEntry>,
    reply_map: &HashMap<u64, HnEntry>,
    base_url: &Url,
) -> Option<String> {
    let mut sections = Vec::new();
    for top_id in top_ids {
        let Some(comment) = top_map.get(top_id) else {
            continue;
        };
        let Some(body_html) = comment.text.as_deref() else {
            continue;
        };
        let body = html_fragment_to_markdown(body_html, base_url);
        if body.is_empty() {
            continue;
        }
        let author = comment.by.as_deref().unwrap_or("anonymous");
        let mut block = String::new();
        let _ = writeln!(block, "### {author}");
        block.push('\n');
        block.push_str(&body);

        for kid in comment.kids.iter().take(MAX_REPLIES_PER_COMMENT) {
            let Some(reply) = reply_map.get(kid) else {
                continue;
            };
            let Some(reply_html) = reply.text.as_deref() else {
                continue;
            };
            let reply_body = html_fragment_to_markdown(reply_html, base_url);
            if reply_body.is_empty() {
                continue;
            }
            let reply_author = reply.by.as_deref().unwrap_or("anonymous");
            push_paragraph(&mut block, &format!("#### Reply by {reply_author}"));
            push_paragraph(&mut block, &reply_body);
        }
        sections.push(block);
    }
    if sections.is_empty() {
        return None;
    }
    let mut rendered = String::from("## Comments");
    for section in sections {
        push_paragraph(&mut rendered, &section);
    }
    Some(rendered)
}

async fn fetch_hn_entries(ctx: &SiteContext<'_>, ids: &[u64]) -> (HashMap<u64, HnEntry>, bool) {
    let mut items = HashMap::new();
    let mut truncated = false;
    if ids.is_empty() {
        return (items, truncated);
    }

    let mut set: JoinSet<(Option<HnEntry>, bool)> = JoinSet::new();
    let mut iter = ids.iter().copied();
    loop {
        while set.len() < MAX_CONCURRENT_FETCHES {
            let Some(id) = iter.next() else {
                break;
            };
            let Some(target) = join_base(&ctx.endpoints.hackernews, &format!("/v0/item/{id}.json"))
            else {
                continue;
            };
            let client = ctx.client.clone();
            let deadline = ctx.deadline;
            let ttfb_timeout = ctx.options.ttfb_timeout;
            let max_body_bytes = ctx.options.max_body_bytes;
            set.spawn(async move {
                let req_opts = HttpRequestOptions {
                    accept: "application/json",
                    deadline,
                    ttfb_timeout,
                    max_body_bytes,
                    retry_429_max_wait: Duration::ZERO,
                    conditional: None,
                };
                let Ok(HttpOutcome::Payload(payload)) =
                    get_text_with(&client, &target, &req_opts).await
                else {
                    return (None, false);
                };
                let parsed = serde_json::from_str::<HnEntry>(&payload.body).ok();
                (parsed, payload.truncated)
            });
        }

        let Some(joined) = set.join_next().await else {
            break;
        };
        if let Ok((maybe_item, item_truncated)) = joined {
            truncated |= item_truncated;
            if let Some(item) = maybe_item
                && !item.deleted
                && !item.dead
            {
                items.insert(item.id, item);
            }
        }
    }
    (items, truncated)
}
