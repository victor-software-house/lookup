//! Official `grep.app` MCP Streamable HTTP (`https://mcp.grep.app`) adapter
//! calling the public `searchGitHub` tool over JSON-RPC 2.0.
//!
//! Never calls the anti-bot-gated `grep.app/api/search` web endpoint.

use std::time::Instant;

use reqwest::header::{ACCEPT, CONTENT_TYPE};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::{CodeHit, CodeQuery, CodeSearchScope};
use crate::{http::read_bounded_utf8, paid_fetch::build_paid_client};

/// Maximum response bytes accepted from `mcp.grep.app` (2 MiB).
const MAX_MCP_BODY_BYTES: usize = 2 * 1024 * 1024;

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

pub(super) async fn search_grep_app(
    endpoint: &str,
    query: &CodeQuery,
) -> Result<Vec<CodeHit>, String> {
    (query.scope == CodeSearchScope::Code)
        .then_some(())
        .ok_or_else(|| {
            format!(
                "grep-app only supports `--kind code` (not `{}`)",
                query.scope.as_str()
            )
        })?;
    query.org.is_none().then_some(()).ok_or_else(|| {
        "grep-app does not support `--org`; use `--repo <owner>/` or github".to_owned()
    })?;

    let client = build_paid_client(query.timeout).map_err(|err| err.to_string())?;
    let payload = build_grep_app_payload(query);

    let deadline = Instant::now() + query.timeout;
    let response = client
        .post(endpoint)
        .timeout(query.timeout)
        .header(ACCEPT, "application/json, text/event-stream")
        .header(CONTENT_TYPE, "application/json")
        .body(payload.to_string())
        .send()
        .await
        .map_err(|err| format!("request failed: {err}"))?;
    let status = response.status();
    let (body, _) = read_bounded_utf8(response, deadline, MAX_MCP_BODY_BYTES)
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
    let text_blocks: Vec<&str> = result
        .content
        .iter()
        .filter_map(|entry| entry.text.as_deref())
        .filter(|text| !text.trim().is_empty())
        .collect();
    (!result.is_error).then_some(()).ok_or_else(|| {
        let msg = text_blocks.join("; ");
        if msg.is_empty() { "grep.app MCP returned error".to_owned() } else { msg }
    })?;

    let limit = usize::try_from(query.limit).unwrap_or(10);
    let mut hits = Vec::new();
    for block in text_blocks {
        parse_grep_app_text_block(block, &mut hits, limit);
        if hits.len() >= limit {
            break;
        }
    }
    Ok(hits)
}

fn build_grep_app_payload(query: &CodeQuery) -> Value {
    let mut args = Map::new();
    args.insert("query".to_owned(), Value::String(query.query.clone()));
    if query.regex {
        args.insert("useRegexp".to_owned(), Value::Bool(true));
    }
    if query.case_sensitive {
        args.insert("matchCase".to_owned(), Value::Bool(true));
    }
    if query.whole_word {
        args.insert("matchWholeWords".to_owned(), Value::Bool(true));
    }
    if let Some(lang) = query
        .language
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        args.insert(
            "language".to_owned(),
            Value::Array(vec![Value::String(lang.to_owned())]),
        );
    }
    if let Some(repo) = query
        .repo
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        args.insert("repo".to_owned(), Value::String(repo.to_owned()));
    }
    if let Some(path) = query
        .path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        args.insert("path".to_owned(), Value::String(path.to_owned()));
    }
    json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {
            "name": "searchGitHub",
            "arguments": Value::Object(args),
        }
    })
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

fn parse_grep_app_text_block(block: &str, out: &mut Vec<CodeHit>, limit: usize) {
    let trimmed = block.trim();
    if (trimmed.starts_with('{') || trimmed.starts_with('['))
        && let Ok(parsed) = serde_json::from_str::<Value>(trimmed)
    {
        extract_json_hits(&parsed, out, limit);
        if !out.is_empty() {
            return;
        }
    }

    // Parse structured Markdown/text sections emitted by `searchGitHub`:
    // blocks separated by standalone `---` lines.
    let mut section_lines = Vec::new();
    for line in trimmed.lines() {
        if line.trim() == "---" {
            if out.len() >= limit {
                break;
            }
            if let Some(hit) = parse_text_section(&section_lines.join("\n")) {
                out.push(hit);
            }
            section_lines.clear();
        } else {
            section_lines.push(line);
        }
    }
    if out.len() < limit
        && !section_lines.is_empty()
        && let Some(hit) = parse_text_section(&section_lines.join("\n"))
    {
        out.push(hit);
    }
}

fn extract_json_hits(value: &Value, out: &mut Vec<CodeHit>, limit: usize) {
    let items = value
        .as_array()
        .or_else(|| value.get("results").and_then(Value::as_array))
        .or_else(|| value.get("hits").and_then(Value::as_array));
    let Some(items) = items else {
        return;
    };
    for entry in items {
        if out.len() >= limit {
            break;
        }
        let repo = entry
            .get("repo")
            .or_else(|| entry.get("repository"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        let path = entry.get("path").and_then(Value::as_str).map(str::to_owned);
        let url = entry
            .get("url")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or_else(|| {
                repo.as_deref()
                    .zip(path.as_deref())
                    .map(|(r, p)| format!("https://github.com/{r}/blob/HEAD/{p}"))
            })
            .unwrap_or_default();
        let snippet = entry
            .get("snippet")
            .or_else(|| entry.get("content"))
            .or_else(|| entry.get("code"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_owned();
        if url.is_empty() && snippet.is_empty() {
            continue;
        }
        let title = match (repo.as_deref(), path.as_deref()) {
            (Some(r), Some(p)) => format!("{r}:{p}"),
            (Some(r), None) => r.to_owned(),
            (None, Some(p)) => p.to_owned(),
            (None, None) => url.clone(),
        };
        out.push(CodeHit {
            provider: "grep-app".to_owned(),
            scope: CodeSearchScope::Code,
            repo,
            path,
            title,
            url,
            snippet,
            language: entry
                .get("language")
                .and_then(Value::as_str)
                .map(str::to_owned),
            ref_name: entry
                .get("branch")
                .and_then(Value::as_str)
                .map(str::to_owned),
            line: entry.get("line").and_then(Value::as_u64),
        });
    }
}

fn parse_text_section(section: &str) -> Option<CodeHit> {
    let mut repo: Option<String> = None;
    let mut path: Option<String> = None;
    let mut url: Option<String> = None;
    let mut branch: Option<String> = None;
    let mut snippet_lines = Vec::new();
    let mut in_code = false;

    for line in section.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("```") {
            in_code = !in_code;
            continue;
        }
        if in_code {
            snippet_lines.push(line);
            continue;
        }
        if let Some(val) = strip_label(trimmed, "Repository:") {
            repo = Some(val);
        } else if let Some(val) = strip_label(trimmed, "Path:") {
            path = Some(val);
        } else if let Some(val) = strip_label(trimmed, "URL:") {
            url = Some(val);
        } else if let Some(val) = strip_label(trimmed, "Branch:") {
            branch = Some(val);
        }
    }

    let resolved_url = url.or_else(|| {
        repo.as_deref().zip(path.as_deref()).map(|(r, p)| {
            let b = branch.as_deref().unwrap_or("HEAD");
            format!("https://github.com/{r}/blob/{b}/{p}")
        })
    })?;
    let title = match (repo.as_deref(), path.as_deref()) {
        (Some(r), Some(p)) => format!("{r}:{p}"),
        (Some(r), None) => r.to_owned(),
        (None, Some(p)) => p.to_owned(),
        (None, None) => resolved_url.clone(),
    };
    Some(CodeHit {
        provider: "grep-app".to_owned(),
        scope: CodeSearchScope::Code,
        repo,
        path,
        title,
        url: resolved_url,
        snippet: snippet_lines.join("\n").trim().to_owned(),
        language: None,
        ref_name: branch,
        line: None,
    })
}

fn strip_label(line: &str, prefix: &str) -> Option<String> {
    let rest = line.strip_prefix(prefix)?;
    let trimmed = rest.trim().trim_matches('`');
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}
