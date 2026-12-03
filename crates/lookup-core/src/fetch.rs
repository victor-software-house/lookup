//! Free fetch pipeline (steps 0 through 7 of `docs/design/lookup.md`).

use std::collections::HashSet;
use std::error::Error;
use std::time::{Duration, Instant};
use std::{fmt, mem};

use dom_smoothie::Readability;
use dom_smoothie::dom_query::Document as HtmlDocument;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use tokio::task::JoinSet;
use url::Url;

use crate::config::HttpConfig;
use crate::http::{
    DEFAULT_TIMEOUT, FETCH_ACCEPT_HEADER, HttpError, HttpPayload, MAX_BODY_BYTES, MediaKind,
    build_fetch_client_with, get_text,
};
use crate::quality::{has_minimum_length, passes_quality_gate};
use crate::ssrf::{HostPolicy, check_public_url};

/// Per-probe timeout ceiling for concurrent `llms.txt` / `llms.md` discovery.
const LLMS_PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// Maximum parent directories walked upward for `llms.txt` / `llms.md`.
const MAX_LLMS_PARENT_DIRS: usize = 3;

/// Options controlling one `lookup fetch` run.
#[derive(Clone, Debug)]
pub struct FetchOptions {
    /// Total deadline covering the fetch pipeline.
    pub timeout: Duration,
    /// Maximum body bytes read per HTTP response.
    pub max_body_bytes: usize,
    /// Host IP policy (`PublicOnly` by default).
    pub host_policy: HostPolicy,
}

impl Default for FetchOptions {
    fn default() -> Self {
        Self {
            timeout: DEFAULT_TIMEOUT,
            max_body_bytes: MAX_BODY_BYTES,
            host_policy: HostPolicy::PublicOnly,
        }
    }
}

/// Structured result of `lookup fetch`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FetchResult {
    /// Normalized URL originally requested.
    pub url: String,
    /// Final URL after redirects (or probe URL that served the body).
    pub final_url: String,
    /// Content type of the winning response.
    pub content_type: String,
    /// Fetch step that produced [`Self::body`].
    pub method: String,
    /// Markdown or text content body.
    pub body: String,
    /// Whether the response body hit the byte cap and was truncated.
    pub truncated: bool,
    /// Diagnostic notes (fallback notices, skipped providers).
    pub notes: Vec<String>,
}

/// Why a free fetch failed.
#[derive(Debug)]
pub enum FetchError {
    /// The input string could not be normalized into an `http`/`https` URL.
    InvalidUrl(String),
    /// The HTTP client failed to initialize.
    ClientInit(reqwest::Error),
    /// The initial GET failed.
    Http(HttpError),
    /// Every free step failed and no partial output exceeded 100 characters.
    NoUsableContent,
    /// Paid fallback steps were skipped or failed.
    PaidFailed(String),
}

impl fmt::Display for FetchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidUrl(input) => write!(f, "invalid URL: {input}"),
            Self::ClientInit(error) => write!(f, "failed to initialize HTTP client: {error}"),
            Self::Http(error) => write!(f, "{error}"),
            Self::NoUsableContent => {
                f.write_str("no free fetch step produced usable content over 100 characters")
            }
            Self::PaidFailed(reason) => f.write_str(reason),
        }
    }
}

impl Error for FetchError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::ClientInit(error) => Some(error),
            Self::Http(error) => Some(error),
            Self::InvalidUrl(_) | Self::NoUsableContent | Self::PaidFailed(_) => None,
        }
    }
}

/// Step 0: normalizes a user-supplied URL by repairing single-slash `http:/` /
/// `https:/` prefixes and adding `https://` when no scheme is present.
///
/// # Errors
///
/// Returns [`FetchError::InvalidUrl`] if the normalized URL is not a valid
/// `http` or `https` URL with a host.
pub fn normalize_url(raw: &str) -> Result<Url, FetchError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(FetchError::InvalidUrl(raw.to_owned()));
    }
    let repaired = repair_scheme(trimmed);
    let parsed = Url::parse(&repaired).map_err(|_err| FetchError::InvalidUrl(raw.to_owned()))?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return Err(FetchError::InvalidUrl(raw.to_owned()));
    }
    Ok(parsed)
}

fn repair_scheme(input: &str) -> String {
    let lower = input.to_ascii_lowercase();
    if lower.starts_with("https://") || lower.starts_with("http://") {
        return input.to_owned();
    }
    if lower.starts_with("https:/") {
        return format!("https://{}", &input["https:/".len()..]);
    }
    if lower.starts_with("http:/") {
        return format!("http://{}", &input["http:/".len()..]);
    }
    if input.contains("://") {
        return input.to_owned();
    }
    format!("https://{input}")
}

/// Executes steps 0 through 7 of the free fetch pipeline.
///
/// # Errors
///
/// Returns [`FetchError`] when URL normalization fails, the primary HTTP GET
/// fails (including unsupported binary content types), or no step produces
/// usable text.
pub async fn fetch_free(raw_url: &str, options: &FetchOptions) -> Result<FetchResult, FetchError> {
    let http = HttpConfig {
        allow_private_hosts: options.host_policy == HostPolicy::AllowPrivate,
        ..HttpConfig::default()
    };
    let client = build_fetch_client_with(&http).map_err(FetchError::ClientInit)?;
    fetch_free_with_client(&client, raw_url, options).await
}

/// Executes steps 0 through 7 using a caller-supplied [`Client`].
///
/// # Errors
///
/// Returns [`FetchError`] on invalid URL, primary HTTP error, or empty result.
pub async fn fetch_free_with_client(
    client: &Client,
    raw_url: &str,
    options: &FetchOptions,
) -> Result<FetchResult, FetchError> {
    let url = normalize_url(raw_url)?;
    check_public_url(&url, options.host_policy)
        .await
        .map_err(|err| FetchError::InvalidUrl(err.to_string()))?;
    let deadline = Instant::now() + options.timeout;

    // Step 2: one GET with markdown-preferring Accept header.
    let primary = get_text(
        client,
        &url,
        FETCH_ACCEPT_HEADER,
        deadline,
        options.max_body_bytes,
    )
    .await
    .map_err(FetchError::Http)?;

    // Step 3: direct markdown, plain text, or other non-HTML text.
    match primary.media_kind {
        MediaKind::Markdown => {
            return Ok(result_from_payload(
                &url,
                primary,
                "direct-markdown",
                vec![],
            ));
        }
        MediaKind::PlainText | MediaKind::OtherText => {
            return Ok(result_from_payload(&url, primary, "direct-text", vec![]));
        }
        MediaKind::Binary => {
            return Err(FetchError::Http(HttpError::UnsupportedContentType {
                content_type: primary.content_type,
            }));
        }
        MediaKind::Html => {}
    }

    let ctx = ProbeContext {
        client,
        requested: &url,
        deadline,
        max_body_bytes: options.max_body_bytes,
    };
    let mut fallback: Option<FetchResult> = None;

    // Step 4: <link rel="alternate"> markdown link in <head>.
    for alt_url in find_alternate_markdown_links(&primary.body, &primary.final_url) {
        if let Some(hit) = probe_markdown_url(&ctx, &alt_url, "alternate-link", &mut fallback).await
        {
            return Ok(hit);
        }
    }

    // Step 5: `.md` probe (/a/ -> /a/index.html.md, /a.html -> /a.html.md).
    if let Some(md_url) = derive_md_probe_url(&primary.final_url)
        && let Some(hit) = probe_markdown_url(&ctx, &md_url, "md-probe", &mut fallback).await
    {
        return Ok(hit);
    }

    // Step 6: dom_smoothie main-content extraction + htmd Markdown conversion.
    if let Some(hit) = extract_readability(&url, &primary, &mut fallback) {
        return Ok(hit);
    }

    // Step 7: concurrent deepest-first llms.txt / llms.md probe.
    if let Some(hit) = probe_llms_txt(&ctx, &primary.final_url, &mut fallback).await {
        return Ok(hit);
    }

    // Fallback: return first output longer than 100 chars with a note.
    if let Some(mut best) = fallback {
        best.notes
            .push("no step passed the quality gate; returned best partial output".to_owned());
        return Ok(best);
    }

    Err(FetchError::NoUsableContent)
}

struct ProbeContext<'a> {
    client: &'a Client,
    requested: &'a Url,
    deadline: Instant,
    max_body_bytes: usize,
}

fn extract_readability(
    requested: &Url,
    primary: &HttpPayload,
    fallback: &mut Option<FetchResult>,
) -> Option<FetchResult> {
    let markdown = extract_html_markdown(&primary.body, &primary.final_url)?;
    let candidate = FetchResult {
        url: requested.to_string(),
        final_url: primary.final_url.to_string(),
        content_type: primary.content_type.clone(),
        method: "readability".to_owned(),
        body: markdown,
        truncated: primary.truncated,
        notes: Vec::new(),
    };
    if passes_quality_gate(&candidate.body) {
        Some(candidate)
    } else {
        record_fallback(fallback, candidate);
        None
    }
}

fn result_from_payload(
    requested: &Url,
    payload: HttpPayload,
    method: &str,
    notes: Vec<String>,
) -> FetchResult {
    FetchResult {
        url: requested.to_string(),
        final_url: payload.final_url.to_string(),
        content_type: payload.content_type,
        method: method.to_owned(),
        body: payload.body,
        truncated: payload.truncated,
        notes,
    }
}

fn record_fallback(slot: &mut Option<FetchResult>, candidate: FetchResult) {
    if slot.is_none() && has_minimum_length(&candidate.body) {
        *slot = Some(candidate);
    }
}

/// Extracts candidate Markdown URLs from `<head> <link rel="alternate">` tags
/// whose `type` mentions `markdown` or whose `href` path ends in `.md`.
#[must_use]
pub fn find_alternate_markdown_links(html: &str, base_url: &Url) -> Vec<Url> {
    let document = HtmlDocument::from(html);
    let mut links = Vec::new();
    let mut seen = HashSet::new();
    for node in &document.select("head link[rel]") {
        let Some(rel) = node.attr("rel") else {
            continue;
        };
        let is_alternate = rel
            .split_ascii_whitespace()
            .any(|token| token.eq_ignore_ascii_case("alternate"));
        if !is_alternate {
            continue;
        }
        let Some(href) = node.attr("href") else {
            continue;
        };
        let type_matches = node
            .attr("type")
            .is_some_and(|mime| mime.to_ascii_lowercase().contains("markdown"));
        let Ok(resolved) = base_url.join(href.trim()) else {
            continue;
        };
        let href_matches = resolved.path().to_ascii_lowercase().ends_with(".md");
        if (type_matches || href_matches)
            && matches!(resolved.scheme(), "http" | "https")
            && resolved.origin() == base_url.origin()
            && seen.insert(resolved.clone())
        {
            links.push(resolved);
        }
    }
    links
}

/// Derives the `.md` mirror URL for step 5: `/a/` becomes `/a/index.html.md`,
/// and `/a.html` becomes `/a.html.md`.
#[must_use]
pub fn derive_md_probe_url(final_url: &Url) -> Option<Url> {
    let path = final_url.path();
    if path.to_ascii_lowercase().ends_with(".md") {
        return None;
    }
    let next_path = if path.ends_with('/') {
        format!("{path}index.html.md")
    } else {
        format!("{path}.md")
    };
    let mut candidate = final_url.clone();
    candidate.set_path(&next_path);
    candidate.set_query(None);
    candidate.set_fragment(None);
    Some(candidate)
}

/// Builds the ordered `llms.txt` / `llms.md` candidate URLs (at most 9,
/// deepest parent directory first, then root set).
#[must_use]
pub fn derive_llms_probe_urls(final_url: &Url) -> Vec<Url> {
    let mut urls = Vec::new();
    let mut seen = HashSet::new();

    let mut dirs = parent_directories(final_url.path());
    dirs.truncate(MAX_LLMS_PARENT_DIRS);
    for dir in dirs {
        for file in ["llms.txt", "llms.md"] {
            let candidate = url_with_path(final_url, &format!("{dir}{file}"));
            if seen.insert(candidate.clone()) {
                urls.push(candidate);
            }
        }
    }

    for root_path in ["/.well-known/llms.txt", "/llms.txt", "/llms.md"] {
        let candidate = url_with_path(final_url, root_path);
        if seen.insert(candidate.clone()) {
            urls.push(candidate);
        }
    }
    urls
}

fn parent_directories(path: &str) -> Vec<String> {
    let trimmed = path.trim_start_matches('/');
    if trimmed.is_empty() {
        return Vec::new();
    }
    let segments: Vec<&str> = trimmed
        .split('/')
        .filter(|segment| !segment.is_empty())
        .collect();
    if segments.is_empty() {
        return Vec::new();
    }
    let dir_depth = if path.ends_with('/') {
        segments.len()
    } else {
        segments.len().saturating_sub(1)
    };
    let mut dirs = Vec::new();
    for depth in (1..=dir_depth).rev() {
        dirs.push(format!("/{}/", segments[..depth].join("/")));
    }
    dirs
}

fn url_with_path(base: &Url, path: &str) -> Url {
    let mut next = base.clone();
    next.set_path(path);
    next.set_query(None);
    next.set_fragment(None);
    next
}

async fn probe_markdown_url(
    ctx: &ProbeContext<'_>,
    candidate_url: &Url,
    method: &str,
    fallback: &mut Option<FetchResult>,
) -> Option<FetchResult> {
    let payload = get_text(
        ctx.client,
        candidate_url,
        "text/markdown, text/plain;q=0.9",
        ctx.deadline,
        ctx.max_body_bytes,
    )
    .await
    .ok()?;
    if !matches!(
        payload.media_kind,
        MediaKind::Markdown | MediaKind::PlainText
    ) {
        return None;
    }
    let result = result_from_payload(ctx.requested, payload, method, Vec::new());
    if passes_quality_gate(&result.body) {
        Some(result)
    } else {
        record_fallback(fallback, result);
        None
    }
}

fn extract_html_markdown(html: &str, final_url: &Url) -> Option<String> {
    let mut reader = Readability::new(html, Some(final_url.as_str()), None).ok()?;
    let article = reader.parse().ok()?;
    let markdown = htmd::convert(article.content.as_ref()).ok()?;
    let trimmed = markdown.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(trimmed.to_owned())
}

enum ProbeSlot {
    Pending,
    Failed(Option<FetchResult>),
    Passed(FetchResult),
}

async fn probe_llms_txt(
    ctx: &ProbeContext<'_>,
    final_url: &Url,
    fallback: &mut Option<FetchResult>,
) -> Option<FetchResult> {
    let candidates = derive_llms_probe_urls(final_url);
    if candidates.is_empty() {
        return None;
    }
    let left = ctx.deadline.checked_duration_since(Instant::now())?;
    let probe_budget = left.min(LLMS_PROBE_TIMEOUT);
    if probe_budget.is_zero() {
        return None;
    }
    let probe_deadline = Instant::now() + probe_budget;

    let mut set = JoinSet::new();
    let mut slots: Vec<ProbeSlot> = (0..candidates.len()).map(|_| ProbeSlot::Pending).collect();

    for (index, candidate_url) in candidates.into_iter().enumerate() {
        let client = ctx.client.clone();
        let requested = ctx.requested.clone();
        let max_body_bytes = ctx.max_body_bytes;
        set.spawn(async move {
            let outcome = get_text(
                &client,
                &candidate_url,
                "text/markdown, text/plain;q=0.9",
                probe_deadline,
                max_body_bytes,
            )
            .await
            .ok()
            .filter(|payload| {
                matches!(
                    payload.media_kind,
                    MediaKind::Markdown | MediaKind::PlainText
                )
            })
            .map(|payload| result_from_payload(&requested, payload, "llms-txt", Vec::new()));
            (index, outcome)
        });
    }

    while let Some(joined) = set.join_next().await {
        let Ok((index, outcome)) = joined else {
            continue;
        };
        slots[index] = match outcome {
            Some(result) if passes_quality_gate(&result.body) => ProbeSlot::Passed(result),
            other => ProbeSlot::Failed(other),
        };
        if let Some(winner_index) = first_ready_winner(&slots) {
            set.abort_all();
            if let ProbeSlot::Passed(winner) =
                mem::replace(&mut slots[winner_index], ProbeSlot::Failed(None))
            {
                return Some(winner);
            }
        }
    }

    let mut winner = None;
    for slot in slots {
        match slot {
            ProbeSlot::Passed(result) if winner.is_none() => winner = Some(result),
            ProbeSlot::Failed(Some(candidate)) => record_fallback(fallback, candidate),
            ProbeSlot::Pending | ProbeSlot::Failed(None) | ProbeSlot::Passed(_) => {}
        }
    }
    winner
}

fn first_ready_winner(slots: &[ProbeSlot]) -> Option<usize> {
    for (index, slot) in slots.iter().enumerate() {
        match slot {
            ProbeSlot::Pending => return None,
            ProbeSlot::Failed(_) => {}
            ProbeSlot::Passed(_) => return Some(index),
        }
    }
    None
}
