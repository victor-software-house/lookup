//! GitHub REST search engine adapter (`/search/code`, `/search/repositories`,
//! `/search/issues`, `/search/commits`) backed by [`GitHubAuth`].

use std::fmt::Write as _;
use std::time::Instant;

use reqwest::header::{ACCEPT, AUTHORIZATION, HeaderValue};
use serde::Deserialize;
use serde_json::Value;
use url::Url;

use super::{CodeHit, CodeQuery, CodeSearchScope};
use crate::client::render::join_paragraphs;
use crate::credentials::github::{GITHUB_API_VERSION, GitHubAuth, parse_rate_limit_headers};
use crate::http::read_bounded_utf8;
use crate::paid_fetch::build_paid_client;

/// Maximum GitHub search JSON payload read (4 MiB).
const MAX_GITHUB_SEARCH_BYTES: usize = 4 * 1024 * 1024;

#[derive(Deserialize)]
struct CodeSearchEnvelope {
    #[serde(default, rename = "items")]
    entries: Vec<GitHubCodeEntry>,
}

#[derive(Deserialize)]
struct GitHubCodeEntry {
    name: String,
    path: String,
    html_url: String,
    sha: Option<String>,
    repository: GitHubRepoStub,
    #[serde(default)]
    text_matches: Vec<TextMatch>,
}

#[derive(Deserialize)]
struct GitHubRepoStub {
    full_name: String,
    language: Option<String>,
}

#[derive(Deserialize)]
struct TextMatch {
    fragment: Option<String>,
}

#[derive(Deserialize)]
struct RepoSearchEnvelope {
    #[serde(default, rename = "items")]
    entries: Vec<GitHubRepoEntry>,
}

#[derive(Deserialize)]
struct GitHubRepoEntry {
    full_name: String,
    html_url: String,
    description: Option<String>,
    language: Option<String>,
    default_branch: Option<String>,
    stargazers_count: Option<u64>,
}

#[derive(Deserialize)]
struct IssueSearchEnvelope {
    #[serde(default, rename = "items")]
    entries: Vec<GitHubIssueEntry>,
}

#[derive(Deserialize)]
struct GitHubIssueEntry {
    number: u64,
    title: String,
    html_url: String,
    state: Option<String>,
    body: Option<String>,
    repository_url: Option<String>,
}

#[derive(Deserialize)]
struct CommitSearchEnvelope {
    #[serde(default, rename = "items")]
    entries: Vec<GitHubCommitEntry>,
}

#[derive(Deserialize)]
struct GitHubCommitEntry {
    sha: String,
    html_url: String,
    repository: GitHubRepoStub,
    commit: GitHubCommitBody,
}

#[derive(Deserialize)]
struct GitHubCommitBody {
    message: String,
}

pub(super) async fn search_github(
    api_base: &str,
    auth: &GitHubAuth,
    query: &CodeQuery,
) -> Result<Vec<CodeHit>, String> {
    if query.regex {
        return Err("github REST search does not support `--regex`".to_owned());
    }
    let host = auth.config().normalized_host();
    let token = auth.resolve_token(&host).await;
    if matches!(
        query.scope,
        CodeSearchScope::Code | CodeSearchScope::Commits
    ) && token.is_none()
    {
        return Err(
            "github code/commit search requires authentication (run `lookup auth login github` or set `GITHUB_TOKEN`)"
                .to_owned(),
        );
    }

    let composed_q = compose_github_query(query);
    let path_segment = match query.scope {
        CodeSearchScope::Code => "/search/code",
        CodeSearchScope::Repos => "/search/repositories",
        CodeSearchScope::Issues => "/search/issues",
        CodeSearchScope::Commits => "/search/commits",
    };
    let trimmed_base = api_base.trim().trim_end_matches('/');
    let mut url = Url::parse(&format!("{trimmed_base}{path_segment}"))
        .map_err(|err| format!("invalid GitHub API URL: {err}"))?;
    url.query_pairs_mut()
        .append_pair("q", &composed_q)
        .append_pair("per_page", &query.limit.to_string());

    let client = build_paid_client(query.timeout).map_err(|err| err.to_string())?;
    let mut req = client
        .get(url.clone())
        .timeout(query.timeout)
        .header(ACCEPT, "application/vnd.github.text-match+json")
        .header("x-github-api-version", GITHUB_API_VERSION);

    if let Some(resolved) = token.as_ref() {
        let trusted = auth.is_trusted_api_url(&host, &url)
            || url.origin()
                == Url::parse(trimmed_base).map_or_else(|_| url.origin(), |base| base.origin());
        if trusted
            && let Ok(val) = HeaderValue::from_str(&format!("Bearer {}", resolved.token.trim()))
        {
            req = req.header(AUTHORIZATION, val);
        }
    }

    let deadline = Instant::now() + query.timeout;
    let response = req
        .send()
        .await
        .map_err(|err| format!("request failed: {err}"))?;
    let status = response.status();
    let bucket = auth.rate_limits().record_headers(&host, response.headers());
    let fallback_bucket = bucket.or_else(|| parse_rate_limit_headers(response.headers()));
    if status.as_u16() == 429
        || (status.as_u16() == 403 && fallback_bucket.as_ref().is_some_and(|b| b.remaining == 0))
    {
        return Err(format!(
            "GitHub {} rate limit exhausted (HTTP {})",
            fallback_bucket
                .as_ref()
                .map_or("search", |b| b.resource.as_str()),
            status.as_u16()
        ));
    }
    let (body, _) = read_bounded_utf8(response, deadline, MAX_GITHUB_SEARCH_BYTES)
        .await
        .map_err(|err| format!("response read failed: {err}"))?;
    if !status.is_success() {
        return Err(format!(
            "HTTP {}: {}",
            status.as_u16(),
            summarize_err(&body)
        ));
    }

    match query.scope {
        CodeSearchScope::Code => parse_code_hits(&body),
        CodeSearchScope::Repos => parse_repo_hits(&body),
        CodeSearchScope::Issues => parse_issue_hits(&body),
        CodeSearchScope::Commits => parse_commit_hits(&body),
    }
}

fn compose_github_query(query: &CodeQuery) -> String {
    let mut parts = vec![query.query.trim().to_owned()];
    if let Some(lang) = query
        .language
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        parts.push(format!("language:{lang}"));
    }
    if let Some(repo) = query
        .repo
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        parts.push(format!("repo:{repo}"));
    }
    if let Some(org) = query
        .org
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        parts.push(format!("org:{org}"));
    }
    if let Some(path) = query
        .path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        parts.push(format!("path:{path}"));
    }
    parts.join(" ")
}

fn parse_code_hits(body: &str) -> Result<Vec<CodeHit>, String> {
    let env: CodeSearchEnvelope =
        serde_json::from_str(body).map_err(|err| format!("invalid GitHub JSON: {err}"))?;
    Ok(env
        .entries
        .into_iter()
        .map(|entry| {
            let fragments: Vec<String> = entry
                .text_matches
                .into_iter()
                .filter_map(|m| m.fragment)
                .map(|frag| frag.trim().to_owned())
                .filter(|frag| !frag.is_empty())
                .collect();
            let snippet = join_paragraphs(&fragments);
            let title = format!("{}:{}", entry.repository.full_name, entry.path);
            CodeHit::new(
                "github",
                CodeSearchScope::Code,
                if title.is_empty() { entry.name } else { title },
                entry.html_url,
                snippet,
            )
            .with_repo(entry.repository.full_name)
            .with_path(entry.path)
            .maybe_language(entry.repository.language)
            .maybe_ref_name(entry.sha)
        })
        .collect())
}

fn parse_repo_hits(body: &str) -> Result<Vec<CodeHit>, String> {
    let env: RepoSearchEnvelope =
        serde_json::from_str(body).map_err(|err| format!("invalid GitHub JSON: {err}"))?;
    Ok(env
        .entries
        .into_iter()
        .map(|entry| {
            let mut snippet = entry.description.unwrap_or_default();
            if let Some(stars) = entry.stargazers_count {
                if !snippet.is_empty() {
                    snippet.push_str(" | ");
                }
                let _ = write!(snippet, "{stars} stars");
            }
            let repo_name = entry.full_name.clone();
            CodeHit::new(
                "github",
                CodeSearchScope::Repos,
                entry.full_name,
                entry.html_url,
                snippet,
            )
            .with_repo(repo_name)
            .maybe_language(entry.language)
            .maybe_ref_name(entry.default_branch)
        })
        .collect())
}

fn parse_issue_hits(body: &str) -> Result<Vec<CodeHit>, String> {
    let env: IssueSearchEnvelope =
        serde_json::from_str(body).map_err(|err| format!("invalid GitHub JSON: {err}"))?;
    Ok(env
        .entries
        .into_iter()
        .map(|entry| {
            let repo = entry
                .repository_url
                .as_deref()
                .and_then(|u| u.split("/repos/").nth(1))
                .map(str::to_owned);
            let excerpt = entry
                .body
                .unwrap_or_default()
                .lines()
                .take(4)
                .collect::<Vec<_>>()
                .join("\n");
            let state = entry.state.unwrap_or_else(|| "open".to_owned());
            CodeHit::new(
                "github",
                CodeSearchScope::Issues,
                format!("#{} [{}]: {}", entry.number, state, entry.title),
                entry.html_url,
                excerpt.trim(),
            )
            .maybe_repo(repo)
        })
        .collect())
}

fn parse_commit_hits(body: &str) -> Result<Vec<CodeHit>, String> {
    let env: CommitSearchEnvelope =
        serde_json::from_str(body).map_err(|err| format!("invalid GitHub JSON: {err}"))?;
    Ok(env
        .entries
        .into_iter()
        .map(|entry| {
            let first_line = entry
                .commit
                .message
                .lines()
                .next()
                .unwrap_or_default()
                .trim();
            let short_sha: String = entry.sha.chars().take(8).collect();
            let repo_name = entry.repository.full_name.clone();
            CodeHit::new(
                "github",
                CodeSearchScope::Commits,
                format!("{repo_name} ({short_sha}): {first_line}"),
                entry.html_url,
                entry.commit.message.trim(),
            )
            .with_repo(repo_name)
            .maybe_language(entry.repository.language)
            .with_ref_name(entry.sha)
        })
        .collect())
}

fn summarize_err(body: &str) -> String {
    serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|val| {
            val.get("message")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_else(|| body.chars().take(160).collect())
}
