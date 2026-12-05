//! Free-first bounded URL discovery (`lookup map`, `LKP-014`).
//!
//! Discovers candidate URLs on a seed host from:
//! 1. `llms.txt` / `llms-full.txt` (`/.well-known/llms.txt`, `/llms.txt`,
//!    `/llms-full.txt`).
//! 2. `sitemap.xml` (including nested `<sitemapindex>` documents up to depth 2
//!    and at most 8 child sitemaps).
//! 3. 1-hop HTML links extracted via `yolowhtml` on the seed page.
//! 4. Optional paid fallback via the generated Firecrawl `/v2/map` client when
//!    free discovery yields zero URLs and `FIRECRAWL_API_KEY` is configured.
//!
//! Every redirect hop and every discovered URL is re-checked against the active
//! SSRF [`HostPolicy`] before inclusion.

use std::collections::HashSet;
use std::time::{Duration, Instant};
use std::{error, fmt};

use lookup_firecrawl_api::{ApiKey as FirecrawlKey, Client as FirecrawlClient};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use url::Url;
use yolowhtml::{Options as YoloOptions, process as yolo_process};

use crate::cache::{CallTelemetry, PaidMode};
use crate::credentials::ProviderKey;
use crate::fetch::normalize_url;
use crate::http::{
    DEFAULT_TIMEOUT, DEFAULT_TTFB_TIMEOUT, HttpOutcome, HttpRequestOptions, MAX_BODY_BYTES,
    MediaKind, get_text_with,
};
use crate::paid_fetch::{LazyPaidKeys, PaidEndpoints, PaidKeys, build_paid_client, redact_secret};
use crate::ssrf::{HostPolicy, check_public_url, check_url_syntax};

/// Maximum nested child sitemaps expanded from a `<sitemapindex>`.
const MAX_CHILD_SITEMAPS: usize = 8;

/// Maximum `<sitemapindex>` nesting depth.
const MAX_SITEMAP_DEPTH: usize = 2;

/// Default maximum links returned by [`map_urls`].
pub const DEFAULT_MAP_LIMIT: usize = 100;

/// Options controlling one `lookup map` discovery run.
#[derive(Clone, Debug)]
pub struct MapOptions {
    /// Optional case-insensitive relevance filter / ranking query.
    pub search: Option<String>,
    /// Keep only URLs whose path contains or starts with one of these prefixes.
    pub include_paths: Vec<String>,
    /// Drop any URL whose path matches one of these prefixes.
    pub exclude_paths: Vec<String>,
    /// Include subdomains of the seed host (default `false`).
    pub include_subdomains: bool,
    /// Strip query parameters when deduplicating discovered URLs (default
    /// `true`).
    pub ignore_query_params: bool,
    /// Maximum URLs returned (default 100).
    pub limit: usize,
    /// Overall timeout budget covering all map discovery steps.
    pub timeout: Duration,
    /// Split first-byte timeout per HTTP request.
    pub ttfb_timeout: Duration,
    /// Maximum body bytes read per HTTP response.
    pub max_body_bytes: usize,
    /// SSRF host policy (`PublicOnly` by default).
    pub host_policy: HostPolicy,
    /// Whether Firecrawl `/v2/map` paid fallback is allowed.
    pub paid: PaidMode,
}

impl Default for MapOptions {
    fn default() -> Self {
        Self {
            search: None,
            include_paths: Vec::new(),
            exclude_paths: Vec::new(),
            include_subdomains: false,
            ignore_query_params: true,
            limit: DEFAULT_MAP_LIMIT,
            timeout: DEFAULT_TIMEOUT,
            ttfb_timeout: DEFAULT_TTFB_TIMEOUT,
            max_body_bytes: MAX_BODY_BYTES,
            host_policy: HostPolicy::PublicOnly,
            paid: PaidMode::Allowed,
        }
    }
}

/// One discovered URL returned by `lookup map`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MapLink {
    /// Normalized absolute HTTP(S) URL.
    pub url: String,
    /// Optional title or anchor text associated with this URL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Discovery source (`llms-txt`, `sitemap`, `html-links`, or
    /// `firecrawl-map`).
    pub source: String,
}

/// Result of one `lookup map` run.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MapResult {
    /// Normalized seed URL.
    pub url: String,
    /// Discovery method summary (`free-map` or `firecrawl-map`).
    pub method: String,
    /// Filtered, deduplicated, and bounded URLs.
    pub links: Vec<MapLink>,
    /// Diagnostic notes (fallback notices, skipped sources).
    pub notes: Vec<String>,
    /// Per-call cache, latency, and real upstream cost telemetry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub telemetry: Option<CallTelemetry>,
}

/// Failure during `lookup map`.
#[derive(Debug)]
pub enum MapError {
    /// Seed URL was invalid or blocked by SSRF host policy.
    InvalidUrl(String),
    /// HTTP client initialization failed.
    ClientInit(reqwest::Error),
    /// Discovery failed with no usable URLs.
    Failed(String),
}

impl fmt::Display for MapError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidUrl(msg) => write!(f, "invalid URL: {msg}"),
            Self::ClientInit(err) => write!(f, "failed to initialize HTTP client: {err}"),
            Self::Failed(msg) => f.write_str(msg),
        }
    }
}

impl error::Error for MapError {
    fn source(&self) -> Option<&(dyn error::Error + 'static)> {
        match self {
            Self::ClientInit(err) => Some(err),
            Self::InvalidUrl(_) | Self::Failed(_) => None,
        }
    }
}

/// Runs free-first bounded URL discovery (`llms.txt`, `sitemap.xml`, 1-hop
/// HTML links) with optional Firecrawl `/v2/map` paid fallback.
///
/// # Errors
///
/// Returns [`MapError`] if the seed URL is invalid or blocked by SSRF rules, or
/// if every enabled discovery source fails with zero URLs.
pub async fn map_urls(
    client: &Client,
    raw_url: &str,
    options: &MapOptions,
    keys: &PaidKeys,
    endpoints: &PaidEndpoints,
) -> Result<MapResult, MapError> {
    map_urls_lazy(
        client,
        raw_url,
        options,
        LazyPaidKeys::Explicit(keys),
        endpoints,
    )
    .await
}

pub(crate) async fn map_urls_lazy(
    client: &Client,
    raw_url: &str,
    options: &MapOptions,
    key_source: LazyPaidKeys<'_>,
    endpoints: &PaidEndpoints,
) -> Result<MapResult, MapError> {
    let seed = normalize_url(raw_url).map_err(|err| MapError::InvalidUrl(err.to_string()))?;
    check_public_url(&seed, options.host_policy)
        .await
        .map_err(|err| MapError::InvalidUrl(err.to_string()))?;

    let deadline = Instant::now() + options.timeout;
    let ctx = MapContext {
        client,
        seed: &seed,
        options,
        deadline,
    };

    let mut collector = LinkCollector::new(&seed, options);
    let mut notes = Vec::new();

    collect_llms_links(&ctx, &mut collector).await;
    collect_sitemap_links(&ctx, &mut collector).await;
    if collector.links.len() < options.limit.max(1) {
        collect_seed_html_links(&ctx, &mut collector).await;
    }

    let mut links = collector.finish(options);
    if !links.is_empty() {
        return Ok(MapResult {
            url: seed.to_string(),
            method: "free-map".to_owned(),
            links,
            notes,
            telemetry: None,
        });
    }

    if options.paid == PaidMode::Allowed {
        let resolved_key = match key_source {
            LazyPaidKeys::Explicit(keys) => keys.firecrawl.clone(),
            LazyPaidKeys::Broker(broker) => broker.resolve_key(ProviderKey::Firecrawl).await,
        };
        if let Some(api_key) = resolved_key.as_deref().filter(|k| !k.is_empty()) {
            match map_via_firecrawl(&seed, options, api_key, &endpoints.firecrawl).await {
                Ok(raw_links) => {
                    let mut paid_collector = LinkCollector::new(&seed, options);
                    for (raw, title) in raw_links {
                        paid_collector.push_raw(&raw, title, "firecrawl-map");
                    }
                    links = paid_collector.finish(options);
                    if !links.is_empty() {
                        notes.push(
                            "free map sources returned no URLs; used firecrawl-map".to_owned(),
                        );
                        return Ok(MapResult {
                            url: seed.to_string(),
                            method: "firecrawl-map".to_owned(),
                            links,
                            notes,
                            telemetry: None,
                        });
                    }
                }
                Err(err) => {
                    notes.push(format!("firecrawl-map failed: {err}"));
                }
            }
        }
    }

    Ok(MapResult {
        url: seed.to_string(),
        method: "free-map".to_owned(),
        links: Vec::new(),
        notes,
        telemetry: None,
    })
}

struct MapContext<'a> {
    client: &'a Client,
    seed: &'a Url,
    options: &'a MapOptions,
    deadline: Instant,
}

impl MapContext<'_> {
    async fn fetch_optional(&self, url: &Url, accept: &str) -> Option<(Url, MediaKind, String)> {
        check_url_syntax(url, self.options.host_policy).ok()?;
        let req_opts = HttpRequestOptions {
            accept,
            deadline: self.deadline,
            ttfb_timeout: self.options.ttfb_timeout,
            max_body_bytes: self.options.max_body_bytes,
            retry_429_max_wait: Duration::ZERO,
            conditional: None,
        };
        match get_text_with(self.client, url, &req_opts).await.ok()? {
            HttpOutcome::Payload(payload) => {
                Some((payload.final_url, payload.media_kind, payload.body))
            }
            HttpOutcome::NotModified {
                final_url: _,
                validators: _,
            } => None,
        }
    }
}

struct LinkCollector {
    seed_host: String,
    include_subdomains: bool,
    ignore_query_params: bool,
    include_paths: Vec<String>,
    exclude_paths: Vec<String>,
    host_policy: HostPolicy,
    seen: HashSet<String>,
    links: Vec<MapLink>,
}

impl LinkCollector {
    fn new(seed: &Url, options: &MapOptions) -> Self {
        Self {
            seed_host: seed.host_str().unwrap_or_default().to_ascii_lowercase(),
            include_subdomains: options.include_subdomains,
            ignore_query_params: options.ignore_query_params,
            include_paths: options.include_paths.clone(),
            exclude_paths: options.exclude_paths.clone(),
            host_policy: options.host_policy,
            seen: HashSet::new(),
            links: Vec::new(),
        }
    }

    fn push_raw(&mut self, raw: &str, title: Option<String>, source: &str) {
        let Ok(mut parsed) = Url::parse(raw.trim()) else {
            return;
        };
        if !matches!(parsed.scheme(), "http" | "https") {
            return;
        }
        parsed.set_fragment(None);
        if self.ignore_query_params {
            parsed.set_query(None);
        }
        if check_url_syntax(&parsed, self.host_policy).is_err() {
            return;
        }
        let scope = if self.include_subdomains {
            SubdomainScope::IncludeSubdomains
        } else {
            SubdomainScope::ExactHost
        };
        if !host_matches(
            parsed.host_str().unwrap_or_default(),
            &self.seed_host,
            scope,
        ) {
            return;
        }
        let path = parsed.path();
        if !self.include_paths.is_empty()
            && !self
                .include_paths
                .iter()
                .any(|prefix| path_matches(path, prefix))
        {
            return;
        }
        if self
            .exclude_paths
            .iter()
            .any(|prefix| path_matches(path, prefix))
        {
            return;
        }
        let key = parsed.to_string();
        if self.seen.insert(key.clone()) {
            let clean_title = title.and_then(|t| {
                let trimmed = t.trim();
                (!trimmed.is_empty()).then(|| trimmed.to_owned())
            });
            self.links.push(MapLink {
                url: key,
                title: clean_title,
                source: source.to_owned(),
            });
        }
    }

    fn finish(mut self, options: &MapOptions) -> Vec<MapLink> {
        if let Some(query) = options
            .search
            .as_deref()
            .map(str::trim)
            .filter(|q| !q.is_empty())
        {
            let needle = query.to_ascii_lowercase();
            let terms: Vec<&str> = needle.split_whitespace().collect();
            self.links.retain(|item| {
                let url_l = item.url.to_ascii_lowercase();
                let title_l = item
                    .title
                    .as_deref()
                    .map_or_else(String::new, str::to_ascii_lowercase);
                terms
                    .iter()
                    .all(|term| url_l.contains(term) || title_l.contains(term))
            });
            self.links.sort_by_key(|item| {
                let exact_url = item.url.to_ascii_lowercase().contains(&needle);
                !exact_url
            });
        }
        let cap = options.limit.max(1);
        self.links.truncate(cap);
        self.links
    }
}

/// Whether host matching accepts only the exact seed host or also subdomains.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SubdomainScope {
    ExactHost,
    IncludeSubdomains,
}

pub(crate) fn host_matches(candidate: &str, seed_host: &str, scope: SubdomainScope) -> bool {
    let cand = candidate.to_ascii_lowercase();
    if cand == seed_host {
        return true;
    }
    scope == SubdomainScope::IncludeSubdomains && cand.ends_with(&format!(".{seed_host}"))
}

fn path_matches(path: &str, filter: &str) -> bool {
    let trimmed = filter.trim();
    if trimmed.is_empty() {
        return false;
    }
    path.starts_with(trimmed) || path.contains(trimmed)
}

async fn collect_llms_links(ctx: &MapContext<'_>, collector: &mut LinkCollector) {
    for suffix in ["/.well-known/llms.txt", "/llms.txt", "/llms-full.txt"] {
        let mut target = ctx.seed.clone();
        target.set_path(suffix);
        target.set_query(None);
        target.set_fragment(None);
        if let Some((base_url, kind, body)) = ctx
            .fetch_optional(&target, "text/markdown, text/plain;q=0.9")
            .await
            && matches!(kind, MediaKind::Markdown | MediaKind::PlainText)
        {
            for (href, title) in extract_markdown_links(&body, &base_url) {
                collector.push_raw(&href, title, "llms-txt");
            }
        }
    }
}

async fn collect_sitemap_links(ctx: &MapContext<'_>, collector: &mut LinkCollector) {
    let mut root_sitemap = ctx.seed.clone();
    root_sitemap.set_path("/sitemap.xml");
    root_sitemap.set_query(None);
    root_sitemap.set_fragment(None);

    let mut queue = vec![(root_sitemap, 0_usize)];
    let mut visited_sitemaps = HashSet::new();
    let mut child_fetches: usize = 0;

    while let Some((sitemap_url, depth)) = queue.pop() {
        if !visited_sitemaps.insert(sitemap_url.to_string()) {
            continue;
        }
        let Some((_final, _kind, xml)) = ctx
            .fetch_optional(&sitemap_url, "application/xml, text/xml, text/plain;q=0.8")
            .await
        else {
            continue;
        };
        let is_index = xml.contains("<sitemapindex");
        let scope = if ctx.options.include_subdomains {
            SubdomainScope::IncludeSubdomains
        } else {
            SubdomainScope::ExactHost
        };
        for loc in extract_xml_locs(&xml) {
            if is_index {
                if depth < MAX_SITEMAP_DEPTH
                    && child_fetches < MAX_CHILD_SITEMAPS
                    && let Ok(child_url) = Url::parse(&loc)
                    && host_matches(
                        child_url.host_str().unwrap_or_default(),
                        &collector.seed_host,
                        scope,
                    )
                {
                    child_fetches += 1;
                    queue.push((child_url, depth + 1));
                }
            } else {
                collector.push_raw(&loc, None, "sitemap");
            }
        }
    }
}

async fn collect_seed_html_links(ctx: &MapContext<'_>, collector: &mut LinkCollector) {
    let Some((final_url, kind, body)) = ctx
        .fetch_optional(ctx.seed, "text/html, application/xhtml+xml;q=0.9")
        .await
    else {
        return;
    };
    if kind != MediaKind::Html {
        return;
    }
    let doc = yolo_process(
        &body,
        &YoloOptions {
            base_url: Some(final_url),
            only_main_content: false,
            detect_barrier: false,
            links: true,
            ..YoloOptions::default()
        },
    );
    if let Some(links) = doc.links {
        for link in links {
            let title = (!link.text.trim().is_empty()).then_some(link.text);
            collector.push_raw(&link.url, title, "html-links");
        }
    }
}

async fn map_via_firecrawl(
    seed: &Url,
    options: &MapOptions,
    api_key: &str,
    base_url: &str,
) -> Result<Vec<(String, Option<String>)>, String> {
    let http = build_paid_client(options.timeout).map_err(|err| err.to_string())?;
    let key = FirecrawlKey::new(api_key).map_err(|err| err.to_string())?;
    let client = FirecrawlClient::new_with_client(base_url, http, key);
    let limit = i64::try_from(options.limit.clamp(1, 5_000)).unwrap_or(100);
    let response = client
        .map_urls()
        .body_map(|mut body| {
            body = body
                .url(seed.as_str())
                .include_subdomains(options.include_subdomains)
                .ignore_query_parameters(options.ignore_query_params)
                .limit(limit);
            if let Some(search) = options.search.as_deref() {
                body = body.search(Some(search.to_owned()));
            }
            body
        })
        .send()
        .await
        .map_err(|err| redact_secret(&err.to_string(), api_key))?
        .into_inner();
    Ok(response
        .links
        .into_iter()
        .map(|item| (item.url, item.title))
        .collect())
}

/// Extracts `[label](url)` links and bare `http(s)://...` URLs from Markdown
/// or plain text, resolving relative hrefs against `base_url`.
pub(crate) fn extract_markdown_links(body: &str, base_url: &Url) -> Vec<(String, Option<String>)> {
    let mut out = Vec::new();
    let mut cursor = body;
    while let Some(open_bracket) = cursor.find('[') {
        let after_open = &cursor[open_bracket + 1..];
        let Some(close_bracket) = after_open.find("](") else {
            break;
        };
        let label = after_open[..close_bracket].trim();
        let after_paren = &after_open[close_bracket + 2..];
        let Some(close_paren) = after_paren.find(')') else {
            break;
        };
        let raw_href = after_paren[..close_paren]
            .split_whitespace()
            .next()
            .unwrap_or("")
            .trim_matches(|c| c == '<' || c == '>');
        if let Ok(resolved) = base_url.join(raw_href)
            && matches!(resolved.scheme(), "http" | "https")
        {
            let title = (!label.is_empty()).then(|| label.to_owned());
            out.push((resolved.to_string(), title));
        }
        cursor = &after_paren[close_paren + 1..];
    }

    for token in body.split_whitespace() {
        let cleaned = token.trim_matches(|c: char| {
            matches!(
                c,
                '<' | '>' | '(' | ')' | '[' | ']' | ',' | ';' | '"' | '\''
            )
        });
        if (cleaned.starts_with("https://") || cleaned.starts_with("http://"))
            && let Ok(parsed) = Url::parse(cleaned)
        {
            out.push((parsed.to_string(), None));
        }
    }
    out
}

fn extract_xml_locs(xml: &str) -> Vec<String> {
    let mut locs = Vec::new();
    let mut cursor = xml;
    while let Some(pos) = cursor.find("<loc") {
        let after_name = &cursor[pos + 4..];
        let Some(next) = after_name.as_bytes().first().copied() else {
            break;
        };
        if !matches!(next, b'>' | b' ' | b'\t' | b'\r' | b'\n') {
            cursor = after_name;
            continue;
        }
        let Some(gt) = after_name.find('>') else {
            break;
        };
        let body = &after_name[gt + 1..];
        let Some(end) = body.find("</loc>") else {
            break;
        };
        let raw = body[..end]
            .trim()
            .replace("&amp;", "&")
            .replace("&lt;", "<")
            .replace("&gt;", ">");
        if !raw.is_empty() {
            locs.push(raw);
        }
        cursor = &body[end + 6..];
    }
    locs
}
