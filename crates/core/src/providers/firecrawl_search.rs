//! Firecrawl v2 search, 0-credit Alexandria tool catalogue discovery, and
//! vertical `/search/gov` and `/search/research/papers` adapters.
//!
//! Authenticated calls always use `FIRECRAWL_API_KEY` when present and never
//! downgrade to keyless on errors. Keyless fallback runs only when no
//! `FIRECRAWL_API_KEY` is configured and `[firecrawl].keyless_fallback` is
//! enabled.

use std::{collections::BTreeMap, str::FromStr};

use bok::{EnumStr, With};
use jiff::civil::Date as CivilDate;
use lookup_firecrawl_api::{
    ApiKey as FirecrawlKey, Client as FirecrawlClient,
    client::{GovSearchPostParams, ResearchSearchPapersParams, SearchAndScrapeParams},
    types::{
        DiscoveredTool, GovSearchPostBody, GovSearchPostBodySources, GovSearchSourcesItem, Papers,
        ResearchPaperResult, SearchAndScrapeBody, SearchAndScrapeBodyCategories,
        SearchAndScrapeBodyCategories0Item, SearchAndScrapeBodyDate, SearchAndScrapeBodyLane,
        SearchAndScrapeBodySourcesItem, SearchAndScrapeResponse200Data,
    },
};
use reqwest::Client;
use serde::{Deserialize, Serialize};

use super::{
    ParseProviderError,
    search::{SearchHit, SearchQuery, SearchResult},
};
use crate::{
    config::{FirecrawlConfig, FirecrawlSearchLane},
    paid_fetch::redact_secret,
};

/// Diagnostic note recorded whenever Firecrawl runs in no-key fallback mode.
pub const KEYLESS_FALLBACK_NOTE: &str =
    "Firecrawl used keyless fallback (no FIRECRAWL_API_KEY configured)";

/// Source stream requested from Firecrawl `POST /search`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, EnumStr)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[bok(rename_all = "lowercase", copy, trim, case_insensitive, no_from_str)]
#[serde(rename_all = "lowercase")]
pub enum FirecrawlSearchSource {
    /// Standard web search results (`data.web`).
    Web,
    /// News articles (`data.news`).
    News,
    /// Image search results (`data.images`).
    Images,
    /// Free Research Index academic papers (`data.papers`, 0 credits).
    Papers,
    /// Free Alexandria tool catalogue discovery (`data.tools`, 0 credits).
    Alexandria,
}

impl FromStr for FirecrawlSearchSource {
    type Err = ParseProviderError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse_str(s).ok_or_else(|| ParseProviderError {
            command: "search.source",
            rejected: s.trim().to_ascii_lowercase(),
            allowed: "web, news, images, papers, alexandria",
        })
    }
}

/// Vertical category filter supported by Firecrawl `POST /search`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, EnumStr)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[bok(rename_all = "lowercase", copy, trim, case_insensitive, no_from_str)]
#[serde(rename_all = "lowercase")]
pub enum FirecrawlSearchCategory {
    /// Developer docs, repositories, issues, and technical references.
    Developer,
    /// Government and legal filings.
    Gov,
    /// Research papers and scholarly publications.
    Research,
    /// PDF documents.
    Pdf,
}

impl FromStr for FirecrawlSearchCategory {
    type Err = ParseProviderError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse_str(s).ok_or_else(|| ParseProviderError {
            command: "search.category",
            rejected: s.trim().to_ascii_lowercase(),
            allowed: "developer, gov, research, pdf",
        })
    }
}

/// Firecrawl-specific options embedded on [`SearchQuery`].
#[derive(Clone, Debug, PartialEq, Eq, With)]
pub struct FirecrawlSearchOptions {
    /// Firecrawl `sources` list (`web`, `news`, `images`, `papers`,
    /// `alexandria`).
    #[bok(iter)]
    pub sources: Vec<FirecrawlSearchSource>,
    /// Firecrawl `categories` filter (`developer`, `gov`, `research`, `pdf`).
    #[bok(iter)]
    pub categories: Vec<FirecrawlSearchCategory>,
    /// Effective Firecrawl search lane (`instant` or `ultra`).
    pub lane: FirecrawlSearchLane,
    /// Explicit CLI/API `--lane` override (rejected on non-Firecrawl
    /// providers).
    pub explicit_lane: Option<FirecrawlSearchLane>,
    /// Request 0-credit Alexandria `domainTools` contracts alongside web hits.
    pub domain_tools: bool,
    /// Optional US jurisdiction filter (`us`, `us-ca`, etc.) routing to
    /// `POST /search/gov`.
    #[bok(into)]
    pub gov_jurisdiction: Option<String>,
    /// Optional `CourtListener` court identifier (`scotus`, `ca9`) routing to
    /// `POST /search/gov`.
    #[bok(into)]
    pub gov_court: Option<String>,
    /// Optional paper author filters routing to `GET /search/research/papers`.
    #[bok(iter)]
    pub paper_authors: Vec<String>,
    /// Optional paper category filters (`cs.LG`, etc.) routing to
    /// `GET /search/research/papers`.
    #[bok(iter)]
    pub paper_categories: Vec<String>,
    /// Whether keyless fallback is permitted when `FIRECRAWL_API_KEY` is
    /// absent. Never used when an API key is configured.
    pub keyless_fallback: bool,
}

impl Default for FirecrawlSearchOptions {
    fn default() -> Self {
        Self {
            sources: Vec::new(),
            categories: Vec::new(),
            lane: FirecrawlSearchLane::default(),
            explicit_lane: None,
            domain_tools: false,
            gov_jurisdiction: None,
            gov_court: None,
            paper_authors: Vec::new(),
            paper_categories: Vec::new(),
            keyless_fallback: true,
        }
    }
}

impl FirecrawlSearchOptions {
    /// Returns the first Firecrawl-only CLI flag present on `self`, if any.
    #[must_use]
    pub fn first_exclusive_flag(&self) -> Option<&'static str> {
        if !self.sources.is_empty() {
            Some("--source")
        } else if !self.categories.is_empty() {
            Some("--category")
        } else if self.explicit_lane.is_some() {
            Some("--lane")
        } else if self.domain_tools {
            Some("--domain-tools")
        } else if self.gov_jurisdiction.is_some() {
            Some("--gov-jurisdiction")
        } else if self.gov_court.is_some() {
            Some("--gov-court")
        } else if !self.paper_authors.is_empty() {
            Some("--paper-author")
        } else if !self.paper_categories.is_empty() {
            Some("--paper-category")
        } else {
            None
        }
    }

    /// Returns a deterministic cache key fragment for Firecrawl search options.
    #[must_use]
    pub fn cache_part(&self) -> String {
        let sources: Vec<&str> = self.sources.iter().map(|s| s.as_str()).collect();
        let categories: Vec<&str> = self.categories.iter().map(|c| c.as_str()).collect();
        let effective_lane = self.explicit_lane.unwrap_or(self.lane);
        format!(
            "src={}|cat={}|lane={}|dt={}|gov={}:{}|pa={}|pc={}",
            sources.join(","),
            categories.join(","),
            effective_lane.as_str(),
            u8::from(self.domain_tools),
            self.gov_jurisdiction.as_deref().unwrap_or(""),
            self.gov_court.as_deref().unwrap_or(""),
            self.paper_authors.join(","),
            self.paper_categories.join(","),
        )
    }
}

/// Discovered Alexandria tool contract returned by Firecrawl search (0
/// credits).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, With)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct AlexandriaToolContract {
    /// Tool provider slug.
    pub provider: String,
    /// Tool capability name.
    pub capability: String,
    /// Short description of what the tool does.
    pub description: String,
    /// Optional catalog identifier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// Optional display name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Optional credit cost when invoking the tool.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credits_cost: Option<u64>,
    /// Whether `credits_cost` is charged per returned record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub per_record: Option<bool>,
    /// Discovery match reasons (`semantic`, `domain`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub matched_by: Vec<String>,
    /// Result URLs that matched this tool by domain.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub matched_urls: Vec<String>,
}

impl AlexandriaToolContract {
    /// Builds a discovered Alexandria tool contract with required identity
    /// fields and empty optional metadata.
    #[must_use]
    pub const fn new(provider: String, capability: String, description: String) -> Self {
        Self {
            provider,
            capability,
            description,
            id: None,
            name: None,
            credits_cost: None,
            per_record: None,
            matched_by: Vec::new(),
            matched_urls: Vec::new(),
        }
    }
}

impl From<DiscoveredTool> for AlexandriaToolContract {
    fn from(tool: DiscoveredTool) -> Self {
        let matched_by = tool
            .matched_by
            .unwrap_or_default()
            .into_iter()
            .map(|m| m.as_str().to_owned())
            .collect();
        Self::new(tool.provider, tool.capability, tool.description)
            .maybe_id(tool.id)
            .maybe_name(tool.name)
            .maybe_credits_cost(tool.credits_cost)
            .maybe_per_record(tool.per_record)
            .with_matched_by(matched_by)
            .with_matched_urls(tool.matched_urls.unwrap_or_default())
    }
}

/// Policy governing unauthenticated Firecrawl keyless fallback.
///
/// Keyless fallback is only attempted when `FIRECRAWL_API_KEY` is absent; an
/// authenticated call with a configured key never downgrades to keyless.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum KeylessPolicy {
    /// Never issue unauthenticated Firecrawl calls.
    Disabled,
    /// Allow unauthenticated Firecrawl calls only when no API key is set.
    #[default]
    FallbackWhenUnset,
}

impl KeylessPolicy {
    /// Resolves the keyless fallback policy from a [`FirecrawlConfig`].
    #[must_use]
    pub const fn from_config(config: &FirecrawlConfig) -> Self {
        if config.keyless_fallback { Self::FallbackWhenUnset } else { Self::Disabled }
    }
}

/// Constructs an authenticated or strict-fallback keyless [`FirecrawlClient`].
///
/// Returns `(client, used_keyless)`. Never constructs a keyless client when
/// `api_key` is `Some`.
pub(crate) fn build_firecrawl_client(
    http: &Client,
    base_url: &str,
    api_key: Option<&str>,
    keyless: KeylessPolicy,
) -> Result<(FirecrawlClient, bool), String> {
    if let Some(secret) = api_key.map(str::trim).filter(|s| !s.is_empty()) {
        let parsed =
            FirecrawlKey::new(secret).map_err(|err| redact_secret(&err.to_string(), secret))?;
        return Ok((
            FirecrawlClient::new_with_client(base_url, http.clone(), parsed),
            false,
        ));
    }
    if keyless == KeylessPolicy::FallbackWhenUnset {
        return Ok((
            FirecrawlClient::new_keyless_with_client(base_url, http.clone()),
            true,
        ));
    }
    Err("`FIRECRAWL_API_KEY` is not set (and `firecrawl.keyless_fallback` is disabled)".to_owned())
}

pub(crate) async fn search_firecrawl(
    http: &Client,
    base_url: &str,
    api_key: Option<&str>,
    request: &SearchQuery,
    since_date: Option<CivilDate>,
) -> Result<SearchResult, String> {
    let secret = api_key.unwrap_or("");
    let keyless = if request.firecrawl.keyless_fallback {
        KeylessPolicy::FallbackWhenUnset
    } else {
        KeylessPolicy::Disabled
    };
    let (client, used_keyless) = build_firecrawl_client(http, base_url, api_key, keyless)?;

    let mut result =
        if request.firecrawl.gov_jurisdiction.is_some() || request.firecrawl.gov_court.is_some() {
            search_firecrawl_gov(&client, secret, request).await?
        } else if wants_direct_papers_endpoint(&request.firecrawl) {
            search_firecrawl_papers(&client, secret, request, since_date).await?
        } else {
            search_firecrawl_web(&client, secret, request, since_date).await?
        };

    if used_keyless {
        result.notes.push(KEYLESS_FALLBACK_NOTE.to_owned());
    }
    Ok(result)
}

fn wants_direct_papers_endpoint(opts: &FirecrawlSearchOptions) -> bool {
    let has_paper_filters = !opts.paper_authors.is_empty() || !opts.paper_categories.is_empty();
    let only_paper_sources = opts.sources.is_empty()
        || opts
            .sources
            .iter()
            .all(|s| *s == FirecrawlSearchSource::Papers);
    has_paper_filters && only_paper_sources && !opts.domain_tools
}

async fn search_firecrawl_web(
    client: &FirecrawlClient,
    secret: &str,
    request: &SearchQuery,
    since_date: Option<CivilDate>,
) -> Result<SearchResult, String> {
    let fc = &request.firecrawl;
    let lane = fc.explicit_lane.unwrap_or(fc.lane);
    let wire_lane = match lane {
        FirecrawlSearchLane::Instant => SearchAndScrapeBodyLane::Instant,
        FirecrawlSearchLane::Ultra => SearchAndScrapeBodyLane::Ultra,
    };
    let sources = (!fc.sources.is_empty()).then(|| {
        fc.sources
            .iter()
            .map(|src| to_wire_source(*src, fc, since_date))
            .collect::<Vec<_>>()
    });
    let categories = (!fc.categories.is_empty()).then(|| {
        SearchAndScrapeBodyCategories::SearchAndScrapeBodyCategories0ItemList(Box::new(
            fc.categories
                .iter()
                .map(|cat| match cat {
                    FirecrawlSearchCategory::Developer => {
                        SearchAndScrapeBodyCategories0Item::Developer
                    }
                    FirecrawlSearchCategory::Gov => SearchAndScrapeBodyCategories0Item::Gov,
                    FirecrawlSearchCategory::Research => {
                        SearchAndScrapeBodyCategories0Item::Research
                    }
                    FirecrawlSearchCategory::Pdf => SearchAndScrapeBodyCategories0Item::Pdf,
                })
                .collect(),
        ))
    });
    let date = since_date.map(|from| SearchAndScrapeBodyDate {
        from: Some(from),
        to: None,
    });
    let timeout_ms = i64::try_from(request.timeout.as_millis()).ok();

    let body = SearchAndScrapeBody {
        categories,
        date,
        domain_tools: fc.domain_tools.then_some(true),
        exclude_domains: (!request.exclude_domains.is_empty())
            .then(|| request.exclude_domains.clone()),
        include_domains: (!request.include_domains.is_empty())
            .then(|| request.include_domains.clone()),
        lane: Some(wire_lane),
        limit: Some(request.limit.clamp(1, 100)),
        query: request.query.trim().to_owned(),
        sources,
        timeout: timeout_ms,
        ..SearchAndScrapeBody::default()
    };

    let response = client
        .search_and_scrape(SearchAndScrapeParams { body })
        .send()
        .await
        .map_err(|err| redact_secret(&err.to_string(), secret))?
        .into_value();

    let mut notes = Vec::new();
    if let Some(warning) = response.warning.filter(|w| !w.trim().is_empty()) {
        notes.push(format!("firecrawl warning: {warning}"));
    }

    let payload = response.data.unwrap_or_default();
    let (hits, tools) = decode_web_search_payload(payload);
    if hits.is_empty() && tools.is_empty() {
        return Err("Firecrawl returned no results".to_owned());
    }

    Ok(SearchResult {
        query: request.query.clone(),
        method: format!("firecrawl-{}", lane.as_str()),
        results: hits,
        tools,
        decisions: BTreeMap::new(),
        synthesis: None,
        notes,
        telemetry: None,
    })
}

fn decode_web_search_payload(
    payload: SearchAndScrapeResponse200Data,
) -> (Vec<SearchHit>, Vec<AlexandriaToolContract>) {
    let mut hits = Vec::new();
    for entry in payload.web.unwrap_or_default() {
        if let Some(url) = entry.url.filter(|u| !u.trim().is_empty()) {
            let title = entry
                .title
                .filter(|t| !t.trim().is_empty())
                .unwrap_or_else(|| url.clone());
            let snippet = entry.description.or(entry.markdown).unwrap_or_default();
            hits.push(SearchHit::new(title, url, snippet, None));
        }
    }
    for entry in payload.news.unwrap_or_default() {
        if let Some(url) = entry.url.filter(|u| !u.trim().is_empty()) {
            let title = entry
                .title
                .filter(|t| !t.trim().is_empty())
                .unwrap_or_else(|| url.clone());
            let snippet = entry.snippet.or(entry.markdown).unwrap_or_default();
            hits.push(SearchHit::new(title, url, snippet, entry.date));
        }
    }
    for entry in payload.images.unwrap_or_default() {
        if let Some(url) = entry
            .url
            .or(entry.image_url)
            .filter(|u| !u.trim().is_empty())
        {
            let title = entry
                .title
                .filter(|t| !t.trim().is_empty())
                .unwrap_or_else(|| url.clone());
            hits.push(SearchHit::new(title, url, String::new(), None));
        }
    }
    for paper in payload.papers.unwrap_or_default() {
        hits.push(paper_to_search_hit(paper));
    }

    let tools = payload
        .tools
        .unwrap_or_default()
        .into_iter()
        .map(AlexandriaToolContract::from)
        .collect();
    (hits, tools)
}

async fn search_firecrawl_gov(
    client: &FirecrawlClient,
    secret: &str,
    request: &SearchQuery,
) -> Result<SearchResult, String> {
    let fc = &request.firecrawl;
    let domain = request.include_domains.first().cloned();
    let body = GovSearchPostBody {
        cites: None,
        court: fc.gov_court.clone(),
        court_type: None,
        domain,
        jurisdiction: fc.gov_jurisdiction.clone(),
        k: Some(request.limit.clamp(1, 100)),
        query: request.query.trim().to_owned(),
        sources: Some(GovSearchPostBodySources::GovSearchPostBodySources1ItemList(
            Box::new(vec![GovSearchSourcesItem::Gov]),
        )),
    };
    let response = client
        .gov_search_post(GovSearchPostParams { body })
        .send()
        .await
        .map_err(|err| redact_secret(&err.to_string(), secret))?
        .into_value();

    let mut notes = Vec::new();
    if let Some(warning) = response.warning.filter(|w| !w.trim().is_empty()) {
        notes.push(format!("firecrawl warning: {warning}"));
    }
    let data = response.data.unwrap_or_default();
    let mut hits: Vec<SearchHit> = data
        .gov
        .unwrap_or_default()
        .into_iter()
        .map(|entry| {
            let mut snippet = entry.description;
            let meta: Vec<String> = [
                entry.jurisdiction.map(|j| format!("jurisdiction={j}")),
                entry.court.map(|c| format!("court={c}")),
            ]
            .into_iter()
            .flatten()
            .collect();
            if !meta.is_empty() {
                if !snippet.is_empty() {
                    snippet.push_str(" | ");
                }
                snippet.push_str(&meta.join(", "));
            }
            SearchHit::new(entry.title, entry.url, snippet, None)
        })
        .collect();
    if hits.is_empty() {
        for entry in data.web.unwrap_or_default() {
            if let Some(url) = entry.url.filter(|u| !u.trim().is_empty()) {
                let title = entry
                    .title
                    .filter(|t| !t.trim().is_empty())
                    .unwrap_or_else(|| url.clone());
                hits.push(SearchHit::new(
                    title,
                    url,
                    entry.description.unwrap_or_default(),
                    None,
                ));
            }
        }
    }
    if hits.is_empty() {
        return Err("Firecrawl gov search returned no results".to_owned());
    }
    Ok(SearchResult {
        query: request.query.clone(),
        method: "firecrawl-gov".to_owned(),
        results: hits,
        tools: Vec::new(),
        decisions: BTreeMap::new(),
        synthesis: None,
        notes,
        telemetry: None,
    })
}

async fn search_firecrawl_papers(
    client: &FirecrawlClient,
    secret: &str,
    request: &SearchQuery,
    since_date: Option<CivilDate>,
) -> Result<SearchResult, String> {
    let fc = &request.firecrawl;
    let authors = (!fc.paper_authors.is_empty()).then(|| fc.paper_authors.join(","));
    let categories = (!fc.paper_categories.is_empty()).then(|| fc.paper_categories.join(","));
    let response = client
        .research_search_papers(ResearchSearchPapersParams {
            authors,
            categories,
            from: since_date,
            k: Some(request.limit.clamp(1, 500)),
            query: request.query.trim().to_owned(),
            sort: None,
            to: None,
        })
        .send()
        .await
        .map_err(|err| redact_secret(&err.to_string(), secret))?
        .into_value();

    let hits: Vec<SearchHit> = response
        .results
        .into_iter()
        .map(paper_to_search_hit)
        .collect();
    if hits.is_empty() {
        return Err("Firecrawl research papers returned no results".to_owned());
    }
    Ok(SearchResult {
        query: request.query.clone(),
        method: "firecrawl-papers".to_owned(),
        results: hits,
        tools: Vec::new(),
        decisions: BTreeMap::new(),
        synthesis: None,
        notes: Vec::new(),
        telemetry: None,
    })
}

fn to_wire_source(
    source: FirecrawlSearchSource,
    fc: &FirecrawlSearchOptions,
    since_date: Option<CivilDate>,
) -> SearchAndScrapeBodySourcesItem {
    match source {
        FirecrawlSearchSource::Web => SearchAndScrapeBodySourcesItem::Web(Box::default()),
        FirecrawlSearchSource::News => SearchAndScrapeBodySourcesItem::News,
        FirecrawlSearchSource::Images => SearchAndScrapeBodySourcesItem::Images,
        FirecrawlSearchSource::Alexandria => SearchAndScrapeBodySourcesItem::Alexandria,
        FirecrawlSearchSource::Papers => SearchAndScrapeBodySourcesItem::Papers(Box::new(Papers {
            authors: (!fc.paper_authors.is_empty()).then(|| fc.paper_authors.clone()),
            categories: (!fc.paper_categories.is_empty()).then(|| fc.paper_categories.clone()),
            from: since_date,
            sort: None,
            to: None,
        })),
    }
}

fn paper_to_search_hit(paper: ResearchPaperResult) -> SearchHit {
    let url = resolve_paper_url(&paper);
    let published = paper
        .created_date
        .or(paper.update_date)
        .map(|d| d.to_string());
    let mut snippet = paper.abstract_.trim().to_owned();
    if let Some(authors) = paper.authors.filter(|a| !a.is_empty()) {
        let byline = format!("Authors: {}", authors.join(", "));
        snippet = if snippet.is_empty() { byline } else { format!("{byline} — {snippet}") };
    }
    SearchHit::new(paper.title, url, snippet, published)
}

fn resolve_paper_url(paper: &ResearchPaperResult) -> String {
    paper
        .ids
        .as_ref()
        .and_then(|ids| {
            ids.get("url")
                .and_then(|list| list.first())
                .cloned()
                .or_else(|| {
                    ids.get("doi")
                        .and_then(|list| list.first())
                        .map(|doi| format!("https://doi.org/{doi}"))
                })
                .or_else(|| {
                    ids.get("arxiv")
                        .and_then(|list| list.first())
                        .map(|arxiv| format!("https://arxiv.org/abs/{arxiv}"))
                })
        })
        .unwrap_or_else(|| {
            if paper.primary_id.starts_with("http://") || paper.primary_id.starts_with("https://") {
                paper.primary_id.clone()
            } else {
                format!("https://arxiv.org/abs/{}", paper.primary_id)
            }
        })
}
