//! Official `DeepWiki` MCP Streamable HTTP (`https://mcp.deepwiki.com/mcp`)
//! adapter calling `ask_question` or `read_wiki_structure` over JSON-RPC 2.0.

use std::time::Instant;

use reqwest::header::{ACCEPT, CONTENT_TYPE};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{DocsHit, DocsQuery};
use crate::http::{build_index_client, read_bounded_utf8};

const MAX_DEEPWIKI_BYTES: usize = 2 * 1024 * 1024;

#[derive(Deserialize)]
struct JsonRpcEnvelope {
    result: Option<McpToolResult>,
    error: Option<JsonRpcError>,
}

#[derive(Deserialize)]
struct JsonRpcError {
    code: i64,
    message: String,
}

#[derive(Deserialize)]
struct McpToolResult {
    #[serde(default, rename = "isError")]
    is_error: bool,
    #[serde(default)]
    content: Vec<McpContentEntry>,
}

#[derive(Deserialize)]
struct McpContentEntry {
    text: Option<String>,
}

pub(super) async fn search_deepwiki(
    endpoint: &str,
    user_agent: &str,
    query: &DocsQuery,
) -> Result<Vec<DocsHit>, String> {
    let repo = query.query.trim().trim_matches('/');
    is_owner_repo_slug(repo)
        .then_some(())
        .ok_or_else(|| format!("deepwiki requires an `owner/repo` slug (got `{repo}`)"))?;

    let payload = build_deepwiki_payload(repo, query.topic.as_deref());
    let client = build_index_client(query.timeout, user_agent).map_err(|err| err.to_string())?;
    let deadline = Instant::now() + query.timeout;
    let response = client
        .post(endpoint)
        .header(ACCEPT, "application/json, text/event-stream")
        .header(CONTENT_TYPE, "application/json")
        .body(payload.to_string())
        .send()
        .await
        .map_err(|err| format!("request failed: {err}"))?;
    let status = response.status();
    let (body, _) = read_bounded_utf8(response, deadline, MAX_DEEPWIKI_BYTES)
        .await
        .map_err(|err| format!("response read failed: {err}"))?;
    status
        .is_success()
        .then_some(())
        .ok_or_else(|| format!("HTTP {}", status.as_u16()))?;

    let envelope = parse_mcp_envelope(&body)?;
    let result = match (envelope.error, envelope.result) {
        (Some(err), _) => return Err(format!("MCP error {}: {}", err.code, err.message)),
        (None, Some(result)) => result,
        (None, None) => return Err("MCP response omitted `result`".to_owned()),
    };
    let blocks: Vec<&str> = result
        .content
        .iter()
        .filter_map(|entry| entry.text.as_deref())
        .filter(|text| !text.trim().is_empty())
        .collect();
    (!result.is_error).then_some(()).ok_or_else(|| {
        let msg = blocks.join("; ");
        if msg.is_empty() { "DeepWiki MCP returned error".to_owned() } else { msg }
    })?;
    if blocks.is_empty() {
        return Ok(Vec::new());
    }

    let limit = usize::try_from(query.limit).unwrap_or(10);
    let title = query
        .topic
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map_or_else(
            || format!("{repo} wiki structure"),
            |t| format!("{repo}: {t}"),
        );
    let url = format!("https://deepwiki.com/{repo}");
    Ok(blocks
        .into_iter()
        .take(limit)
        .map(|text| {
            DocsHit::new("deepwiki", repo, title.clone(), url.clone(), text.trim())
                .with_category("wiki")
        })
        .collect())
}

fn is_owner_repo_slug(raw: &str) -> bool {
    let mut parts = raw.split('/');
    let Some(owner) = parts.next() else {
        return false;
    };
    let Some(repo) = parts.next() else {
        return false;
    };
    parts.next().is_none()
        && !owner.is_empty()
        && !repo.is_empty()
        && !owner.contains(char::is_whitespace)
        && !repo.contains(char::is_whitespace)
}

fn build_deepwiki_payload(repo: &str, topic: Option<&str>) -> Value {
    topic.map(str::trim).filter(|s| !s.is_empty()).map_or_else(
        || {
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/call",
                "params": {
                    "name": "read_wiki_structure",
                    "arguments": {
                        "repoName": repo,
                    }
                }
            })
        },
        |question| {
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/call",
                "params": {
                    "name": "ask_question",
                    "arguments": {
                        "repoName": repo,
                        "question": question,
                    }
                }
            })
        },
    )
}

fn parse_mcp_envelope(raw: &str) -> Result<JsonRpcEnvelope, String> {
    let trimmed = raw.trim();
    if trimmed.starts_with('{') {
        return serde_json::from_str::<JsonRpcEnvelope>(trimmed)
            .map_err(|err| format!("invalid MCP JSON: {err}"));
    }
    for line in trimmed.lines() {
        if let Some(data) = line.strip_prefix("data:") {
            let candidate = data.trim();
            if candidate.starts_with('{')
                && let Ok(parsed) = serde_json::from_str::<JsonRpcEnvelope>(candidate)
            {
                return Ok(parsed);
            }
        }
    }
    Err("MCP response contained no JSON-RPC payload".to_owned())
}
