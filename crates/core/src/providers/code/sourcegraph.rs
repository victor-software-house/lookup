//! Sourcegraph SSE streaming search adapter (`/.api/search/stream`).

use std::time::Instant;

use reqwest::header::{ACCEPT, AUTHORIZATION, HeaderValue};
use serde::Deserialize;
use url::Url;

use super::{CodeHit, CodeQuery, CodeSearchScope};
use crate::http::read_bounded_utf8;
use crate::paid_fetch::build_paid_client;

/// Maximum SSE stream payload read from Sourcegraph (4 MiB).
const MAX_SOURCEGRAPH_BYTES: usize = 4 * 1024 * 1024;

#[derive(Deserialize)]
struct StreamMatch {
    #[serde(rename = "type")]
    category: Option<String>,
    repository: Option<String>,
    path: Option<String>,
    commit: Option<String>,
    language: Option<String>,
    #[serde(default, rename = "lineMatches")]
    line_matches: Vec<LineMatch>,
    label: Option<String>,
    url: Option<String>,
    detail: Option<String>,
}

#[derive(Deserialize)]
struct LineMatch {
    line: String,
    #[serde(rename = "lineNumber")]
    line_number: Option<u64>,
}

#[derive(Deserialize)]
struct StreamAlert {
    title: Option<String>,
    description: Option<String>,
}

pub(super) async fn search_sourcegraph(
    endpoint: &str,
    token: Option<&str>,
    query: &CodeQuery,
) -> Result<Vec<CodeHit>, String> {
    if query.scope == CodeSearchScope::Issues {
        return Err("sourcegraph does not support `--kind issues`".to_owned());
    }
    let trimmed_base = endpoint.trim().trim_end_matches('/');
    let mut url = Url::parse(&format!("{trimmed_base}/.api/search/stream"))
        .map_err(|err| format!("invalid Sourcegraph endpoint: {err}"))?;
    let sg_query = build_sourcegraph_query(query);
    url.query_pairs_mut().append_pair("q", &sg_query);

    let client = build_paid_client(query.timeout).map_err(|err| err.to_string())?;
    let mut req = client
        .get(url)
        .timeout(query.timeout)
        .header(ACCEPT, "text/event-stream");
    if let Some(secret) = token.map(str::trim).filter(|s| !s.is_empty())
        && let Ok(val) = HeaderValue::from_str(&format!("token {secret}"))
    {
        req = req.header(AUTHORIZATION, val);
    }

    let deadline = Instant::now() + query.timeout;
    let response = req
        .send()
        .await
        .map_err(|err| format!("request failed: {err}"))?;
    let status = response.status();
    let (body, _) = read_bounded_utf8(response, deadline, MAX_SOURCEGRAPH_BYTES)
        .await
        .map_err(|err| format!("response read failed: {err}"))?;
    if !status.is_success() {
        return Err(format!("HTTP {}", status.as_u16()));
    }

    let limit = usize::try_from(query.limit).unwrap_or(10);
    parse_sourcegraph_sse(trimmed_base, query.scope, &body, limit)
}

fn build_sourcegraph_query(query: &CodeQuery) -> String {
    let mut parts = Vec::new();
    let scope_filter = match query.scope {
        CodeSearchScope::Code | CodeSearchScope::Issues => "type:file",
        CodeSearchScope::Repos => "type:repo",
        CodeSearchScope::Commits => "type:commit",
    };
    parts.push(scope_filter.to_owned());
    parts.push(if query.regex { "patternType:regexp" } else { "patternType:literal" }.to_owned());
    if query.case_sensitive {
        parts.push("case:yes".to_owned());
    }
    if let Some(lang) = query
        .language
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        parts.push(format!("lang:{lang}"));
    }
    if let Some(repo) = query
        .repo
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        parts.push(format!("repo:{repo}"));
    } else if let Some(org) = query
        .org
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        parts.push(format!("repo:^github\\.com/{org}/"));
    }
    if let Some(path) = query
        .path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        parts.push(format!("file:{path}"));
    }
    parts.push(format!("count:{}", query.limit));
    parts.push(query.query.trim().to_owned());
    parts.join(" ")
}

fn parse_sourcegraph_sse(
    base_url: &str,
    scope: CodeSearchScope,
    body: &str,
    limit: usize,
) -> Result<Vec<CodeHit>, String> {
    let mut event_name = String::new();
    let mut hits = Vec::new();
    let mut alert_msg: Option<String> = None;

    for raw_line in body.lines() {
        let line = raw_line.trim_end_matches('\r');
        if let Some(ev) = line.strip_prefix("event:") {
            ev.trim().clone_into(&mut event_name);
        } else if let Some(data) = line.strip_prefix("data:") {
            let payload = data.trim();
            match event_name.as_str() {
                "matches" => {
                    if let Ok(entries) = serde_json::from_str::<Vec<StreamMatch>>(payload) {
                        for entry in entries {
                            if hits.len() >= limit {
                                break;
                            }
                            if let Some(hit) = convert_match(base_url, scope, entry) {
                                hits.push(hit);
                            }
                        }
                    }
                }
                "alert" => {
                    if let Ok(alert) = serde_json::from_str::<StreamAlert>(payload) {
                        let title = alert.title.unwrap_or_default();
                        let desc = alert.description.unwrap_or_default();
                        let msg = if desc.is_empty() { title } else { format!("{title}: {desc}") };
                        if !msg.trim().is_empty() {
                            alert_msg = Some(msg);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    if hits.is_empty()
        && let Some(msg) = alert_msg
    {
        return Err(msg);
    }
    Ok(hits)
}

fn convert_match(base_url: &str, scope: CodeSearchScope, entry: StreamMatch) -> Option<CodeHit> {
    let repo = entry.repository.clone();
    let path = entry.path.clone();
    let first_line = entry
        .line_matches
        .first()
        .and_then(|lm| lm.line_number.map(|n| n.saturating_add(1)));
    let snippet = if entry.line_matches.is_empty() {
        entry.detail.unwrap_or_default()
    } else {
        entry
            .line_matches
            .into_iter()
            .take(5)
            .map(|lm| lm.line.trim_end().to_owned())
            .collect::<Vec<_>>()
            .join("\n")
    };
    let url = entry
        .url
        .map(|rel| {
            if rel.starts_with("http://") || rel.starts_with("https://") {
                rel
            } else {
                format!("{base_url}{rel}")
            }
        })
        .or_else(|| match (repo.as_deref(), path.as_deref()) {
            (Some(r), Some(p)) => Some(format!("{base_url}/{r}/-/blob/{p}")),
            (Some(r), None) => Some(format!("{base_url}/{r}")),
            _ => None,
        })?;
    let title = entry
        .label
        .unwrap_or_else(|| match (repo.as_deref(), path.as_deref()) {
            (Some(r), Some(p)) => format!("{r}:{p}"),
            (Some(r), None) => r.to_owned(),
            (None, Some(p)) => p.to_owned(),
            (None, None) => entry.category.unwrap_or_else(|| url.clone()),
        });
    Some(CodeHit {
        provider: "sourcegraph".to_owned(),
        scope,
        repo,
        path,
        title,
        url,
        snippet,
        language: entry.language,
        ref_name: entry.commit,
        line: first_line,
    })
}
