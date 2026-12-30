//! Paid Firecrawl Alexandria developer documentation search
//! (`POST /search/developer`) and catalogued tool execution (`POST /scrape`
//! with an `alexandria` payload) backed by `lookup-firecrawl-api`.

use std::time::Instant;

use lookup_firecrawl_api::{
    ApiKey as FirecrawlKey, Client as FirecrawlClient,
    client::DeveloperSearchPostParams,
    types::{
        AlexandriaResult, AlexandriaScrapeResponse, DeveloperSearchPostBody,
        DeveloperSearchTypesItem,
    },
};
use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, HeaderValue};
use serde_json::{Map, Value, json};

use super::{AlexandriaDocTool, DocsHit, DocsQuery};
use crate::{
    client::render::join_paragraphs,
    http::read_bounded_utf8,
    paid_fetch::{build_paid_client_with_user_agent, redact_secret},
};

/// Maximum Alexandria `/scrape` response payload bytes read (4 MiB).
const MAX_ALEXANDRIA_SCRAPE_BYTES: usize = 4 * 1024 * 1024;

pub(super) async fn search_alexandria_docs(
    base_url: &str,
    user_agent: &str,
    api_key: &str,
    query: &DocsQuery,
) -> Result<Vec<DocsHit>, String> {
    if let Some(tool) = query.alexandria_tool {
        return run_alexandria_scrape_tool(base_url, user_agent, api_key, query, tool).await;
    }

    let http =
        build_paid_client_with_user_agent(query.timeout, user_agent).map_err(|e| e.to_string())?;
    let key = FirecrawlKey::new(api_key).map_err(|err| redact_secret(&err.to_string(), api_key))?;
    let client = FirecrawlClient::new_with_client(base_url, http, key);

    let search_text = query
        .topic
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map_or_else(
            || query.query.trim().to_owned(),
            |topic| format!("{} {topic}", query.query.trim()),
        );
    let repos = query
        .query
        .trim()
        .contains('/')
        .then(|| vec![query.query.trim().trim_matches('/').to_owned()]);

    let body = DeveloperSearchPostBody {
        archived: None,
        fork: None,
        k: Some(query.limit),
        language: None,
        license: None,
        max_stars: None,
        min_stars: None,
        passages: Some(2),
        query: search_text,
        repos,
        skills: None,
        sources: None,
        topic: query
            .topic
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        types: Some(vec![
            DeveloperSearchTypesItem::Doc,
            DeveloperSearchTypesItem::Readme,
        ]),
    };

    let response = client
        .developer_search_post(DeveloperSearchPostParams { body })
        .send()
        .await
        .map_err(|err| redact_secret(&err.to_string(), api_key))?
        .into_value();

    let hits = response
        .results
        .unwrap_or_default()
        .into_iter()
        .filter_map(|entry| {
            let url = entry.url?;
            let title = entry.title.unwrap_or_else(|| url.clone());
            let passages: Vec<String> = entry
                .passages
                .unwrap_or_default()
                .into_iter()
                .filter_map(|p| p.text)
                .map(|t| t.trim().to_owned())
                .filter(|t| !t.is_empty())
                .collect();
            let snippet = join_paragraphs(&passages);
            Some(
                DocsHit::new("alexandria", query.query.trim(), title, url, snippet)
                    .maybe_version(query.version.clone())
                    .with_category("docset"),
            )
        })
        .collect();
    Ok(hits)
}

async fn run_alexandria_scrape_tool(
    base_url: &str,
    user_agent: &str,
    api_key: &str,
    query: &DocsQuery,
    tool: AlexandriaDocTool,
) -> Result<Vec<DocsHit>, String> {
    validate_alexandria_tool_query(tool, query)?;
    let http =
        build_paid_client_with_user_agent(query.timeout, user_agent).map_err(|e| e.to_string())?;
    let auth = HeaderValue::from_str(&format!("Bearer {}", api_key.trim()))
        .map_err(|err| redact_secret(&err.to_string(), api_key))?;
    let (provider, capability) = tool.provider_capability();
    let options = build_tool_options(tool, query);
    let payload = json!({
        "alexandria": {
            "provider": provider,
            "capability": capability,
            "options": options,
        },
        "timeout": u64::try_from(query.timeout.as_millis()).unwrap_or(20_000),
    });

    let endpoint = format!("{}/scrape", base_url.trim().trim_end_matches('/'));
    let deadline = Instant::now() + query.timeout;
    let response = http
        .post(&endpoint)
        .timeout(query.timeout)
        .header(AUTHORIZATION, auth)
        .header(ACCEPT, "application/json")
        .header(CONTENT_TYPE, "application/json")
        .json(&payload)
        .send()
        .await
        .map_err(|err| redact_secret(&err.to_string(), api_key))?;
    let status = response.status();
    let (raw_body, _) = read_bounded_utf8(response, deadline, MAX_ALEXANDRIA_SCRAPE_BYTES)
        .await
        .map_err(|err| redact_secret(&err.to_string(), api_key))?;
    if !status.is_success() {
        return Err(format!(
            "Alexandria tool `{}` failed with HTTP {}",
            tool.as_str(),
            status.as_u16()
        ));
    }

    let decoded: AlexandriaScrapeResponse = serde_json::from_str(&raw_body)
        .map_err(|err| format!("invalid Alexandria scrape JSON: {err}"))?;
    decode_alexandria_tool_hits(decoded, query, tool)
}

fn validate_alexandria_tool_query(
    tool: AlexandriaDocTool,
    query: &DocsQuery,
) -> Result<(), String> {
    let has_topic = non_empty(query.topic.as_deref()).is_some();
    let has_version = non_empty(query.version.as_deref()).is_some();
    let unsupported = match tool {
        AlexandriaDocTool::Devdocs | AlexandriaDocTool::DocsRs => {
            has_version.then_some("--version")
        }
        AlexandriaDocTool::PkgGoDev | AlexandriaDocTool::GithubReleases => {
            if has_version {
                Some("--version")
            } else if has_topic {
                Some("--topic")
            } else {
                None
            }
        }
    };
    if let Some(flag) = unsupported {
        return Err(format!(
            "Alexandria tool `{}` does not support `{flag}`",
            tool.as_str()
        ));
    }
    if tool == AlexandriaDocTool::GithubReleases {
        let valid = query
            .query
            .trim()
            .trim_matches('/')
            .split_once('/')
            .is_some_and(|(owner, repo)| {
                !owner.is_empty() && !repo.is_empty() && !repo.contains('/')
            });
        if !valid {
            return Err("`github-releases` requires an `owner/repo` query".to_owned());
        }
    }
    Ok(())
}

fn build_tool_options(tool: AlexandriaDocTool, query: &DocsQuery) -> Value {
    let mut map = Map::new();
    let target = query.query.trim();
    match tool {
        AlexandriaDocTool::Devdocs => {
            map.insert("docset".to_owned(), Value::String(target.to_owned()));
            if let Some(topic) = non_empty(query.topic.as_deref()) {
                map.insert("prefix".to_owned(), Value::String(topic.to_owned()));
            }
            map.insert("limit".to_owned(), Value::from(query.limit));
        }
        AlexandriaDocTool::DocsRs => {
            map.insert("prefix".to_owned(), Value::String(target.to_owned()));
            if let Some(topic) = non_empty(query.topic.as_deref()) {
                map.insert("keyword".to_owned(), Value::String(topic.to_owned()));
            }
            map.insert("limit".to_owned(), Value::from(query.limit));
        }
        AlexandriaDocTool::PkgGoDev => {
            map.insert("prefix".to_owned(), Value::String(target.to_owned()));
            map.insert("limit".to_owned(), Value::from(query.limit));
        }
        AlexandriaDocTool::GithubReleases => {
            let trimmed = target.trim_matches('/');
            if let Some((owner, repo)) = trimmed.split_once('/') {
                map.insert("owner".to_owned(), Value::String(owner.to_owned()));
                map.insert("repo".to_owned(), Value::String(repo.to_owned()));
            } else {
                map.insert("url".to_owned(), Value::String(trimmed.to_owned()));
            }
            map.insert("per_page".to_owned(), Value::from(query.limit));
        }
    }
    Value::Object(map)
}

fn decode_alexandria_tool_hits(
    response: AlexandriaScrapeResponse,
    query: &DocsQuery,
    tool: AlexandriaDocTool,
) -> Result<Vec<DocsHit>, String> {
    let limit = usize::try_from(query.limit).unwrap_or(10);
    let mut hits = Vec::new();
    for entry in response.data.alexandria {
        match entry {
            AlexandriaResult::Success(ok) => {
                collect_value_hits(&ok.data, query, tool, limit, &mut hits);
            }
            AlexandriaResult::Error(err) => {
                return Err(format!(
                    "Alexandria tool `{}` error ({}): {}",
                    tool.as_str(),
                    err.error.code,
                    err.error.message
                ));
            }
            AlexandriaResult::Unknown(raw) => {
                collect_value_hits(&raw, query, tool, limit, &mut hits);
            }
        }
    }
    hits.truncate(limit);
    Ok(hits)
}

fn collect_value_hits(
    value: &Value,
    query: &DocsQuery,
    tool: AlexandriaDocTool,
    limit: usize,
    out: &mut Vec<DocsHit>,
) {
    if out.len() >= limit {
        return;
    }
    let items: Option<&[Value]> = match value {
        Value::Array(arr) => Some(arr.as_slice()),
        Value::Object(obj) => ["records", "releases", "items", "results", "entries", "docs"]
            .into_iter()
            .find_map(|key| obj.get(key).and_then(Value::as_array).map(Vec::as_slice)),
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => None,
    };
    if let Some(slice) = items {
        out.extend(
            slice
                .iter()
                .filter_map(|item| value_to_docs_hit(item, query, tool))
                .take(limit.saturating_sub(out.len())),
        );
        return;
    }
    if let Some(hit) = value_to_docs_hit(value, query, tool) {
        out.push(hit);
    }
}

fn value_to_docs_hit(value: &Value, query: &DocsQuery, tool: AlexandriaDocTool) -> Option<DocsHit> {
    let default_title = format!("{} ({})", query.query.trim(), tool.as_str());
    let (title, url, snippet, version) = match value {
        Value::Object(obj) => {
            let title = first_str(obj, &["title", "name", "tag_name", "path"])
                .unwrap_or(&default_title)
                .to_owned();
            let url = first_str(obj, &["sourceUrl", "html_url", "url", "href", "link"])
                .unwrap_or("")
                .to_owned();
            let snippet = first_str(
                obj,
                &[
                    "markdown",
                    "body",
                    "snippet",
                    "summary",
                    "description",
                    "content",
                ],
            )
            .map_or_else(
                || serde_json::to_string_pretty(value).unwrap_or_default(),
                |text| text.trim().to_owned(),
            );
            let version = first_str(obj, &["version", "tag_name"])
                .or_else(|| {
                    obj.get("fields")
                        .and_then(Value::as_object)
                        .and_then(|fields| first_str(fields, &["version"]))
                })
                .map(str::to_owned)
                .or_else(|| query.version.clone());
            (title, url, snippet, version)
        }
        Value::String(text) if !text.trim().is_empty() => (
            default_title,
            String::new(),
            text.trim().to_owned(),
            query.version.clone(),
        ),
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) | Value::Array(_) => {
            return None;
        }
    };
    if snippet.is_empty() && url.is_empty() {
        return None;
    }
    Some(
        DocsHit::new("alexandria", query.query.trim(), title, url, snippet)
            .maybe_version(version)
            .with_category(tool.as_str()),
    )
}

fn first_str<'a>(obj: &'a Map<String, Value>, keys: &[&str]) -> Option<&'a str> {
    keys.iter().find_map(|key| {
        obj.get(*key)
            .and_then(Value::as_str)
            .and_then(|s| non_empty(Some(s)))
    })
}

fn non_empty(raw: Option<&str>) -> Option<&str> {
    raw.map(str::trim).filter(|s| !s.is_empty())
}
