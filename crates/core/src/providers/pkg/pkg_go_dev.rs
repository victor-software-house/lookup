//! `pkg.go.dev` Go module search adapter (`GET /search?q=...`).

use std::time::Instant;

use reqwest::header::ACCEPT;
use url::Url;

use super::{PkgHit, PkgQuery};
use crate::http::{build_index_client, read_bounded_utf8};

const MAX_PKG_GO_DEV_BYTES: usize = 2 * 1024 * 1024;

pub(super) async fn search_pkg_go_dev(
    base_url: &str,
    user_agent: &str,
    query: &PkgQuery,
) -> Result<Vec<PkgHit>, String> {
    let trimmed = base_url.trim().trim_end_matches('/');
    let mut url = Url::parse(&format!("{trimmed}/search"))
        .map_err(|err| format!("invalid pkg.go.dev URL: {err}"))?;
    url.query_pairs_mut()
        .append_pair("q", query.query.trim())
        .append_pair("limit", &query.limit.to_string());

    let client = build_index_client(query.timeout, user_agent).map_err(|err| err.to_string())?;
    let deadline = Instant::now() + query.timeout;
    let response = client
        .get(url)
        .header(ACCEPT, "text/html, application/xhtml+xml;q=0.9")
        .send()
        .await
        .map_err(|err| format!("request failed: {err}"))?;
    let status = response.status();
    let (body, _) = read_bounded_utf8(response, deadline, MAX_PKG_GO_DEV_BYTES)
        .await
        .map_err(|err| format!("response read failed: {err}"))?;
    if !status.is_success() {
        return Err(format!("HTTP {}", status.as_u16()));
    }

    let limit = usize::try_from(query.limit).unwrap_or(10);
    Ok(parse_pkg_go_dev_search_html(&body, limit))
}

fn parse_pkg_go_dev_search_html(html: &str, limit: usize) -> Vec<PkgHit> {
    let mut hits = Vec::new();
    for block in html.split(r#"class="SearchSnippet""#).skip(1) {
        if hits.len() >= limit {
            break;
        }
        let Some(path) = extract_snippet_href(block) else {
            continue;
        };
        let description = extract_tag_text(block, r#"class="SearchSnippet-synopsis""#)
            .unwrap_or_default()
            .trim()
            .to_owned();
        let version = extract_version_token(block);
        let url = format!("https://pkg.go.dev/{path}");
        hits.push(PkgHit::new("pkg-go-dev", "go", path, description, url).maybe_version(version));
    }
    hits
}

fn extract_snippet_href(block: &str) -> Option<String> {
    let marker = block
        .find(r#"data-test-id="snippet-title""#)
        .or_else(|| block.find(r#"class="SearchSnippet-header""#))?;
    let after = block.get(marker..)?;
    let href_idx = after.find(r#"href=""#)?;
    let rest = after.get(href_idx + 6..)?;
    let end = rest.find('"')?;
    let raw = rest.get(..end)?.trim().trim_start_matches('/');
    (!raw.is_empty() && !raw.starts_with("http")).then(|| raw.to_owned())
}

fn extract_tag_text(block: &str, marker: &str) -> Option<String> {
    let idx = block.find(marker)?;
    let after = block.get(idx..)?;
    let open_end = after.find('>')?;
    let body = after.get(open_end + 1..)?;
    let close = body.find("</")?;
    let text = body.get(..close)?;
    Some(decode_basic_entities(text))
}

fn extract_version_token(block: &str) -> Option<String> {
    let idx = block.find("SearchSnippet-infoLabel")?;
    let after = block.get(idx..)?;
    let strong = after.find("<strong>")?;
    let rest = after.get(strong + 8..)?;
    let end = rest.find("</strong>")?;
    let candidate = rest.get(..end)?.trim();
    candidate.starts_with('v').then(|| candidate.to_owned())
}

fn decode_basic_entities(raw: &str) -> String {
    raw.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", r#"""#)
        .replace("&#39;", "'")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}
