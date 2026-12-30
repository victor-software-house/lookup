//! GitLab v4 search API adapter (`/api/v4/search`, project-scoped, and
//! group-scoped search with `zoekt` regex support).

use std::{
    collections::{BTreeSet, HashMap},
    env,
    fs::File,
    io::Read as _,
    path::{Path, PathBuf},
    sync::Arc,
    time::Instant,
};

use reqwest::{
    Client,
    header::{ACCEPT, HeaderValue},
};
use serde::Deserialize;
use tokio::{sync::Semaphore, task::JoinSet};
use url::{Url, form_urlencoded::byte_serialize};

use super::{CodeHit, CodeQuery, CodeSearchScope};
use crate::{http::read_bounded_utf8, paid_fetch::build_paid_client};

/// Maximum GitLab search JSON payload read (4 MiB).
const MAX_GITLAB_SEARCH_BYTES: usize = 4 * 1024 * 1024;

/// Maximum concurrent `/api/v4/projects/{id}` slug lookups per global search.
const MAX_GITLAB_SLUG_CONCURRENCY: usize = 6;

/// Maximum `glab-cli/config.yml` bytes read (256 KiB).
const MAX_GLAB_CONFIG_BYTES: u64 = 256 * 1024;

enum GlabScanState {
    SeekingHosts,
    SeekingHost { hosts_indent: usize },
    InTargetHost { target_indent: usize },
}

/// Parses a host-scoped `token:` value from a `glab` CLI `config.yml` document
/// without adding a YAML parser dependency.
#[must_use]
pub fn parse_glab_config_yml(content: &str, host: &str) -> Option<String> {
    let target = normalize_gitlab_host(host);
    if target.is_empty() {
        return None;
    }
    let mut state = GlabScanState::SeekingHosts;

    for raw_line in content.lines() {
        let trimmed_end = raw_line.trim_end();
        let trimmed = trimmed_end.trim_start();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let indent = trimmed_end.len().saturating_sub(trimmed.len());
        match state {
            GlabScanState::SeekingHosts => {
                if indent == 0 && trimmed == "hosts:" {
                    state = GlabScanState::SeekingHost { hosts_indent: 0 };
                }
            }
            GlabScanState::SeekingHost { hosts_indent } => {
                if indent <= hosts_indent {
                    break;
                }
                if is_matching_glab_host_header(trimmed, &target) {
                    state = GlabScanState::InTargetHost {
                        target_indent: indent,
                    };
                }
            }
            GlabScanState::InTargetHost { target_indent } => {
                if indent <= target_indent {
                    break;
                }
                if let Some(token) = parse_glab_token_entry(trimmed) {
                    return Some(token);
                }
            }
        }
    }
    None
}

fn is_matching_glab_host_header(trimmed: &str, target: &str) -> bool {
    trimmed
        .strip_suffix(':')
        .is_some_and(|raw_host| normalize_gitlab_host(unquote_scalar(raw_host.trim())) == target)
}

fn parse_glab_token_entry(trimmed: &str) -> Option<String> {
    let (key, val) = trimmed.split_once(':')?;
    if key.trim() != "token" {
        return None;
    }
    let cleaned = strip_yaml_scalar(val);
    (!cleaned.is_empty()).then_some(cleaned)
}

/// Reads a host-scoped token for `base_url` from `override_path` or the
/// standard `glab` CLI `config.yml` paths (`$GLAB_CONFIG_DIR`,
/// `$XDG_CONFIG_HOME/glab-cli`, `~/.config/glab-cli`, and macOS
/// `~/Library/Application Support/glab-cli`).
#[must_use]
pub fn read_glab_config_token(override_path: Option<&Path>, base_url: &str) -> Option<String> {
    let host = extract_gitlab_host(base_url);
    if host.is_empty() {
        return None;
    }
    let candidates: Vec<PathBuf> =
        override_path.map_or_else(default_glab_config_paths, |path| vec![path.to_path_buf()]);
    for path in candidates {
        let Ok(file) = File::open(&path) else {
            continue;
        };
        let mut buf = String::new();
        if file
            .take(MAX_GLAB_CONFIG_BYTES)
            .read_to_string(&mut buf)
            .is_ok()
            && let Some(token) = parse_glab_config_yml(&buf, &host)
        {
            return Some(token);
        }
    }
    None
}

fn default_glab_config_paths() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Some(dir) = env::var_os("GLAB_CONFIG_DIR").filter(|val| !val.is_empty()) {
        paths.push(PathBuf::from(dir).join("config.yml"));
        return paths;
    }
    if let Some(xdg) = env::var_os("XDG_CONFIG_HOME").filter(|val| !val.is_empty()) {
        paths.push(PathBuf::from(xdg).join("glab-cli").join("config.yml"));
    }
    if let Some(home) = env::var_os("HOME").filter(|val| !val.is_empty()) {
        let home_path = Path::new(&home);
        paths.push(home_path.join(".config/glab-cli/config.yml"));
        paths.push(home_path.join("Library/Application Support/glab-cli/config.yml"));
    }
    paths
}

fn extract_gitlab_host(base_url: &str) -> String {
    Url::parse(base_url.trim())
        .ok()
        .and_then(|url| {
            let host = url.host_str()?;
            Some(
                url.port()
                    .map_or_else(|| host.to_owned(), |port| format!("{host}:{port}")),
            )
        })
        .map_or_else(
            || normalize_gitlab_host(base_url),
            |host| normalize_gitlab_host(&host),
        )
}

fn normalize_gitlab_host(raw: &str) -> String {
    raw.trim()
        .trim_start_matches("https://")
        .trim_start_matches("http://")
        .trim_end_matches('/')
        .split('/')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase()
}

fn strip_yaml_scalar(raw: &str) -> String {
    let mut trimmed = raw.trim();
    if let Some(tag) = trimmed.strip_prefix("!!") {
        let (tag_name, rest) = tag
            .split_once(char::is_whitespace)
            .map_or((tag, ""), |(name, tail)| (name, tail.trim()));
        if tag_name.eq_ignore_ascii_case("null") {
            return String::new();
        }
        trimmed = rest;
    }
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return String::new();
    }
    for quote in ['"', '\''] {
        if let Some((value, _)) = trimmed
            .strip_prefix(quote)
            .and_then(|rest| rest.split_once(quote))
        {
            return value.to_owned();
        }
    }
    trimmed
        .split(" #")
        .next()
        .map_or_else(String::new, |val| val.trim().to_owned())
}

fn unquote_scalar(raw: &str) -> &str {
    raw.strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .or_else(|| raw.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))
        .unwrap_or(raw)
}

#[derive(Deserialize)]
struct GitLabBlobEntry {
    basename: Option<String>,
    #[serde(rename = "data")]
    snippet: Option<String>,
    path: Option<String>,
    #[serde(rename = "ref")]
    git_ref: Option<String>,
    startline: Option<u64>,
    project_id: Option<u64>,
}

#[derive(Deserialize)]
struct GitLabProjectPath {
    path_with_namespace: String,
}

#[derive(Deserialize)]
struct GitLabProjectEntry {
    path_with_namespace: String,
    web_url: String,
    description: Option<String>,
    default_branch: Option<String>,
}

#[derive(Deserialize)]
struct GitLabIssueEntry {
    iid: u64,
    title: String,
    web_url: String,
    state: Option<String>,
    description: Option<String>,
}

#[derive(Deserialize)]
struct GitLabCommitEntry {
    id: String,
    title: String,
    message: Option<String>,
    web_url: Option<String>,
}

pub(super) async fn search_gitlab(
    base_url: &str,
    token: Option<&str>,
    query: &CodeQuery,
) -> Result<Vec<CodeHit>, String> {
    let Some(secret) = token.map(str::trim).filter(|s| !s.is_empty()) else {
        return Err(
            "gitlab search requires authentication (set `GITLAB_TOKEN`, log in with `glab auth login`, or run `lookup auth set gitlab`)"
                .to_owned(),
        );
    };
    let trimmed_base = base_url.trim().trim_end_matches('/');
    let api_path = query
        .repo
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map_or_else(
            || {
                query
                    .org
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map_or_else(
                        || "/api/v4/search".to_owned(),
                        |org| {
                            let encoded: String = byte_serialize(org.as_bytes()).collect();
                            format!("/api/v4/groups/{encoded}/search")
                        },
                    )
            },
            |repo| {
                let encoded: String = byte_serialize(repo.as_bytes()).collect();
                format!("/api/v4/projects/{encoded}/search")
            },
        );

    let scope_param = match query.scope {
        CodeSearchScope::Code => "blobs",
        CodeSearchScope::Repos => "projects",
        CodeSearchScope::Issues => "issues",
        CodeSearchScope::Commits => "commits",
    };
    let mut url = Url::parse(&format!("{trimmed_base}{api_path}"))
        .map_err(|err| format!("invalid GitLab API URL: {err}"))?;
    {
        let mut pairs = url.query_pairs_mut();
        pairs.append_pair("scope", scope_param);
        pairs.append_pair("search", query.query.trim());
        pairs.append_pair("per_page", &query.limit.to_string());
        if query.scope == CodeSearchScope::Code && query.regex {
            pairs.append_pair("search_type", "zoekt");
        }
    }

    let client = build_paid_client(query.timeout).map_err(|err| err.to_string())?;
    let token_header =
        HeaderValue::from_str(secret).map_err(|err| format!("invalid GitLab token: {err}"))?;
    let deadline = Instant::now() + query.timeout;
    let response = client
        .get(url)
        .timeout(query.timeout)
        .header(ACCEPT, "application/json")
        .header("private-token", token_header.clone())
        .send()
        .await
        .map_err(|err| format!("request failed: {err}"))?;
    let status = response.status();
    let (body, _) = read_bounded_utf8(response, deadline, MAX_GITLAB_SEARCH_BYTES)
        .await
        .map_err(|err| format!("response read failed: {err}"))?;
    if !status.is_success() {
        return Err(format!("HTTP {}", status.as_u16()));
    }

    match query.scope {
        CodeSearchScope::Code => {
            parse_blob_hits(
                &client,
                &token_header,
                deadline,
                trimmed_base,
                query.repo.as_deref(),
                &body,
            )
            .await
        }
        CodeSearchScope::Repos => parse_project_hits(&body),
        CodeSearchScope::Issues => parse_issue_hits(&body),
        CodeSearchScope::Commits => parse_commit_hits(trimmed_base, &body),
    }
}

async fn parse_blob_hits(
    client: &Client,
    token_header: &HeaderValue,
    deadline: Instant,
    base_url: &str,
    repo_hint: Option<&str>,
    body: &str,
) -> Result<Vec<CodeHit>, String> {
    let entries: Vec<GitLabBlobEntry> =
        serde_json::from_str(body).map_err(|err| format!("invalid GitLab JSON: {err}"))?;
    let mut project_paths: HashMap<u64, String> = HashMap::new();
    if repo_hint.is_none() {
        let unique_ids: BTreeSet<u64> = entries.iter().filter_map(|e| e.project_id).collect();
        if !unique_ids.is_empty() {
            let sem = Arc::new(Semaphore::new(MAX_GITLAB_SLUG_CONCURRENCY));
            let mut set = JoinSet::new();
            for id in unique_ids {
                let sem = Arc::clone(&sem);
                let client = client.clone();
                let token_header = token_header.clone();
                let base_url = base_url.to_owned();
                set.spawn(async move {
                    let Ok(_permit) = sem.acquire_owned().await else {
                        return (id, None);
                    };
                    let slug = resolve_gitlab_project_slug(
                        &client,
                        &token_header,
                        deadline,
                        &base_url,
                        id,
                    )
                    .await;
                    (id, slug)
                });
            }
            while let Some(joined) = set.join_next().await {
                if let Ok((id, Some(slug))) = joined {
                    project_paths.insert(id, slug);
                }
            }
        }
    }
    Ok(entries
        .into_iter()
        .map(|entry| {
            let path = entry.path.clone().or(entry.basename);
            let resolved_slug = repo_hint.map(str::to_owned).or_else(|| {
                entry
                    .project_id
                    .and_then(|id| project_paths.get(&id).cloned())
            });
            let repo = resolved_slug
                .clone()
                .or_else(|| entry.project_id.map(|id| format!("project/{id}")));
            let git_ref = entry.git_ref.clone().unwrap_or_else(|| "HEAD".to_owned());
            let url = match (resolved_slug.as_deref(), path.as_deref()) {
                (Some(slug), Some(p)) => format!("{base_url}/{slug}/-/blob/{git_ref}/{p}"),
                _ => match (entry.project_id, path.as_deref()) {
                    (Some(id), Some(p)) => {
                        format!("{base_url}/-/project/{id}/-/blob/{git_ref}/{p}")
                    }
                    _ => base_url.to_owned(),
                },
            };
            let title = match (repo.as_deref(), path.as_deref()) {
                (Some(r), Some(p)) => format!("{r}:{p}"),
                (None, Some(p)) => p.to_owned(),
                (Some(r), None) => r.to_owned(),
                (None, None) => url.clone(),
            };
            CodeHit::new(
                "gitlab",
                CodeSearchScope::Code,
                title,
                url,
                entry.snippet.unwrap_or_default().trim(),
            )
            .maybe_repo(repo)
            .maybe_path(path)
            .maybe_ref_name(entry.git_ref)
            .maybe_line(entry.startline)
        })
        .collect())
}

async fn resolve_gitlab_project_slug(
    client: &Client,
    token_header: &HeaderValue,
    deadline: Instant,
    base_url: &str,
    project_id: u64,
) -> Option<String> {
    let remaining = deadline.checked_duration_since(Instant::now())?;
    if remaining.is_zero() {
        return None;
    }
    let url = Url::parse(&format!("{base_url}/api/v4/projects/{project_id}")).ok()?;
    let response = client
        .get(url)
        .timeout(remaining)
        .header(ACCEPT, "application/json")
        .header("private-token", token_header.clone())
        .send()
        .await
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    let (body, _) = read_bounded_utf8(response, deadline, 256 * 1024)
        .await
        .ok()?;
    let parsed: GitLabProjectPath = serde_json::from_str(&body).ok()?;
    let trimmed = parsed.path_with_namespace.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn parse_project_hits(body: &str) -> Result<Vec<CodeHit>, String> {
    let entries: Vec<GitLabProjectEntry> =
        serde_json::from_str(body).map_err(|err| format!("invalid GitLab JSON: {err}"))?;
    Ok(entries
        .into_iter()
        .map(|entry| {
            let repo_name = entry.path_with_namespace.clone();
            CodeHit::new(
                "gitlab",
                CodeSearchScope::Repos,
                entry.path_with_namespace,
                entry.web_url,
                entry.description.unwrap_or_default().trim(),
            )
            .with_repo(repo_name)
            .maybe_ref_name(entry.default_branch)
        })
        .collect())
}

fn parse_issue_hits(body: &str) -> Result<Vec<CodeHit>, String> {
    let entries: Vec<GitLabIssueEntry> =
        serde_json::from_str(body).map_err(|err| format!("invalid GitLab JSON: {err}"))?;
    Ok(entries
        .into_iter()
        .map(|entry| {
            let state = entry.state.unwrap_or_else(|| "opened".to_owned());
            CodeHit {
                provider: "gitlab".to_owned(),
                scope: CodeSearchScope::Issues,
                repo: None,
                path: None,
                title: format!("#{} [{}]: {}", entry.iid, state, entry.title),
                url: entry.web_url,
                snippet: entry.description.unwrap_or_default().trim().to_owned(),
                language: None,
                ref_name: None,
                line: None,
            }
        })
        .collect())
}

fn parse_commit_hits(base_url: &str, body: &str) -> Result<Vec<CodeHit>, String> {
    let entries: Vec<GitLabCommitEntry> =
        serde_json::from_str(body).map_err(|err| format!("invalid GitLab JSON: {err}"))?;
    Ok(entries
        .into_iter()
        .map(|entry| {
            let short_sha: String = entry.id.chars().take(8).collect();
            CodeHit {
                provider: "gitlab".to_owned(),
                scope: CodeSearchScope::Commits,
                repo: None,
                path: None,
                title: format!("({short_sha}) {}", entry.title),
                url: entry
                    .web_url
                    .unwrap_or_else(|| format!("{base_url}/commit/{}", entry.id)),
                snippet: entry.message.unwrap_or(entry.title).trim().to_owned(),
                language: None,
                ref_name: Some(entry.id),
                line: None,
            }
        })
        .collect())
}
