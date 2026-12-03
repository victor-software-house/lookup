//! GitHub site handler (`github.com` repos, blobs, trees, issues, and pull
//! requests).
//!
//! Uses `raw.githubusercontent.com` for file blobs and the GitHub REST API for
//! repos, trees, issues, and pull requests. When `GITHUB_TOKEN` is set in the
//! environment, REST API calls use a dedicated `RedirectPolicy::none()` client
//! so credentials can never leak across redirects.

use std::env;
use std::fmt::Write as _;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use reqwest::Client;
use reqwest::header::{ACCEPT, AUTHORIZATION, HeaderValue};
use serde::Deserialize;
use tokio::time;
use url::Url;

use super::{GitHubTarget, SiteContext, SiteOutput, is_safe_segment, join_base, push_paragraph};
use crate::fetch::FetchResult;
use crate::http::read_bounded_utf8;
use crate::paid_fetch::build_paid_client;

const RESERVED_TOP_LEVEL: &[&str] = &[
    "about",
    "account",
    "apps",
    "collections",
    "contact",
    "customer-stories",
    "enterprise",
    "events",
    "explore",
    "features",
    "gist",
    "issues",
    "login",
    "marketplace",
    "new",
    "notifications",
    "orgs",
    "pricing",
    "pulls",
    "search",
    "security",
    "sessions",
    "settings",
    "signup",
    "sponsors",
    "team",
    "topics",
    "trending",
];

pub(super) fn match_github(host: &str, segments: &[&str]) -> Option<GitHubTarget> {
    if host != "github.com" && host != "www.github.com" {
        return None;
    }
    if segments.len() < 2 {
        return None;
    }
    let owner = segments[0];
    let repo = segments[1].trim_end_matches(".git");
    if !is_safe_segment(owner)
        || !is_safe_segment(repo)
        || RESERVED_TOP_LEVEL.contains(&owner.to_ascii_lowercase().as_str())
    {
        return None;
    }

    match segments.get(2).copied() {
        None => Some(GitHubTarget::Repo {
            owner: owner.to_owned(),
            repo: repo.to_owned(),
        }),
        Some("blob") if segments.len() >= 5 && segments[3..].iter().all(|s| is_safe_segment(s)) => {
            Some(GitHubTarget::Blob {
                owner: owner.to_owned(),
                repo: repo.to_owned(),
                git_ref: segments[3].to_owned(),
                path: segments[4..].join("/"),
            })
        }
        Some("tree") if segments.len() == 4 && is_safe_segment(segments[3]) => {
            Some(GitHubTarget::Tree {
                owner: owner.to_owned(),
                repo: repo.to_owned(),
                git_ref: segments[3].to_owned(),
                path: String::new(),
            })
        }
        Some("issues") if segments.len() == 4 => {
            let number = segments[3].parse::<u64>().ok()?;
            Some(GitHubTarget::Issue {
                owner: owner.to_owned(),
                repo: repo.to_owned(),
                number,
            })
        }
        Some("pull") if segments.len() >= 4 => {
            let number = segments[3].parse::<u64>().ok()?;
            Some(GitHubTarget::Pull {
                owner: owner.to_owned(),
                repo: repo.to_owned(),
                number,
            })
        }
        _ => None,
    }
}

pub(super) async fn fetch_github(
    ctx: &SiteContext<'_>,
    target: &GitHubTarget,
) -> Option<FetchResult> {
    match target {
        GitHubTarget::Blob {
            owner,
            repo,
            git_ref,
            path,
        } => fetch_blob(ctx, owner, repo, git_ref, path).await,
        GitHubTarget::Repo { owner, repo } => fetch_repo(ctx, owner, repo).await,
        GitHubTarget::Tree {
            owner,
            repo,
            git_ref,
            path,
        } => fetch_tree(ctx, owner, repo, git_ref, path).await,
        GitHubTarget::Issue {
            owner,
            repo,
            number,
        } => fetch_issue_or_pull(ctx, owner, repo, *number, "Issue").await,
        GitHubTarget::Pull {
            owner,
            repo,
            number,
        } => fetch_issue_or_pull(ctx, owner, repo, *number, "Pull Request").await,
    }
}

async fn fetch_blob(
    ctx: &SiteContext<'_>,
    owner: &str,
    repo: &str,
    git_ref: &str,
    path: &str,
) -> Option<FetchResult> {
    let raw_url = join_base(
        &ctx.endpoints.github_raw,
        &format!("/{owner}/{repo}/{git_ref}/{path}"),
    )?;
    let payload = ctx.fetch_text(&raw_url, "text/plain, */*;q=0.8").await?;
    Some(ctx.build_result(SiteOutput {
        final_url: payload.final_url,
        content_type: &payload.content_type,
        method: "site:github",
        body: payload.body,
        truncated: payload.truncated,
    }))
}

#[derive(Deserialize)]
struct RepoApi {
    full_name: String,
    description: Option<String>,
    homepage: Option<String>,
    language: Option<String>,
    default_branch: Option<String>,
    stargazers_count: Option<u64>,
    forks_count: Option<u64>,
    license: Option<LicenseApi>,
    topics: Option<Vec<String>>,
}

#[derive(Deserialize)]
struct LicenseApi {
    spdx_id: Option<String>,
    name: Option<String>,
}

async fn fetch_repo(ctx: &SiteContext<'_>, owner: &str, repo: &str) -> Option<FetchResult> {
    let api_url = join_base(&ctx.endpoints.github_api, &format!("/repos/{owner}/{repo}"))?;
    let (raw_json, mut truncated) =
        github_api_get(ctx, &api_url, "application/vnd.github+json").await?;
    let info: RepoApi = serde_json::from_str(&raw_json).ok()?;

    let mut out = format!("# {}", info.full_name);
    if let Some(desc) = info.description.as_deref() {
        push_paragraph(&mut out, desc);
    }
    let mut meta = Vec::new();
    if let Some(lang) = info.language.as_deref() {
        meta.push(format!("- Language: {lang}"));
    }
    if let Some(stars) = info.stargazers_count {
        meta.push(format!("- Stars: {stars}"));
    }
    if let Some(forks) = info.forks_count {
        meta.push(format!("- Forks: {forks}"));
    }
    if let Some(branch) = info.default_branch.as_deref() {
        meta.push(format!("- Default branch: {branch}"));
    }
    if let Some(lic) = info
        .license
        .as_ref()
        .and_then(|l| l.spdx_id.as_deref().or(l.name.as_deref()))
    {
        meta.push(format!("- License: {lic}"));
    }
    if let Some(home) = info.homepage.as_deref().filter(|s| !s.trim().is_empty()) {
        meta.push(format!("- Homepage: {home}"));
    }
    if let Some(topics) = info.topics.as_ref().filter(|t| !t.is_empty()) {
        meta.push(format!("- Topics: {}", topics.join(", ")));
    }
    if !meta.is_empty() {
        push_paragraph(&mut out, &meta.join("\n"));
    }

    if let Some(readme_url) = join_base(
        &ctx.endpoints.github_api,
        &format!("/repos/{owner}/{repo}/readme"),
    ) && let Some((readme, readme_trunc)) =
        github_api_get(ctx, &readme_url, "application/vnd.github.raw+json").await
    {
        truncated |= readme_trunc;
        push_paragraph(&mut out, &readme);
    }

    Some(ctx.build_result(SiteOutput {
        final_url: api_url,
        content_type: "text/markdown",
        method: "site:github",
        body: out,
        truncated,
    }))
}

#[derive(Deserialize)]
struct TreeEntryApi {
    name: String,
    #[serde(rename = "type")]
    kind: String,
    size: Option<u64>,
}

async fn fetch_tree(
    ctx: &SiteContext<'_>,
    owner: &str,
    repo: &str,
    git_ref: &str,
    path: &str,
) -> Option<FetchResult> {
    let suffix = if path.is_empty() {
        format!("/repos/{owner}/{repo}/contents?ref={git_ref}")
    } else {
        format!("/repos/{owner}/{repo}/contents/{path}?ref={git_ref}")
    };
    let api_url = join_base(&ctx.endpoints.github_api, &suffix)?;
    let (raw_json, truncated) =
        github_api_get(ctx, &api_url, "application/vnd.github+json").await?;
    let entries: Vec<TreeEntryApi> = serde_json::from_str(&raw_json).ok()?;
    let heading = if path.is_empty() {
        format!("# {owner}/{repo} ({git_ref})")
    } else {
        format!("# {owner}/{repo}/{path} ({git_ref})")
    };
    let mut out = heading;
    let mut lines = Vec::new();
    for entry in entries {
        let size = entry
            .size
            .filter(|sz| *sz > 0)
            .map_or_else(String::new, |sz| format!(" ({sz} bytes)"));
        lines.push(format!("- [{}] {}{size}", entry.kind, entry.name));
    }
    push_paragraph(&mut out, &lines.join("\n"));
    Some(ctx.build_result(SiteOutput {
        final_url: api_url,
        content_type: "text/markdown",
        method: "site:github",
        body: out,
        truncated,
    }))
}

#[derive(Deserialize)]
struct IssueApi {
    number: u64,
    title: String,
    state: String,
    user: Option<UserApi>,
    labels: Option<Vec<LabelApi>>,
    body: Option<String>,
}

#[derive(Deserialize)]
struct UserApi {
    login: String,
}

#[derive(Deserialize)]
struct LabelApi {
    name: String,
}

#[derive(Deserialize)]
struct CommentApi {
    user: Option<UserApi>,
    body: Option<String>,
}

async fn fetch_issue_or_pull(
    ctx: &SiteContext<'_>,
    owner: &str,
    repo: &str,
    number: u64,
    kind_label: &str,
) -> Option<FetchResult> {
    let api_url = join_base(
        &ctx.endpoints.github_api,
        &format!("/repos/{owner}/{repo}/issues/{number}"),
    )?;
    let (raw_json, mut truncated) =
        github_api_get(ctx, &api_url, "application/vnd.github+json").await?;
    let issue: IssueApi = serde_json::from_str(&raw_json).ok()?;

    let mut out = format!("# {kind_label} #{}: {}", issue.number, issue.title);
    let mut meta = vec![
        format!("- Repository: {owner}/{repo}"),
        format!("- State: {}", issue.state),
    ];
    if let Some(user) = issue.user.as_ref() {
        meta.push(format!("- Author: @{}", user.login));
    }
    if let Some(labels) = issue.labels.as_ref().filter(|l| !l.is_empty()) {
        let names: Vec<&str> = labels.iter().map(|l| l.name.as_str()).collect();
        meta.push(format!("- Labels: {}", names.join(", ")));
    }
    push_paragraph(&mut out, &meta.join("\n"));
    if let Some(body) = issue.body.as_deref() {
        push_paragraph(&mut out, body);
    }

    if let Some(comments_url) = join_base(
        &ctx.endpoints.github_api,
        &format!("/repos/{owner}/{repo}/issues/{number}/comments?per_page=20"),
    ) && let Some((comments_json, comments_trunc)) =
        github_api_get(ctx, &comments_url, "application/vnd.github+json").await
        && let Ok(comments) = serde_json::from_str::<Vec<CommentApi>>(&comments_json)
    {
        truncated |= comments_trunc;
        for comment in comments {
            let Some(body) = comment.body.as_deref().filter(|b| !b.trim().is_empty()) else {
                continue;
            };
            let author = comment
                .user
                .as_ref()
                .map_or("unknown", |u| u.login.as_str());
            let mut section = String::new();
            let _ = writeln!(section, "## Comment by @{author}");
            section.push('\n');
            section.push_str(body.trim());
            push_paragraph(&mut out, &section);
        }
    }

    Some(ctx.build_result(SiteOutput {
        final_url: api_url,
        content_type: "text/markdown",
        method: "site:github",
        body: out,
        truncated,
    }))
}

fn shared_github_auth_client() -> Option<&'static Client> {
    static AUTH_CLIENT: OnceLock<Option<Client>> = OnceLock::new();
    AUTH_CLIENT
        .get_or_init(|| build_paid_client(Duration::from_secs(60)).ok())
        .as_ref()
}

async fn github_api_get(ctx: &SiteContext<'_>, url: &Url, accept: &str) -> Option<(String, bool)> {
    let token = env::var("GITHUB_TOKEN")
        .ok()
        .filter(|val| !val.trim().is_empty());
    let send_token = url.scheme() == "https" && url.host_str() == Some("api.github.com");
    let Some(token) = token.filter(|_| send_token) else {
        let payload = ctx.fetch_text(url, accept).await?;
        return Some((payload.body, payload.truncated));
    };

    // Reuse one non-redirecting client so GITHUB_TOKEN never leaks across
    // redirects and chained GitHub API calls share the TLS pool and deadline.
    let auth_client = shared_github_auth_client()?;
    let left = ctx.deadline.checked_duration_since(Instant::now())?;
    let header_budget = if ctx.options.ttfb_timeout.is_zero() {
        left
    } else {
        left.min(ctx.options.ttfb_timeout)
    };
    let auth_header = HeaderValue::from_str(&format!("Bearer {}", token.trim())).ok()?;
    let response = time::timeout(
        header_budget,
        auth_client
            .get(url.clone())
            .timeout(left)
            .header(ACCEPT, accept)
            .header(AUTHORIZATION, auth_header)
            .header("x-github-api-version", "2022-11-28")
            .send(),
    )
    .await
    .ok()?
    .ok()?;
    if !response.status().is_success() {
        return None;
    }
    read_bounded_utf8(response, ctx.deadline, ctx.options.max_body_bytes)
        .await
        .ok()
}
