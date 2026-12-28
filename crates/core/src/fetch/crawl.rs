//! Strictly bounded breadth-first site crawler (`lookup crawl` and
//! `lookup fetch --subpages`, `LKP-014`).
//!
//! Enforces `max_pages` (capped at 100), `max_depth` (capped at 5),
//! `concurrency` (capped at 32), total fetch attempt budgets,
//! `child_prefix_only`, `ignore_query_params`, and SSRF [`HostPolicy`] checks
//! on every discovered link while reusing the free-first fetch pipeline and
//! `unixd-cache`.

use std::collections::{HashSet, VecDeque};
use std::error::Error;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use bok::With;
use serde::de::{Deserializer, Error as DeError};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tokio::sync::{Semaphore, mpsc};
use tokio::task::JoinSet;
use url::Url;

use super::map::{SubdomainScope, extract_markdown_links, host_matches};
use crate::cache::{CachePolicy, CallTelemetry, PaidMode};
use crate::client::{FetchCallOptions, LookupClient};
use crate::config::{CrawlConfig, PaidFetchProvider};
use crate::fetch::{FetchResult, normalize_url};
use crate::ssrf::{HostPolicy, check_public_url, check_url_syntax};

/// Hard ceiling on total crawl fetch attempts across every entry point (CLI,
/// SDK, and MCP).
pub const MAX_CRAWL_PAGES: usize = 100;

/// Hard ceiling on BFS crawl depth across every entry point.
pub const MAX_CRAWL_DEPTH: usize = 5;

/// Hard ceiling on concurrent crawl fetches.
pub const MAX_CRAWL_CONCURRENCY: usize = 32;

/// Options controlling one bounded `lookup crawl` (or `fetch --subpages`) run.
#[derive(Clone, Debug, With)]
pub struct CrawlOptions {
    /// Crawl page, depth, concurrency, prefix, and query deduplication bounds.
    pub bounds: CrawlConfig,
    /// Allow subdomains of the seed host (default `false`).
    pub include_subdomains: bool,
    /// Optional explicit paid fetch provider override forwarded to each fetch.
    pub provider: Option<PaidFetchProvider>,
    /// Optional per-page timeout override (defaults to `[http].timeout`).
    pub timeout: Option<Duration>,
    /// Paid step policy (`Allowed` or `Disabled`).
    pub paid: PaidMode,
    /// Cache policy (`Normal`, `Refresh`, or `Bypass`).
    pub cache_policy: CachePolicy,
}

impl Default for CrawlOptions {
    fn default() -> Self {
        Self::from_config(&CrawlConfig::default())
    }
}

impl CrawlOptions {
    /// Builds [`CrawlOptions`] initialized from `[crawl]` configuration bounds.
    #[must_use]
    pub const fn from_config(cfg: &CrawlConfig) -> Self {
        Self {
            bounds: *cfg,
            include_subdomains: false,
            provider: None,
            timeout: None,
            paid: PaidMode::Allowed,
            cache_policy: CachePolicy::Normal,
        }
    }
}

/// One page fetched during a bounded crawl.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct CrawledPage {
    /// BFS depth from seed (`0` for the seed URL).
    pub depth: usize,
    /// Fetched page payload.
    #[serde(flatten)]
    pub page: FetchResult,
}

impl<'de> Deserialize<'de> for CrawledPage {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let mut map = Map::<String, Value>::deserialize(deserializer)?;
        let depth_val = map
            .remove("depth")
            .ok_or_else(|| DeError::missing_field("depth"))?;
        let depth: usize = serde_json::from_value(depth_val).map_err(DeError::custom)?;
        let page: FetchResult =
            serde_json::from_value(Value::Object(map)).map_err(DeError::custom)?;
        Ok(Self { depth, page })
    }
}

impl CrawledPage {
    /// Builds a crawled page entry from a completed [`FetchResult`], stripping
    /// conditional validators and per-page telemetry that belong to single
    /// fetches.
    #[must_use]
    pub fn from_fetch(depth: usize, mut page: FetchResult) -> Self {
        page.etag = None;
        page.last_modified = None;
        page.telemetry = None;
        page.highlights = None;
        page.decisions.clear();
        Self { depth, page }
    }
}

/// Result of one bounded `lookup crawl` run.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct CrawlResult {
    /// Normalized seed URL.
    pub seed_url: String,
    /// Pages fetched within the configured bounds, ordered by `(depth, url)`.
    pub pages: Vec<CrawledPage>,
    /// Count of candidate URLs failed or skipped due to errors.
    pub failed_pages: usize,
    /// Diagnostic notes covering budget cutoffs or failed pages.
    pub notes: Vec<String>,
    /// Per-call cache, latency, and real upstream cost telemetry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub telemetry: Option<CallTelemetry>,
}

/// Incremental progress update emitted after each crawl wave completes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CrawlProgress {
    /// Total fetch attempts completed so far (fetched plus failed).
    pub completed: usize,
    /// Configured `max_pages` ceiling for this crawl.
    pub total: usize,
    /// Number of usable pages fetched so far.
    pub fetched_pages: usize,
    /// Number of failed or skipped pages so far.
    pub failed_pages: usize,
    /// Most recently fetched URL in the completed wave, when available.
    pub last_url: Option<String>,
}

/// Failure starting a bounded crawl.
#[derive(Debug)]
pub enum CrawlError {
    /// Seed URL was invalid or blocked by SSRF host policy.
    InvalidUrl(String),
    /// Crawl failed on the seed page with no usable output.
    Failed(String),
}

impl fmt::Display for CrawlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidUrl(msg) => write!(f, "invalid URL: {msg}"),
            Self::Failed(msg) => f.write_str(msg),
        }
    }
}

impl Error for CrawlError {}

#[derive(Clone, Copy)]
enum QueryPolicy {
    Keep,
    Strip,
}

struct CrawlScope<'a> {
    seed_host: &'a str,
    seed_prefix: &'a str,
    host_policy: HostPolicy,
    subdomain_scope: SubdomainScope,
    query_policy: QueryPolicy,
    child_prefix_only: bool,
}

struct CrawlState {
    visited: HashSet<String>,
    frontier: VecDeque<(Url, usize)>,
    attempts: usize,
    result: CrawlResult,
}

/// Executes a strictly bounded BFS crawl starting from `raw_url` through
/// `client`, reusing `client`'s free-first fetch pipeline, tiered cache, and
/// SSRF [`HostPolicy`].
///
/// # Errors
///
/// Returns [`CrawlError`] when the seed URL is invalid or blocked by SSRF
/// policy, or when zero pages (including the seed) could be fetched.
pub async fn crawl_site(
    client: &LookupClient,
    raw_url: &str,
    options: &CrawlOptions,
) -> Result<CrawlResult, CrawlError> {
    crawl_site_with_progress(client, raw_url, options, None).await
}

/// Executes a strictly bounded BFS crawl starting from `raw_url`, optionally
/// sending a [`CrawlProgress`] snapshot after each completed batch.
///
/// # Errors
///
/// Returns [`CrawlError`] when the seed URL is invalid or blocked by SSRF
/// policy, or when zero pages (including the seed) could be fetched.
pub async fn crawl_site_with_progress(
    client: &LookupClient,
    raw_url: &str,
    options: &CrawlOptions,
    progress: Option<&mpsc::Sender<CrawlProgress>>,
) -> Result<CrawlResult, CrawlError> {
    let seed = normalize_url(raw_url).map_err(|err| CrawlError::InvalidUrl(err.to_string()))?;
    let host_policy = HostPolicy::from_http(&client.config().http);
    check_public_url(&seed, host_policy)
        .await
        .map_err(|err| CrawlError::InvalidUrl(err.to_string()))?;

    let max_pages = options.bounds.max_pages.clamp(1, MAX_CRAWL_PAGES);
    let max_depth = options.bounds.max_depth.min(MAX_CRAWL_DEPTH);
    let concurrency = options.bounds.concurrency.clamp(1, MAX_CRAWL_CONCURRENCY);
    let seed_host = seed.host_str().unwrap_or_default().to_ascii_lowercase();
    let seed_prefix = child_path_prefix(seed.path());
    let scope = CrawlScope {
        seed_host: &seed_host,
        seed_prefix: &seed_prefix,
        host_policy,
        subdomain_scope: if options.include_subdomains {
            SubdomainScope::IncludeSubdomains
        } else {
            SubdomainScope::ExactHost
        },
        query_policy: if options.bounds.ignore_query_params {
            QueryPolicy::Strip
        } else {
            QueryPolicy::Keep
        },
        child_prefix_only: options.bounds.child_prefix_only,
    };

    let mut state = CrawlState {
        visited: HashSet::new(),
        frontier: VecDeque::new(),
        attempts: 0,
        result: CrawlResult {
            seed_url: seed.to_string(),
            pages: Vec::new(),
            failed_pages: 0,
            notes: Vec::new(),
            telemetry: None,
        },
    };
    state
        .visited
        .insert(canonical_dedup_key(&seed, scope.query_policy));
    state.frontier.push_back((seed, 0));
    let semaphore = Arc::new(Semaphore::new(concurrency));

    while !state.frontier.is_empty() && state.attempts < max_pages {
        let remaining_budget = max_pages.saturating_sub(state.attempts);
        let batch_size = state.frontier.len().min(remaining_budget).min(concurrency);
        state.attempts += batch_size;
        run_crawl_batch(
            client, options, &scope, max_depth, batch_size, &semaphore, &mut state,
        )
        .await;
        if let Some(tx) = progress {
            let _ = tx.try_send(CrawlProgress {
                completed: state.attempts,
                total: max_pages,
                fetched_pages: state.result.pages.len(),
                failed_pages: state.result.failed_pages,
                last_url: state
                    .result
                    .pages
                    .last()
                    .map(|page| page.page.final_url.clone()),
            });
        }
    }

    if state.result.pages.is_empty() {
        let detail = state
            .result
            .notes
            .first()
            .cloned()
            .unwrap_or_else(|| "crawl fetched no usable pages".to_owned());
        return Err(CrawlError::Failed(detail));
    }

    Ok(state.result)
}

async fn run_crawl_batch(
    client: &LookupClient,
    options: &CrawlOptions,
    scope: &CrawlScope<'_>,
    max_depth: usize,
    batch_size: usize,
    semaphore: &Arc<Semaphore>,
    state: &mut CrawlState,
) {
    let mut set = JoinSet::new();
    for _ in 0..batch_size {
        let Some((url, depth)) = state.frontier.pop_front() else {
            break;
        };
        let sem = Arc::clone(semaphore);
        let sdk = client.clone();
        let call_opts = FetchCallOptions::default()
            .maybe_timeout(options.timeout)
            .maybe_provider(options.provider)
            .with_paid(options.paid)
            .with_cache_policy(options.cache_policy);
        set.spawn(async move {
            let Ok(_permit) = sem.acquire_owned().await else {
                return (url, depth, Err("crawl worker cancelled".to_owned()));
            };
            let outcome = sdk
                .fetch(url.as_str(), call_opts)
                .await
                .map_err(|err| err.to_string());
            (url, depth, outcome)
        });
    }

    let mut batch_pages = Vec::new();
    while let Some(joined) = set.join_next().await {
        let Ok((url, depth, outcome)) = joined else {
            state.result.failed_pages += 1;
            continue;
        };
        match outcome {
            Ok(result) => {
                let final_parsed = Url::parse(&result.final_url).unwrap_or(url);
                if depth < max_depth {
                    enqueue_discovered_links(
                        &result.body,
                        &final_parsed,
                        depth + 1,
                        scope,
                        &mut state.visited,
                        &mut state.frontier,
                    );
                }
                batch_pages.push(CrawledPage::from_fetch(depth, result));
            }
            Err(err) => {
                state.result.failed_pages += 1;
                state.result.notes.push(format!("failed {url}: {err}"));
            }
        }
    }

    batch_pages.sort_by(|a, b| {
        a.depth
            .cmp(&b.depth)
            .then_with(|| a.page.url.cmp(&b.page.url))
    });
    state.result.pages.extend(batch_pages);
}

fn enqueue_discovered_links(
    body: &str,
    base_url: &Url,
    next_depth: usize,
    scope: &CrawlScope<'_>,
    visited: &mut HashSet<String>,
    frontier: &mut VecDeque<(Url, usize)>,
) {
    for (raw_link, _title) in extract_markdown_links(body, base_url) {
        let Ok(mut cand) = Url::parse(&raw_link) else {
            continue;
        };
        cand.set_fragment(None);
        if matches!(scope.query_policy, QueryPolicy::Strip) {
            cand.set_query(None);
        }
        if check_url_syntax(&cand, scope.host_policy).is_err() {
            continue;
        }
        if !host_matches(
            cand.host_str().unwrap_or_default(),
            scope.seed_host,
            scope.subdomain_scope,
        ) {
            continue;
        }
        if scope.child_prefix_only && !path_within_prefix(cand.path(), scope.seed_prefix) {
            continue;
        }
        let key = canonical_dedup_key(&cand, scope.query_policy);
        if visited.insert(key) {
            frontier.push_back((cand, next_depth));
        }
    }
}

fn canonical_dedup_key(url: &Url, policy: QueryPolicy) -> String {
    let mut cloned = url.clone();
    cloned.set_fragment(None);
    if matches!(policy, QueryPolicy::Strip) {
        cloned.set_query(None);
    }
    cloned.to_string()
}

fn child_path_prefix(seed_path: &str) -> String {
    if seed_path.is_empty() || seed_path == "/" {
        return "/".to_owned();
    }
    if seed_path.ends_with('/') {
        return seed_path.to_owned();
    }
    let last_seg = seed_path.rsplit('/').next().unwrap_or("");
    if last_seg.contains('.') {
        return match seed_path.rsplit_once('/') {
            Some(("", _)) | None => "/".to_owned(),
            Some((dir, _)) => format!("{dir}/"),
        };
    }
    format!("{seed_path}/")
}

fn path_within_prefix(path: &str, prefix: &str) -> bool {
    if prefix == "/" {
        return true;
    }
    path == prefix.trim_end_matches('/') || path.starts_with(prefix)
}
