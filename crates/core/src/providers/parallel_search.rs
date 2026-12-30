//! Parallel `/v1/search` provider implementation (`turbo`, `fast`, `basic`,
//! and `advanced` modes, domain/date `source_policy`, freshness
//! `fetch_policy.max_age_seconds`, and forward-compatible warnings).

use std::collections::BTreeMap;

use jiff::civil::Date as CivilDate;
use lookup_parallel_api::{
    ApiKey as ParallelKey, Client as ParallelClient,
    client::V1SearchV1SearchPostParams,
    types::{
        AdvancedSearchSettings, FetchPolicy, SourcePolicy, V1SearchRequest, V1SearchRequestMode0,
    },
};
use reqwest::Client;

use super::search::{SearchHit, SearchQuery, SearchResult, validate_additional_queries};
use crate::{config::ParallelSearchMode, paid_fetch::redact_secret};

pub(crate) async fn search_parallel(
    http: &Client,
    base_url: &str,
    key: &str,
    request: &SearchQuery,
    since_date: Option<CivilDate>,
) -> Result<SearchResult, String> {
    let api_key = ParallelKey::new(key).map_err(|err| err.to_string())?;
    let client = ParallelClient::new_with_client(base_url, http.clone(), api_key);
    let mode = match request.parallel_mode {
        ParallelSearchMode::Turbo => V1SearchRequestMode0::Turbo,
        ParallelSearchMode::Fast => V1SearchRequestMode0::Fast,
        ParallelSearchMode::Basic => V1SearchRequestMode0::Basic,
        ParallelSearchMode::Advanced => V1SearchRequestMode0::Advanced,
    };
    let max_results = i64::try_from(request.limit.clamp(1, 20)).unwrap_or(20);
    let source_policy = if request.include_domains.is_empty()
        && request.exclude_domains.is_empty()
        && since_date.is_none()
    {
        None
    } else {
        Some(SourcePolicy {
            include_domains: (!request.include_domains.is_empty())
                .then(|| request.include_domains.clone()),
            exclude_domains: (!request.exclude_domains.is_empty())
                .then(|| request.exclude_domains.clone()),
            after_date: since_date,
        })
    };
    let fetch_policy = match request.parallel_max_age_seconds {
        Some(seconds) => {
            let max_age = i64::try_from(seconds)
                .map_err(|err| format!("invalid parallel.max_age_seconds: {err}"))?;
            Some(FetchPolicy {
                max_age_seconds: Some(max_age),
                ..FetchPolicy::default()
            })
        }
        None => None,
    };
    let location = request
        .parallel_location
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let advanced = AdvancedSearchSettings {
        max_results: Some(max_results),
        source_policy,
        fetch_policy,
        location,
        ..AdvancedSearchSettings::default()
    };

    let extra_queries =
        validate_additional_queries(&request.additional_queries).map_err(|err| err.to_string())?;
    let mut search_queries = Vec::with_capacity(1 + extra_queries.len());
    search_queries.push(request.query.clone());
    search_queries.extend(extra_queries);

    let response = client
        .v1_search_v1_search_post(V1SearchV1SearchPostParams {
            body: V1SearchRequest {
                objective: Some(request.query.clone()),
                search_queries,
                mode: Some(mode),
                advanced_settings: Some(advanced),
                ..V1SearchRequest::default()
            },
        })
        .send()
        .await
        .map_err(|err| redact_secret(&err.to_string(), key))?
        .into_value();

    let mut notes = Vec::new();
    for warning in response.warnings.unwrap_or_default() {
        notes.push(format!(
            "parallel warning ({}): {}",
            warning.type_.as_str(),
            warning.message
        ));
    }
    if response.results.is_empty() {
        return Err("Parallel returned no results".to_owned());
    }
    let hits = response
        .results
        .into_iter()
        .map(|item| SearchHit {
            title: item.title.unwrap_or_default(),
            url: item.url,
            snippet: item.excerpts.join(" ... "),
            published_date: item.publish_date,
        })
        .collect();
    Ok(SearchResult {
        query: request.query.clone(),
        method: format!("parallel-{}", request.parallel_mode),
        results: hits,
        tools: Vec::new(),
        decisions: BTreeMap::new(),
        synthesis: None,
        notes,
        telemetry: None,
    })
}
