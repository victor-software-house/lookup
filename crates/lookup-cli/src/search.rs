//! Web search across Exa (`lite`/`auto`/`deep`), Perplexity (`fast`/`web`),
//! and `DuckDuckGo` HTML fallback (`LKP-005`).
//!
//! Default provider order is `exa` (`lite` mode, `$4 / 1k`), then `perplexity`
//! (`fast`, `$1 / 1k`), then `duckduckgo` (free HTML scrape, last resort).
//! Flags a chosen provider cannot honour return an explicit error instead of
//! being silently dropped.

use std::collections::{BTreeMap, HashMap};
use std::num::NonZeroU64;
use std::time::Duration;
use std::{error, fmt};

use dom_smoothie::dom_query::Document as HtmlDocument;
use exa_api::types::error::ConversionError as ExaConversionError;
use exa_api::{ApiKey as ExaKey, Client as ExaClient, types as exa_types};
use jiff::Timestamp;
use jiff::civil::Date as CivilDate;
use perplexity_api::{ApiKey as PerplexityKey, Client as PerplexityClient, types as pplx_types};
use reqwest::Client;
use reqwest::header::CONTENT_TYPE;
use serde::{Deserialize, Serialize};
use tokio::task;
use unixd::cache::{Cache, Error as CacheError, Key, Lookup, Policy};
use url::Url;
use url::form_urlencoded::Serializer as FormSerializer;

use crate::cache::{CACHE_SCHEMA_VERSION, CachePolicy, PaidMode};
use crate::config::{ExaSearchMode, PerplexitySearchType, SearchProvider, walk_providers};
use crate::http::build_fetch_client;
use crate::paid_fetch::{PaidKeys, build_paid_client};

/// Freshness horizon for `lookup search` responses (1 hour).
pub const SEARCH_FRESH: Duration = Duration::from_hours(1);

/// Stale-if-error horizon for `lookup search` responses (1 day).
pub const SEARCH_STALE: Duration = Duration::from_hours(24);

/// Default `DuckDuckGo` HTML search endpoint.
pub const DUCKDUCKGO_URL: &str = "https://html.duckduckgo.com/html/";

/// Base URLs for search providers (production defaults or local test servers).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchEndpoints {
    /// Base URL for Exa `/search`.
    pub exa: String,
    /// Base URL for Perplexity `/search`.
    pub perplexity: String,
    /// Endpoint URL for `DuckDuckGo` HTML search.
    pub duckduckgo: String,
}

impl Default for SearchEndpoints {
    fn default() -> Self {
        Self {
            exa: exa_api::BASE_URL.to_owned(),
            perplexity: perplexity_api::BASE_URL.to_owned(),
            duckduckgo: DUCKDUCKGO_URL.to_owned(),
        }
    }
}

/// Parameters for one `lookup search` call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchQuery {
    /// Query text.
    pub query: String,
    /// Maximum number of results (1 to 20).
    pub limit: u64,
    /// Restrict results to these domains.
    pub include_domains: Vec<String>,
    /// Exclude results from these domains.
    pub exclude_domains: Vec<String>,
    /// Inclusive lower bound on publication date (`YYYY-MM-DD`).
    pub since: Option<String>,
    /// Exa search type (`lite`, `auto`, `deep`).
    pub exa_mode: ExaSearchMode,
    /// Perplexity search type (`fast`, `web`).
    pub perplexity_type: PerplexitySearchType,
    /// Optional Exa Decisions yes/no questions (`QUESTION` or `NAME=QUESTION`).
    pub decisions: Vec<String>,
    /// Request timeout.
    pub timeout: Duration,
}

/// One search result hit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchHit {
    /// Page title.
    pub title: String,
    /// Result URL.
    pub url: String,
    /// Query-relevant snippet or highlight.
    pub snippet: String,
    /// Optional publication date string.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub published_date: Option<String>,
}

/// Structured result of `lookup search`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchResult {
    /// Query string submitted.
    pub query: String,
    /// Provider and mode that produced the results.
    pub method: String,
    /// Ranked hits.
    pub results: Vec<SearchHit>,
    /// Exa Decisions answers keyed by question name, when `--decision` was set.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub decisions: BTreeMap<String, String>,
    /// Diagnostic notes (skipped providers, Exa warnings and notices).
    pub notes: Vec<String>,
}

/// Why `lookup search` failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SearchError {
    /// A requested flag is not supported by the chosen provider or is invalid.
    UnsupportedFlag(String),
    /// Every candidate provider was skipped or failed.
    Failed(String),
}

impl fmt::Display for SearchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedFlag(msg) | Self::Failed(msg) => f.write_str(msg),
        }
    }
}

impl error::Error for SearchError {}

/// Builds the deterministic `unixd-cache` key for a `search` call.
///
/// Never includes API keys or output formats.
///
/// # Errors
///
/// Returns [`CacheError`] only if a duplicate part name were ever added.
pub fn search_cache_key(
    request: &SearchQuery,
    paid: PaidMode,
    only: Option<SearchProvider>,
) -> Result<Key, CacheError> {
    let provider_part = only.map_or("order", SearchProvider::as_str);
    let paid_part = match paid {
        PaidMode::Allowed => "default",
        PaidMode::Disabled => "free",
    };
    Ok(Key::builder("search")
        .part("schema", CACHE_SCHEMA_VERSION.to_string())?
        .part("query", request.query.trim())?
        .part("limit", request.limit.to_string())?
        .part("include", request.include_domains.join(","))?
        .part("exclude", request.exclude_domains.join(","))?
        .part("since", request.since.as_deref().unwrap_or(""))?
        .part("exa_mode", request.exa_mode.as_str())?
        .part("pplx_type", request.perplexity_type.as_str())?
        .part("decisions", request.decisions.join("\u{1f}"))?
        .part("paid", paid_part)?
        .part("only", provider_part)?
        .build())
}

/// Runs `lookup search` walking `order` (or `only` alone) with `unixd-cache`
/// support (1-hour fresh, 1-day stale).
///
/// # Errors
///
/// Returns [`SearchError`] if flags are invalid for the selected provider or
/// every provider fails.
#[expect(
    clippy::too_many_arguments,
    reason = "explicit inputs keep keys, endpoints, cache, and provider order injectable for tests"
)]
pub async fn search_cached(
    cache: &Cache,
    request: &SearchQuery,
    order: &[SearchProvider],
    only: Option<SearchProvider>,
    paid: PaidMode,
    policy: CachePolicy,
    keys: &PaidKeys,
    endpoints: &SearchEndpoints,
) -> Result<SearchResult, SearchError> {
    if policy == CachePolicy::Bypass {
        return run_search(request, order, only, paid, keys, endpoints).await;
    }

    let Ok(key) = search_cache_key(request, paid, only) else {
        return run_search(request, order, only, paid, keys, endpoints).await;
    };

    if policy == CachePolicy::Normal {
        let lookup_cache = cache.clone();
        let lookup_key = key.clone();
        if let Ok(Ok(Lookup::Fresh(cached))) =
            task::spawn_blocking(move || lookup_cache.lookup::<SearchResult>(&lookup_key)).await
        {
            return Ok(cached.value);
        }
    }

    let lock_cache = cache.clone();
    let lock_key = key.clone();
    let Ok(Ok(lock)) = task::spawn_blocking(move || lock_cache.lock(&lock_key)).await else {
        return run_search(request, order, only, paid, keys, endpoints).await;
    };

    let Ok((lock, under_lock)) = task::spawn_blocking(move || {
        let state = lock.lookup::<SearchResult>();
        (lock, state)
    })
    .await
    else {
        return run_search(request, order, only, paid, keys, endpoints).await;
    };

    let stale_candidate = match under_lock {
        Ok(Lookup::Fresh(cached)) if policy == CachePolicy::Normal => return Ok(cached.value),
        Ok(Lookup::Fresh(cached) | Lookup::Stale(cached)) => Some(cached.value),
        Ok(Lookup::Miss) | Err(_) => None,
    };

    match run_search(request, order, only, paid, keys, endpoints).await {
        Ok(result) => {
            let to_store = result.clone();
            let _ = task::spawn_blocking(move || {
                let _ = lock.store(&to_store, Policy::new(SEARCH_FRESH, SEARCH_STALE));
            })
            .await;
            Ok(result)
        }
        Err(error @ SearchError::UnsupportedFlag(_)) => Err(error),
        Err(error @ SearchError::Failed(_)) => {
            if let Some(mut stale) = stale_candidate {
                stale
                    .notes
                    .push("served stale cache entry after search failure".to_owned());
                return Ok(stale);
            }
            Err(error)
        }
    }
}

/// Runs `lookup search` directly without cache lookup.
///
/// # Errors
///
/// Returns [`SearchError`] if flags are unsupported for the chosen provider or
/// every provider fails.
pub async fn run_search(
    request: &SearchQuery,
    order: &[SearchProvider],
    only: Option<SearchProvider>,
    paid: PaidMode,
    keys: &PaidKeys,
    endpoints: &SearchEndpoints,
) -> Result<SearchResult, SearchError> {
    if request.query.trim().is_empty() {
        return Err(SearchError::UnsupportedFlag(
            "search query must not be empty".to_owned(),
        ));
    }
    let since_date = match request.since.as_deref() {
        Some(raw) => Some(raw.parse::<CivilDate>().map_err(|err| {
            SearchError::UnsupportedFlag(format!(
                "invalid `--since` date `{raw}` (expected YYYY-MM-DD): {err}"
            ))
        })?),
        None => None,
    };
    if only == Some(SearchProvider::DuckDuckGo) {
        validate_ddg_flags(request)?;
    } else if only == Some(SearchProvider::Perplexity) && !request.decisions.is_empty() {
        return Err(SearchError::UnsupportedFlag(
            "provider `perplexity` does not support `--decision`".to_owned(),
        ));
    }

    let paid_client = build_paid_client(request.timeout)
        .map_err(|err| SearchError::Failed(format!("HTTP client init failed: {err}")))?;
    let free_client = build_fetch_client()
        .map_err(|err| SearchError::Failed(format!("HTTP client init failed: {err}")))?;

    let walk = walk_providers(
        order,
        only,
        paid,
        |var| has_key(keys, var),
        |provider| {
            call_search_provider(
                &paid_client,
                &free_client,
                provider,
                request,
                since_date,
                keys,
                endpoints,
            )
        },
    )
    .await;

    match walk {
        Ok(mut success) => {
            success.value.notes.splice(0..0, success.notes);
            Ok(success.value)
        }
        Err(walk_err) => {
            if walk_err.message.contains("does not support") {
                return Err(SearchError::UnsupportedFlag(walk_err.message));
            }
            let detail = if walk_err.notes.is_empty() {
                walk_err.message
            } else {
                walk_err.notes.join("; ")
            };
            Err(SearchError::Failed(detail))
        }
    }
}

fn has_key(keys: &PaidKeys, var: &str) -> bool {
    match var {
        "EXA_API_KEY" => keys.exa.as_deref().is_some_and(|v| !v.is_empty()),
        "PERPLEXITY_API_KEY" => keys.perplexity.as_deref().is_some_and(|v| !v.is_empty()),
        _ => false,
    }
}

fn validate_ddg_flags(request: &SearchQuery) -> Result<(), SearchError> {
    if !request.include_domains.is_empty() {
        return Err(SearchError::UnsupportedFlag(
            "provider `duckduckgo` does not support `--include-domain`".to_owned(),
        ));
    }
    if !request.exclude_domains.is_empty() {
        return Err(SearchError::UnsupportedFlag(
            "provider `duckduckgo` does not support `--exclude-domain`".to_owned(),
        ));
    }
    if request.since.is_some() {
        return Err(SearchError::UnsupportedFlag(
            "provider `duckduckgo` does not support `--since`".to_owned(),
        ));
    }
    if !request.decisions.is_empty() {
        return Err(SearchError::UnsupportedFlag(
            "provider `duckduckgo` does not support `--decision`".to_owned(),
        ));
    }
    Ok(())
}

async fn call_search_provider(
    paid_client: &Client,
    free_client: &Client,
    provider: SearchProvider,
    request: &SearchQuery,
    since_date: Option<CivilDate>,
    keys: &PaidKeys,
    endpoints: &SearchEndpoints,
) -> Result<SearchResult, String> {
    match provider {
        SearchProvider::Exa => {
            let key = keys
                .exa
                .as_deref()
                .filter(|v| !v.is_empty())
                .ok_or_else(|| "`EXA_API_KEY` is not set".to_owned())?;
            search_exa(paid_client, &endpoints.exa, key, request, since_date).await
        }
        SearchProvider::Perplexity => {
            if !request.decisions.is_empty() {
                return Err("provider `perplexity` does not support `--decision`".to_owned());
            }
            let key = keys
                .perplexity
                .as_deref()
                .filter(|v| !v.is_empty())
                .ok_or_else(|| "`PERPLEXITY_API_KEY` is not set".to_owned())?;
            search_perplexity(paid_client, &endpoints.perplexity, key, request, since_date).await
        }
        SearchProvider::DuckDuckGo => {
            validate_ddg_flags(request).map_err(|err| err.to_string())?;
            search_duckduckgo(free_client, &endpoints.duckduckgo, request).await
        }
    }
}

async fn search_exa(
    http: &Client,
    base_url: &str,
    key: &str,
    request: &SearchQuery,
    since_date: Option<CivilDate>,
) -> Result<SearchResult, String> {
    let api_key = ExaKey::new(key).map_err(|err| err.to_string())?;
    let client = ExaClient::new_with_client(base_url, http.clone(), api_key);
    let mode = match request.exa_mode {
        ExaSearchMode::Lite => exa_types::SearchRequestType::Lite,
        ExaSearchMode::Auto => exa_types::SearchRequestType::Auto,
        ExaSearchMode::Deep => exa_types::SearchRequestType::Deep,
    };
    let num = NonZeroU64::new(request.limit.clamp(1, 20)).unwrap_or(NonZeroU64::MIN);
    let start_ts = match since_date {
        Some(date) => Some(
            format!("{date}T00:00:00Z")
                .parse::<Timestamp>()
                .map_err(|err| format!("failed to format `--since` timestamp: {err}"))?,
        ),
        None => None,
    };
    let contents = exa_types::ContentsOptions::builder()
        .highlights(Some(
            exa_types::ContentsOptionsHighlights::SimpleHighlightsRetrieval(true),
        ))
        .try_into()
        .map_err(|err: ExaConversionError| err.to_string())?;

    let decisions_input = build_exa_decisions(&request.decisions)?;
    let response = client
        .search()
        .body_map(|mut body| {
            body = body
                .query(request.query.clone())
                .type_(Some(mode))
                .num_results(Some(num))
                .contents(Some(contents));
            if !request.include_domains.is_empty() {
                body = body.include_domains(Some(request.include_domains.clone()));
            }
            if !request.exclude_domains.is_empty() {
                body = body.exclude_domains(Some(request.exclude_domains.clone()));
            }
            if let Some(ts) = start_ts {
                body = body.start_published_date(Some(ts));
            }
            if let Some(decisions) = decisions_input {
                body = body.decisions(Some(decisions));
            }
            body
        })
        .send()
        .await
        .map_err(|err| redact(&err.to_string(), key))?
        .into_inner();

    let exa_types::SearchResponse::ResultsResponse(res) = response else {
        return Err(
            "Exa returned a synthesis response where search results were expected".to_owned(),
        );
    };
    let mut notes = Vec::new();
    for warning in res.warnings {
        notes.push(format!(
            "exa warning ({}): {}",
            warning.code, warning.message
        ));
    }
    for notice in res.notices {
        notes.push(format!("exa notice ({}): {}", notice.code, notice.message));
    }
    let decisions = format_exa_decisions(res.decisions);
    let hits = res
        .results
        .into_iter()
        .map(|item| {
            let snippet = if item.highlights.is_empty() {
                item.text.unwrap_or_default()
            } else {
                item.highlights.join(" ... ")
            };
            SearchHit {
                title: item.title,
                url: item.url,
                snippet,
                published_date: item.published_date.map(|ts| ts.to_string()),
            }
        })
        .collect();
    Ok(SearchResult {
        query: request.query.clone(),
        method: format!("exa-{}", request.exa_mode),
        results: hits,
        decisions,
        notes,
    })
}

fn build_exa_decisions(raw: &[String]) -> Result<Option<exa_types::DecisionsInput>, String> {
    if raw.is_empty() {
        return Ok(None);
    }
    let mut questions = HashMap::new();
    for (idx, item) in raw.iter().enumerate() {
        let (name, prompt) = match item.split_once('=') {
            Some((lhs, rhs)) if !lhs.trim().is_empty() && !rhs.trim().is_empty() => {
                (lhs.trim().to_owned(), rhs.trim().to_owned())
            }
            _ => (format!("q{}", idx + 1), item.trim().to_owned()),
        };
        let instructions: exa_types::DecisionNoulQuestionInstructions = prompt
            .parse()
            .map_err(|err| format!("invalid `--decision` prompt: {err}"))?;
        let question: exa_types::DecisionNoulQuestion = exa_types::DecisionNoulQuestion::builder()
            .type_(exa_types::DecisionNoulQuestionType::Noul)
            .instructions(instructions)
            .try_into()
            .map_err(|err: ExaConversionError| err.to_string())?;
        questions.insert(name, exa_types::DecisionQuestion::NoulQuestion(question));
    }
    let input: exa_types::DecisionsInput = exa_types::DecisionsInput::builder()
        .questions(questions)
        .try_into()
        .map_err(|err: ExaConversionError| err.to_string())?;
    Ok(Some(input))
}

fn format_exa_decisions(
    output: Option<exa_types::SearchDecisionsOutput>,
) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let Some(decisions) = output else {
        return out;
    };
    for (name, answer) in decisions.answers {
        let rendered = match answer {
            exa_types::DecisionAnswerOutput::NoulAnswerOutput(v) => {
                let verdict = if v.noul >= 0.5 { "yes" } else { "no" };
                format!("{verdict} (p={:.2})", v.noul)
            }
            exa_types::DecisionAnswerOutput::ChoiceAnswerOutput(v) => {
                format!("{} (confidence={:.2})", v.choice, v.confidence)
            }
            exa_types::DecisionAnswerOutput::ScoreAnswerOutput(v) => {
                format!("{:.2} (confidence={:.2})", v.score, v.confidence)
            }
            exa_types::DecisionAnswerOutput::RefusalOutput(_) => "refusal".to_owned(),
        };
        out.insert(name, rendered);
    }
    out
}

async fn search_perplexity(
    http: &Client,
    base_url: &str,
    key: &str,
    request: &SearchQuery,
    since_date: Option<CivilDate>,
) -> Result<SearchResult, String> {
    let api_key = PerplexityKey::new(key).map_err(|err| err.to_string())?;
    let client = PerplexityClient::new_with_client(base_url, http.clone(), api_key);
    let query_str: pplx_types::QueryString = request
        .query
        .parse()
        .map_err(|err| format!("query rejected by Perplexity schema: {err}"))?;
    let search_type = match request.perplexity_type {
        PerplexitySearchType::Fast => pplx_types::ApiSearchRequestSearchType::Fast,
        PerplexitySearchType::Web => pplx_types::ApiSearchRequestSearchType::Web,
    };
    let max_results = NonZeroU64::new(request.limit.clamp(1, 20)).unwrap_or(NonZeroU64::MIN);

    let mut domains: Vec<pplx_types::ApiSearchRequestSearchDomainFilterItem> = Vec::new();
    for domain in &request.include_domains {
        domains.push(
            domain
                .parse()
                .map_err(|err| format!("invalid domain `{domain}`: {err}"))?,
        );
    }
    for domain in &request.exclude_domains {
        let excluded = format!("-{domain}");
        domains.push(
            excluded
                .parse()
                .map_err(|err| format!("invalid excluded domain `{domain}`: {err}"))?,
        );
    }
    let after_filter = since_date
        .map(|date| pplx_types::Date(format!("{}/{}/{}", date.month(), date.day(), date.year())));

    let response = client
        .search_search_post()
        .body_map(|mut body| {
            body = body
                .query(pplx_types::Query::String(query_str))
                .search_type(search_type)
                .max_results(max_results);
            if !domains.is_empty() {
                body = body.search_domain_filter(domains);
            }
            if let Some(after) = after_filter {
                body = body.search_after_date_filter(Some(after));
            }
            body
        })
        .send()
        .await
        .map_err(|err| redact(&err.to_string(), key))?
        .into_inner();

    let hits = response
        .results
        .into_iter()
        .map(|item| SearchHit {
            title: item.title,
            url: item.url,
            snippet: item.snippet,
            published_date: item.date,
        })
        .collect();
    Ok(SearchResult {
        query: request.query.clone(),
        method: format!("perplexity-{}", request.perplexity_type),
        results: hits,
        decisions: BTreeMap::new(),
        notes: Vec::new(),
    })
}

async fn search_duckduckgo(
    http: &Client,
    endpoint: &str,
    request: &SearchQuery,
) -> Result<SearchResult, String> {
    let encoded_body = FormSerializer::new(String::new())
        .append_pair("q", request.query.as_str())
        .finish();
    let response = http
        .post(endpoint)
        .timeout(request.timeout)
        .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(encoded_body)
        .send()
        .await
        .map_err(|err| {
            format!(
                "duckduckgo request failed ({err}); set `EXA_API_KEY` or `PERPLEXITY_API_KEY` for a contracted search API"
            )
        })?;
    if !response.status().is_success() {
        return Err(format!(
            "duckduckgo returned HTTP {}; set `EXA_API_KEY` or `PERPLEXITY_API_KEY` for a contracted search API",
            response.status()
        ));
    }
    let html = response
        .text()
        .await
        .map_err(|err| format!("failed to read duckduckgo HTML: {err}"))?;
    let hits = parse_duckduckgo_html(&html, usize::try_from(request.limit).unwrap_or(10));
    if hits.is_empty() {
        return Err(
            "duckduckgo returned no parseable results; set `EXA_API_KEY` or `PERPLEXITY_API_KEY`"
                .to_owned(),
        );
    }
    Ok(SearchResult {
        query: request.query.clone(),
        method: "duckduckgo".to_owned(),
        results: hits,
        decisions: BTreeMap::new(),
        notes: Vec::new(),
    })
}

/// Parses `DuckDuckGo` HTML search result cards into [`SearchHit`] entries.
#[must_use]
pub fn parse_duckduckgo_html(html: &str, limit: usize) -> Vec<SearchHit> {
    let document = HtmlDocument::from(html);
    let mut hits = Vec::new();
    for card in document.select(".result").iter() {
        if hits.len() >= limit {
            break;
        }
        let link = card.select("a.result__a");
        let Some(href) = link.attr("href") else {
            continue;
        };
        let title = link.text().trim().to_owned();
        let url = resolve_ddg_href(href.as_ref());
        if title.is_empty() || url.is_empty() {
            continue;
        }
        let snippet = card.select(".result__snippet").text().trim().to_owned();
        hits.push(SearchHit {
            title,
            url,
            snippet,
            published_date: None,
        });
    }
    hits
}

fn resolve_ddg_href(raw: &str) -> String {
    let candidate = if raw.starts_with("//") {
        format!("https:{raw}")
    } else if raw.starts_with('/') {
        format!("https://html.duckduckgo.com{raw}")
    } else {
        raw.to_owned()
    };
    let Ok(parsed) = Url::parse(&candidate) else {
        return candidate;
    };
    for (k, v) in parsed.query_pairs() {
        if k == "uddg" && !v.is_empty() {
            return v.into_owned();
        }
    }
    candidate
}

fn redact(text: &str, secret: &str) -> String {
    if secret.is_empty() {
        text.to_owned()
    } else {
        text.replace(secret, "<redacted>")
    }
}
