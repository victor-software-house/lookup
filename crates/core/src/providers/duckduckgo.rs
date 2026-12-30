//! `DuckDuckGo` HTML search fallback (free, keyless, bounded body read, and
//! HTTP(S)-only result URL filtering).

use std::collections::BTreeMap;

use reqwest::{Client, header::CONTENT_TYPE};
use url::{Url, form_urlencoded::Serializer as FormSerializer};
use yolowhtml::yolowhtml_dom::Html;

use super::search::{SearchHit, SearchQuery, SearchResult};

/// Default `DuckDuckGo` HTML search endpoint.
pub const DUCKDUCKGO_URL: &str = "https://html.duckduckgo.com/html/";

/// Maximum HTML bytes accepted from a `DuckDuckGo` search response (5 MiB).
const MAX_DDG_HTML_BYTES: usize = 5 * 1024 * 1024;
const MAX_DDG_HTML_BYTES_U64: u64 = 5 * 1024 * 1024;

pub(crate) async fn search_duckduckgo(
    http: &Client,
    endpoint: &str,
    request: &SearchQuery,
) -> Result<SearchResult, String> {
    let encoded_body = FormSerializer::new(String::new())
        .append_pair("q", request.query.as_str())
        .finish();
    let mut response = http
        .post(endpoint)
        .timeout(request.timeout)
        .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(encoded_body)
        .send()
        .await
        .map_err(|err| {
            format!(
                "duckduckgo request failed ({err}); set `EXA_API_KEY` or `PERPLEXITY_API_KEY` for a contracted search API"
            )
        })?;
    response.status().is_success().then_some(()).ok_or_else(|| {
        format!(
            "duckduckgo returned HTTP {}; set `EXA_API_KEY` or `PERPLEXITY_API_KEY` for a contracted search API",
            response.status()
        )
    })?;
    response
        .content_length()
        .is_none_or(|len| len <= MAX_DDG_HTML_BYTES_U64)
        .then_some(())
        .ok_or_else(|| "duckduckgo response exceeded 5 MiB size limit".to_owned())?;

    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|err| format!("failed to read duckduckgo HTML: {err}"))?
    {
        if bytes.len().saturating_add(chunk.len()) > MAX_DDG_HTML_BYTES {
            return Err("duckduckgo response exceeded 5 MiB size limit".to_owned());
        }
        bytes.extend_from_slice(&chunk);
    }
    let html = String::from_utf8_lossy(&bytes);
    let hits = parse_duckduckgo_html(&html, usize::try_from(request.limit).unwrap_or(10));
    (!hits.is_empty()).then_some(()).ok_or_else(|| {
        "duckduckgo returned no parseable results; set `EXA_API_KEY` or `PERPLEXITY_API_KEY`"
            .to_owned()
    })?;
    Ok(SearchResult {
        query: request.query.clone(),
        method: "duckduckgo".to_owned(),
        results: hits,
        tools: Vec::new(),
        decisions: BTreeMap::new(),
        synthesis: None,
        notes: Vec::new(),
        telemetry: None,
    })
}

/// Parses `DuckDuckGo` HTML search result cards into [`SearchHit`] entries,
/// dropping any result whose resolved URL is not `http` or `https`.
#[must_use]
pub fn parse_duckduckgo_html(html: &str, limit: usize) -> Vec<SearchHit> {
    let document = Html::parse(html);
    let mut hits = Vec::new();
    for card in document.root().descendants() {
        if hits.len() >= limit {
            break;
        }
        let Some(card_el) = card.as_element() else {
            continue;
        };
        if !has_class(card_el.attr("class"), "result") {
            continue;
        }
        let Some(link_node) = card.descendants().find(|node| {
            node.as_element().is_some_and(|el| {
                el.name().eq_ignore_ascii_case("a") && has_class(el.attr("class"), "result__a")
            })
        }) else {
            continue;
        };
        let Some(href) = link_node.as_element().and_then(|el| el.attr("href")) else {
            continue;
        };
        let title = link_node.text().trim().to_owned();
        let Some(url) = resolve_ddg_href(href) else {
            continue;
        };
        if title.is_empty() {
            continue;
        }
        let snippet = card
            .descendants()
            .find(|node| {
                node.as_element()
                    .is_some_and(|el| has_class(el.attr("class"), "result__snippet"))
            })
            .map_or_else(String::new, |node| node.text().trim().to_owned());
        hits.push(SearchHit {
            title,
            url,
            snippet,
            published_date: None,
        });
    }
    hits
}

fn has_class(class_attr: Option<&str>, target: &str) -> bool {
    class_attr.is_some_and(|classes| classes.split_ascii_whitespace().any(|c| c == target))
}

fn resolve_ddg_href(raw: &str) -> Option<String> {
    let candidate = if raw.starts_with("//") {
        format!("https:{raw}")
    } else if raw.starts_with('/') {
        format!("https://html.duckduckgo.com{raw}")
    } else {
        raw.to_owned()
    };
    let parsed = Url::parse(&candidate).ok()?;
    for (k, v) in parsed.query_pairs() {
        if k == "uddg" && !v.is_empty() {
            let target = Url::parse(&v).ok()?;
            return matches!(target.scheme(), "http" | "https").then(|| target.into());
        }
    }
    matches!(parsed.scheme(), "http" | "https").then(|| parsed.into())
}
