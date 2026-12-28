//! Context7 REST documentation API adapter (`/api/v2/libs/search` and
//! `/api/v2/context`), sending `Authorization: Bearer <CONTEXT7_API_KEY>` over
//! a non-redirecting client when configured and falling back to keyless access
//! when unset.

use std::time::Instant;

use reqwest::Client;
use reqwest::header::{ACCEPT, AUTHORIZATION, HeaderValue};
use serde::Deserialize;
use url::Url;

use super::{DocsHit, DocsQuery};
use crate::http::{build_index_client, build_no_redirect_client, read_bounded_utf8};

const MAX_CONTEXT7_BYTES: usize = 2 * 1024 * 1024;

#[derive(Deserialize)]
struct Context7LibSearchResponse {
    #[serde(default)]
    results: Vec<Context7LibraryEntry>,
}

#[derive(Deserialize)]
struct Context7LibraryEntry {
    id: String,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    description: Option<String>,
}

pub(super) async fn search_context7(
    base_url: &str,
    user_agent: &str,
    api_key: Option<&str>,
    query: &DocsQuery,
) -> Result<Vec<DocsHit>, String> {
    let trimmed_base = base_url.trim().trim_end_matches('/');
    let trimmed_query = query.query.trim();
    let topic = query
        .topic
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(trimmed_query);

    let key = api_key.map(str::trim).filter(|s| !s.is_empty());
    let client = if key.is_some() {
        build_no_redirect_client(query.timeout, user_agent)
    } else {
        build_index_client(query.timeout, user_agent)
    }
    .map_err(|err| err.to_string())?;
    let deadline = Instant::now() + query.timeout;

    let (library_id, library_title) = if trimmed_query.starts_with('/') {
        (trimmed_query.to_owned(), trimmed_query.to_owned())
    } else {
        resolve_library(&client, trimmed_base, key, trimmed_query, topic, deadline).await?
    };

    let mut ctx_url = Url::parse(&format!("{trimmed_base}/api/v2/context"))
        .map_err(|err| format!("invalid Context7 context URL: {err}"))?;
    {
        let mut pairs = ctx_url.query_pairs_mut();
        pairs.append_pair("libraryId", &library_id);
        pairs.append_pair("query", topic);
        pairs.append_pair("type", "txt");
    }

    let body =
        send_context7_get(&client, ctx_url, key, "text/plain, text/markdown", deadline).await?;
    let trimmed_body = body.trim();
    if trimmed_body.is_empty() {
        return Ok(Vec::new());
    }

    let limit = usize::try_from(query.limit).unwrap_or(10);
    let canonical_url = format!("https://context7.com{library_id}");
    let hits = split_context7_sections(
        trimmed_body,
        &library_title,
        &canonical_url,
        query.version.as_deref(),
        limit,
    );
    Ok(hits)
}

async fn resolve_library(
    client: &Client,
    base: &str,
    key: Option<&str>,
    library_name: &str,
    topic: &str,
    deadline: Instant,
) -> Result<(String, String), String> {
    let mut search_url = Url::parse(&format!("{base}/api/v2/libs/search"))
        .map_err(|err| format!("invalid Context7 search URL: {err}"))?;
    {
        let mut pairs = search_url.query_pairs_mut();
        pairs.append_pair("libraryName", library_name);
        pairs.append_pair("query", topic);
    }
    let raw = send_context7_get(client, search_url, key, "application/json", deadline).await?;
    let parsed: Context7LibSearchResponse =
        serde_json::from_str(&raw).map_err(|err| format!("invalid Context7 search JSON: {err}"))?;
    let best = parsed
        .results
        .into_iter()
        .find(|entry| !entry.id.trim().is_empty())
        .ok_or_else(|| format!("Context7 found no library matching `{library_name}`"))?;
    let title = best
        .title
        .or(best.description)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| best.id.clone());
    Ok((best.id, title))
}

async fn send_context7_get(
    client: &Client,
    url: Url,
    key: Option<&str>,
    accept: &str,
    deadline: Instant,
) -> Result<String, String> {
    let mut req = client.get(url).header(ACCEPT, accept);
    if let Some(secret) = key {
        let auth = HeaderValue::from_str(&format!("Bearer {secret}"))
            .map_err(|err| format!("invalid Context7 API key: {err}"))?;
        req = req.header(AUTHORIZATION, auth);
    }
    let response = req
        .send()
        .await
        .map_err(|err| format!("request failed: {err}"))?;
    let status = response.status();
    let (body, _) = read_bounded_utf8(response, deadline, MAX_CONTEXT7_BYTES)
        .await
        .map_err(|err| format!("response read failed: {err}"))?;
    if !status.is_success() {
        return Err(format!("HTTP {}", status.as_u16()));
    }
    Ok(body)
}

fn split_context7_sections(
    body: &str,
    library: &str,
    default_url: &str,
    version: Option<&str>,
    limit: usize,
) -> Vec<DocsHit> {
    let mut hits = Vec::new();
    let mut sections: Vec<String> = Vec::new();
    let mut current: Vec<&str> = Vec::new();
    for line in body.lines() {
        if line.trim() == "----------------------------------------" {
            let chunk = current.join("\n");
            let trimmed = chunk.trim();
            if !trimmed.is_empty() {
                sections.push(trimmed.to_owned());
            }
            current.clear();
        } else {
            current.push(line);
        }
    }
    let tail = current.join("\n");
    if !tail.trim().is_empty() {
        sections.push(tail.trim().to_owned());
    }
    if sections.is_empty() {
        sections.push(body.trim().to_owned());
    }
    for section in sections.into_iter().take(limit) {
        let mut title: Option<String> = None;
        let mut source_url: Option<String> = None;
        for line in section.lines().take(6) {
            parse_section_header_line(line.trim(), &mut title, &mut source_url);
        }
        let resolved_title = title.unwrap_or_else(|| library.to_owned());
        let resolved_url = source_url.unwrap_or_else(|| default_url.to_owned());
        hits.push(
            DocsHit::new("context7", library, resolved_title, resolved_url, section)
                .maybe_version(version.map(str::to_owned))
                .with_category("guide"),
        );
    }
    hits
}

fn parse_section_header_line(
    trimmed: &str,
    title: &mut Option<String>,
    source_url: &mut Option<String>,
) {
    if let Some(rest) = trimmed.strip_prefix("TITLE:") {
        let val = rest.trim();
        if !val.is_empty() {
            *title = Some(val.to_owned());
        }
        return;
    }
    if let Some(rest) = trimmed.strip_prefix("SOURCE:") {
        let val = rest.trim();
        if val.starts_with("http://") || val.starts_with("https://") {
            *source_url = Some(val.to_owned());
        }
        return;
    }
    if title.is_none()
        && let Some(heading) = trimmed.strip_prefix("### ")
    {
        *title = Some(heading.trim().to_owned());
    }
}
