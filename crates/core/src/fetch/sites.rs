//! Step 1 site-specific public API handlers (`LKP-003`, `LKP-015`): `github`,
//! `docs-rs`, `crates-io`, `npm`, `pypi`, `stackoverflow`, `hackernews`,
//! `wikipedia`, `arxiv`, and `rfc`.
//!
//! Each handler matches a well-known host and path pattern and translates the
//! page URL into a direct call to that site's public API or plain-text endpoint
//! before the generic HTML pipeline runs. Non-matching URLs return `None` with
//! zero network traffic, and any handler error falls through cleanly to generic
//! fetch steps 2 through 7.

mod github;
mod hackernews;
mod knowledge;
mod packages;

use std::time::{Duration, Instant};

use reqwest::Client;
use url::Url;
use yolowhtml::{Options as YoloOptions, process as yolo_process};

use crate::fetch::{FetchOptions, FetchResult};
use crate::http::{HttpOutcome, HttpPayload, HttpRequestOptions, get_text_with};
use crate::quality::has_minimum_length;

/// Base URLs for the ten site API handlers (real public origins by default,
/// injectable for offline fixture tests).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SiteEndpoints {
    /// GitHub REST API base (`https://api.github.com`).
    pub github_api: String,
    /// GitHub raw content base (`https://raw.githubusercontent.com`).
    pub github_raw: String,
    /// docs.rs origin override (when `None`, uses the matched URL directly).
    pub docs_rs: Option<String>,
    /// crates.io API base (`https://crates.io`).
    pub crates_io: String,
    /// npm registry base (`https://registry.npmjs.org`).
    pub npm: String,
    /// `PyPI` JSON API base (`https://pypi.org`).
    pub pypi: String,
    /// `pkg.go.dev` base (`https://pkg.go.dev`).
    pub pkg_go_dev: String,
    /// Stack Exchange API base (`https://api.stackexchange.com`).
    pub stackexchange: String,
    /// Hacker News Firebase API base (`https://hacker-news.firebaseio.com`).
    pub hackernews: String,
    /// Wikipedia origin override (when `None`, uses `https://{lang}.wikipedia.org`).
    pub wikipedia: Option<String>,
    /// arXiv Atom API base (`https://export.arxiv.org`).
    pub arxiv: String,
    /// RFC Editor base (`https://www.rfc-editor.org`).
    pub rfc_editor: String,
}

impl Default for SiteEndpoints {
    fn default() -> Self {
        Self {
            github_api: "https://api.github.com".to_owned(),
            github_raw: "https://raw.githubusercontent.com".to_owned(),
            docs_rs: None,
            crates_io: "https://crates.io".to_owned(),
            npm: "https://registry.npmjs.org".to_owned(),
            pypi: "https://pypi.org".to_owned(),
            pkg_go_dev: "https://pkg.go.dev".to_owned(),
            stackexchange: "https://api.stackexchange.com".to_owned(),
            hackernews: "https://hacker-news.firebaseio.com".to_owned(),
            wikipedia: None,
            arxiv: "https://export.arxiv.org".to_owned(),
            rfc_editor: "https://www.rfc-editor.org".to_owned(),
        }
    }
}

/// GitHub URL shape matched by [`match_site`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GitHubTarget {
    /// Repository root (`github.com/{owner}/{repo}`).
    Repo {
        /// Repository owner.
        owner: String,
        /// Repository name.
        repo: String,
    },
    /// File blob (`github.com/{owner}/{repo}/blob/{git_ref}/{path}`).
    Blob {
        /// Repository owner.
        owner: String,
        /// Repository name.
        repo: String,
        /// Branch, tag, or commit ref.
        git_ref: String,
        /// Repository-relative file path.
        path: String,
    },
    /// Directory tree (`github.com/{owner}/{repo}/tree/{git_ref}[/{path}]`).
    Tree {
        /// Repository owner.
        owner: String,
        /// Repository name.
        repo: String,
        /// Branch, tag, or commit ref.
        git_ref: String,
        /// Optional subdirectory path.
        path: String,
    },
    /// Issue (`github.com/{owner}/{repo}/issues/{number}`).
    Issue {
        /// Repository owner.
        owner: String,
        /// Repository name.
        repo: String,
        /// Issue number.
        number: u64,
    },
    /// Pull request (`github.com/{owner}/{repo}/pull/{number}`).
    Pull {
        /// Repository owner.
        owner: String,
        /// Repository name.
        repo: String,
        /// Pull request number.
        number: u64,
    },
}

/// Matched site API handler target returned by [`match_site`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SiteMatch {
    /// GitHub repository, blob, tree, issue, or pull request.
    GitHub(GitHubTarget),
    /// `docs.rs` rustdoc page.
    DocsRs {
        /// Crate name.
        crate_name: String,
    },
    /// `crates.io` crate page.
    CratesIo {
        /// Crate name.
        crate_name: String,
        /// Optional pinned crate version.
        version: Option<String>,
    },
    /// `npmjs.com` package page (supports `@scope/pkg`).
    Npm {
        /// Package name (for example `zod` or `@scope/pkg`).
        package: String,
        /// Optional pinned version.
        version: Option<String>,
    },
    /// `pypi.org` project page.
    PyPi {
        /// Distribution name.
        package: String,
        /// Optional pinned release version.
        version: Option<String>,
    },
    /// `pkg.go.dev` Go module or package documentation page.
    PkgGoDev {
        /// Go module or package import path.
        module_path: String,
        /// Optional pinned version suffix (`@v1.2.3`).
        version: Option<String>,
    },
    /// Stack Overflow or Stack Exchange question.
    StackOverflow {
        /// Stack Exchange `site` API parameter (for example `stackoverflow`).
        site_param: String,
        /// Numeric question identifier.
        question_id: u64,
    },
    /// Hacker News item (`news.ycombinator.com/item?id=<u64>`).
    HackerNews {
        /// Numeric Hacker News item identifier.
        item_id: u64,
    },
    /// Wikipedia article (`{lang}.wikipedia.org/wiki/{title}`).
    Wikipedia {
        /// Language subdomain (for example `en`).
        lang: String,
        /// Encoded article title segment.
        title: String,
    },
    /// arXiv paper abstract, HTML, or PDF URL.
    Arxiv {
        /// arXiv identifier (for example `2401.00001` or `2401.00001v2`).
        id: String,
    },
    /// IETF RFC page on `rfc-editor.org` or `datatracker.ietf.org`.
    Rfc {
        /// Numeric RFC number.
        number: u32,
    },
}

impl SiteMatch {
    /// Canonical handler method name recorded in [`FetchResult::method`].
    #[must_use]
    pub const fn method_name(&self) -> &'static str {
        match self {
            Self::GitHub(_) => "site:github",
            Self::DocsRs { crate_name: _ } => "site:docs-rs",
            Self::CratesIo {
                crate_name: _,
                version: _,
            } => "site:crates-io",
            Self::Npm {
                package: _,
                version: _,
            } => "site:npm",
            Self::PyPi {
                package: _,
                version: _,
            } => "site:pypi",
            Self::PkgGoDev {
                module_path: _,
                version: _,
            } => "site:pkg-go-dev",
            Self::StackOverflow {
                site_param: _,
                question_id: _,
            } => "site:stackoverflow",
            Self::HackerNews { item_id: _ } => "site:hackernews",
            Self::Wikipedia { lang: _, title: _ } => "site:wikipedia",
            Self::Arxiv { id: _ } => "site:arxiv",
            Self::Rfc { number: _ } => "site:rfc",
        }
    }
}

/// Pure URL classifier matching any of the ten supported sites. Returns
/// `None` for any URL that should proceed straight to generic fetch steps.
#[must_use]
pub fn match_site(url: &Url) -> Option<SiteMatch> {
    let host = url.host_str()?.to_ascii_lowercase();
    let segments: Vec<&str> = url.path_segments()?.filter(|seg| !seg.is_empty()).collect();
    if let Some(target) = github::match_github(&host, &segments) {
        return Some(SiteMatch::GitHub(target));
    }
    if let Some(matched) = packages::match_package_site(&host, &segments) {
        return Some(matched);
    }
    if let Some(item_id) = hackernews::match_hackernews(&host, &segments, url) {
        return Some(SiteMatch::HackerNews { item_id });
    }
    knowledge::match_knowledge_site(&host, &segments)
}

/// Executes Step 1 site API handling for `url` if [`match_site`] recognizes it.
/// Returns `None` when `url` does not match any site handler or when the
/// handler fails to produce usable content, allowing generic fetch steps 2 to 7
/// to run seamlessly.
pub async fn fetch_site(
    client: &Client,
    url: &Url,
    options: &FetchOptions,
    endpoints: &SiteEndpoints,
) -> Option<FetchResult> {
    let deadline = Instant::now() + options.timeout;
    fetch_site_with_deadline(client, url, options, endpoints, deadline).await
}

pub(crate) async fn fetch_site_with_deadline(
    client: &Client,
    url: &Url,
    options: &FetchOptions,
    endpoints: &SiteEndpoints,
    deadline: Instant,
) -> Option<FetchResult> {
    let matched = match_site(url)?;
    let ctx = SiteContext {
        client,
        requested: url,
        options,
        endpoints,
        deadline,
    };
    let result = match &matched {
        SiteMatch::GitHub(target) => github::fetch_github(&ctx, target).await,
        SiteMatch::DocsRs { crate_name } => packages::fetch_docs_rs(&ctx, crate_name).await,
        SiteMatch::CratesIo {
            crate_name,
            version,
        } => packages::fetch_crates_io(&ctx, crate_name, version.as_deref()).await,
        SiteMatch::Npm { package, version } => {
            packages::fetch_npm(&ctx, package, version.as_deref()).await
        }
        SiteMatch::PyPi { package, version } => {
            packages::fetch_pypi(&ctx, package, version.as_deref()).await
        }
        SiteMatch::PkgGoDev {
            module_path,
            version,
        } => packages::fetch_pkg_go_dev(&ctx, module_path, version.as_deref()).await,
        SiteMatch::StackOverflow {
            site_param,
            question_id,
        } => knowledge::fetch_stackoverflow(&ctx, site_param, *question_id).await,
        SiteMatch::HackerNews { item_id } => hackernews::fetch_hackernews(&ctx, *item_id).await,
        SiteMatch::Wikipedia { lang, title } => knowledge::fetch_wikipedia(&ctx, lang, title).await,
        SiteMatch::Arxiv { id } => knowledge::fetch_arxiv(&ctx, id).await,
        SiteMatch::Rfc { number } => knowledge::fetch_rfc(&ctx, *number).await,
    }?;
    has_minimum_length(&result.body).then_some(result)
}

pub(super) struct SiteOutput<'a> {
    pub final_url: Url,
    pub mime: &'a str,
    pub method: &'a str,
    pub body: String,
    pub truncated: bool,
}

pub(super) struct SiteContext<'a> {
    pub client: &'a Client,
    pub requested: &'a Url,
    pub options: &'a FetchOptions,
    pub endpoints: &'a SiteEndpoints,
    pub deadline: Instant,
}

impl SiteContext<'_> {
    pub(super) async fn fetch_text(&self, target: &Url, accept: &str) -> Option<HttpPayload> {
        let req_opts = HttpRequestOptions {
            accept,
            deadline: self.deadline,
            ttfb_timeout: self.options.ttfb_timeout,
            max_body_bytes: self.options.max_body_bytes,
            retry_429_max_wait: Duration::ZERO,
            conditional: None,
        };
        match get_text_with(self.client, target, &req_opts).await.ok()? {
            HttpOutcome::Payload(payload) => Some(payload),
            HttpOutcome::NotModified {
                final_url: _,
                validators: _,
            } => None,
        }
    }

    pub(super) fn build_result(&self, output: SiteOutput<'_>) -> FetchResult {
        let mut res = FetchResult::new_site(
            self.requested.to_string(),
            output.final_url.to_string(),
            output.mime.to_owned(),
            output.method.to_owned(),
            output.body,
        );
        res.truncated = output.truncated;
        res
    }

    pub(super) fn build_payload_result(&self, payload: HttpPayload, method: &str) -> FetchResult {
        let mut res = FetchResult::new_site(
            self.requested.to_string(),
            payload.final_url.to_string(),
            payload.mime,
            method.to_owned(),
            payload.body,
        );
        res.truncated = payload.truncated;
        res
    }
}

pub(super) fn is_safe_segment(seg: &str) -> bool {
    !seg.is_empty() && seg != "." && seg != ".." && !seg.contains(['/', '\\', '?', '#', '\0'])
}

pub(super) fn join_base(base: &str, suffix: &str) -> Option<Url> {
    let trimmed = base.trim_end_matches('/');
    Url::parse(&format!("{trimmed}{suffix}")).ok()
}

pub(super) fn push_homepage(meta: &mut Vec<String>, homepage: Option<&str>) {
    if let Some(home) = homepage.filter(|s| !s.trim().is_empty()) {
        meta.push(format!("- Homepage: {home}"));
    }
}

pub(super) fn push_paragraph(out: &mut String, text: &str) {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return;
    }
    if !out.is_empty() {
        out.extend(['\n', '\n']);
    }
    out.push_str(trimmed);
}

pub(super) fn html_fragment_to_markdown(fragment: &str, base_url: &Url) -> String {
    let wrapped = format!("<!doctype html><html><body><article>{fragment}</article></body></html>");
    let doc = yolo_process(
        &wrapped,
        &YoloOptions {
            base_url: Some(base_url.clone()),
            only_main_content: false,
            detect_barrier: false,
            ..YoloOptions::default()
        },
    );
    doc.markdown.trim().to_owned()
}
