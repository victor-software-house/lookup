//! `DuckDuckGo` HTML search fallback (free, keyless, bounded body read, and
//! HTTP(S)-only result URL filtering).

use std::collections::BTreeMap;

use dom_smoothie::dom_query::Document as HtmlDocument;
use reqwest::Client;
use reqwest::header::CONTENT_TYPE;
use url::Url;
use url::form_urlencoded::Serializer as FormSerializer;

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
    if !response.status().is_success() {
        return Err(format!(
            "duckduckgo returned HTTP {}; set `EXA_API_KEY` or `PERPLEXITY_API_KEY` for a contracted search API",
            response.status()
        ));
    }
    if response
        .content_length()
        .is_some_and(|len| len > MAX_DDG_HTML_BYTES_U64)
    {
        return Err("duckduckgo response exceeded 5 MiB size limit".to_owned());
    }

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
    if hits.is_empty() {
        return Err(
            "duckduckgo returned no parseable results; set `EXA_API_KEY` or `PERPLEXITY_API_KEY`"
                .to_owned(),
        );
    }
    Ok(SearchResult {
        query: request.query.clone(),
        method: "duckduckgo".to_owned(),
        results: hits,
        decisions: BTreeMap::new(),
        notes: Vec::new(),
    })
}

/// Parses `DuckDuckGo` HTML search result cards into [`SearchHit`] entries,
/// dropping any result whose resolved URL is not `http` or `https`.
#[must_use]
pub fn parse_duckduckgo_html(html: &str, limit: usize) -> Vec<SearchHit> {
    let document = HtmlDocument::from(html);
    let mut hits = Vec::new();
    for card in &document.select(".result") {
        if hits.len() >= limit {
            break;
        }
        let link = card.select("a.result__a");
        let Some(href) = link.attr("href") else {
            continue;
        };
        let title = link.text().trim().to_owned();
        let Some(url) = resolve_ddg_href(href.as_ref()) else {
            continue;
        };
        if title.is_empty() {
            continue;
        }
        let snippet = card.select(".result__snippet").text().trim().to_owned();
        hits.push(SearchHit {
            title,
            url,
            snippet,
            published_date: None,
        });
    }
    hits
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
