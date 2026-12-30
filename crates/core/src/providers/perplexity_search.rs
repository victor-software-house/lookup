//! Perplexity `/search` provider implementation (`fast` and `web` modes,
//! publication date bounds, recency window, language, and country filters).

use std::{collections::BTreeMap, str::FromStr};

use bok::{EnumStr, With};
use jiff::civil::Date as CivilDate;
use lookup_perplexity_api::{
    ApiKey as PerplexityKey, Client as PerplexityClient,
    client::SearchSearchPostParams,
    types::{
        ApiChatCompletionsRequestStop, ApiSearchRequest, ApiSearchRequestSearchType,
        SearchRecencyFilter,
    },
};
use reqwest::Client;

use super::{
    ParseProviderError,
    search::{SearchHit, SearchQuery, SearchResult},
};
use crate::{config::PerplexitySearchMode, paid_fetch::redact_secret};

/// Perplexity `/search` recency filter (`hour`, `day`, `week`, `month`,
/// `year`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, EnumStr)]
#[bok(
    rename_all = "lowercase",
    copy,
    trim,
    case_insensitive,
    no_from_str,
    serde
)]
pub enum PerplexityRecency {
    /// Results from the past hour.
    Hour,
    /// Results from the past 24 hours.
    Day,
    /// Results from the past 7 days.
    Week,
    /// Results from the past 30 days.
    Month,
    /// Results from the past 365 days.
    Year,
}

impl FromStr for PerplexityRecency {
    type Err = ParseProviderError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse_str(s).ok_or_else(|| ParseProviderError {
            command: "perplexity.recency",
            rejected: s.trim().to_ascii_lowercase(),
            allowed: "hour, day, week, month, year",
        })
    }
}

impl PerplexityRecency {
    const fn to_api(self) -> SearchRecencyFilter {
        match self {
            Self::Hour => SearchRecencyFilter::Hour,
            Self::Day => SearchRecencyFilter::Day,
            Self::Week => SearchRecencyFilter::Week,
            Self::Month => SearchRecencyFilter::Month,
            Self::Year => SearchRecencyFilter::Year,
        }
    }
}

/// Perplexity-specific `/search` filters (recency window, ISO-639-1 languages,
/// ISO-3166-1 country targeting, and last-updated date bounds).
#[derive(Clone, Debug, Default, PartialEq, Eq, With)]
pub struct PerplexitySearchOptions {
    /// Optional recency window (`hour`, `day`, `week`, `month`, `year`).
    pub recency: Option<PerplexityRecency>,
    /// Optional ISO-639-1 language codes (for example `en`, `pt`).
    pub languages: Vec<String>,
    /// Optional ISO-3166-1 alpha-2 country code (for example `US`, `BR`).
    pub country: Option<String>,
    /// Inclusive lower bound on page last-updated date (`YYYY-MM-DD`).
    pub updated_since: Option<String>,
    /// Inclusive upper bound on page last-updated date (`YYYY-MM-DD`).
    pub updated_until: Option<String>,
}

impl PerplexitySearchOptions {
    /// Returns the first Perplexity-only flag set on `self`, if any.
    #[must_use]
    pub fn first_exclusive_flag(&self) -> Option<&'static str> {
        if self.recency.is_some() {
            Some("--recency")
        } else if !self.languages.is_empty() {
            Some("--lang")
        } else if self
            .country
            .as_deref()
            .is_some_and(|c| !c.trim().is_empty())
        {
            Some("--country")
        } else if self.updated_since.is_some() {
            Some("--updated-since")
        } else if self.updated_until.is_some() {
            Some("--updated-until")
        } else {
            None
        }
    }

    /// Encodes active Perplexity filters into a deterministic cache-key part.
    #[must_use]
    pub fn cache_part(&self) -> String {
        let recency = self.recency.map_or("", PerplexityRecency::as_str);
        let langs = self
            .languages
            .iter()
            .map(|l| l.trim().to_ascii_lowercase())
            .collect::<Vec<_>>()
            .join(",");
        let country = self
            .country
            .as_deref()
            .map_or_else(String::new, |c| c.trim().to_ascii_uppercase());
        let us = self.updated_since.as_deref().unwrap_or("");
        let uu = self.updated_until.as_deref().unwrap_or("");
        format!("r={recency};l={langs};c={country};us={us};uu={uu}")
    }
}

pub(crate) async fn search_perplexity(
    http: &Client,
    base_url: &str,
    key: &str,
    request: &SearchQuery,
    since_date: Option<CivilDate>,
    until_date: Option<CivilDate>,
) -> Result<SearchResult, String> {
    let api_key = PerplexityKey::new(key).map_err(|err| err.to_string())?;
    let client = PerplexityClient::new_with_client(base_url, http.clone(), api_key);
    let search_type = match request.perplexity_mode {
        PerplexitySearchMode::Fast => ApiSearchRequestSearchType::Fast,
        PerplexitySearchMode::Web => ApiSearchRequestSearchType::Web,
    };
    let max_results = request.limit.clamp(1, 20);

    let mut domains =
        Vec::with_capacity(request.include_domains.len() + request.exclude_domains.len());
    for domain in &request.include_domains {
        domains.push(domain.clone());
    }
    for domain in &request.exclude_domains {
        domains.push(format!("-{domain}"));
    }
    let after_filter =
        since_date.map(|date| format!("{}/{}/{}", date.month(), date.day(), date.year()));
    let before_filter =
        until_date.map(|date| format!("{}/{}/{}", date.month(), date.day(), date.year()));
    let languages: Vec<String> = request
        .perplexity
        .languages
        .iter()
        .map(|l| l.trim().to_ascii_lowercase())
        .filter(|l| !l.is_empty())
        .collect();
    let country = request
        .perplexity
        .country
        .as_deref()
        .map(str::trim)
        .filter(|c| !c.is_empty())
        .map(str::to_ascii_uppercase);

    let last_updated_after_filter = format_optional_mdy(
        request.perplexity.updated_since.as_deref(),
        "--updated-since",
    )?;
    let last_updated_before_filter = format_optional_mdy(
        request.perplexity.updated_until.as_deref(),
        "--updated-until",
    )?;

    let response = client
        .search_search_post(SearchSearchPostParams {
            body: ApiSearchRequest {
                query: ApiChatCompletionsRequestStop::Text(Box::new(request.query.clone())),
                search_type: Some(search_type),
                max_results: Some(max_results),
                search_domain_filter: (!domains.is_empty()).then_some(domains),
                search_after_date_filter: after_filter,
                search_before_date_filter: before_filter,
                search_recency_filter: request.perplexity.recency.map(PerplexityRecency::to_api),
                search_language_filter: (!languages.is_empty()).then_some(languages),
                country,
                display_server_time: None,
                last_updated_after_filter,
                last_updated_before_filter,
                latitude: None,
                longitude: None,
                max_tokens_per_page: None,
                snapshot_as_of: None,
            },
        })
        .send()
        .await
        .map_err(|err| redact_secret(&err.to_string(), key))?
        .into_value();

    if response.results.is_empty() {
        return Err("Perplexity returned no results".to_owned());
    }
    let hits = response
        .results
        .into_iter()
        .map(|item| SearchHit::new(item.title, item.url, item.snippet, item.date))
        .collect();
    Ok(SearchResult {
        query: request.query.clone(),
        method: format!("perplexity-{}", request.perplexity_mode),
        results: hits,
        tools: Vec::new(),
        decisions: BTreeMap::new(),
        synthesis: None,
        notes: Vec::new(),
        telemetry: None,
    })
}

fn format_optional_mdy(raw: Option<&str>, flag: &str) -> Result<Option<String>, String> {
    let Some(text) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let date = text
        .parse::<CivilDate>()
        .map_err(|err| format!("invalid `{flag}` date `{text}` (expected YYYY-MM-DD): {err}"))?;
    Ok(Some(format!(
        "{}/{}/{}",
        date.month(),
        date.day(),
        date.year()
    )))
}
