//! Parallel `/v1/search` provider implementation (`turbo`, `fast`, `basic`,
//! and `advanced` modes, domain/date `source_policy`, freshness
//! `fetch_policy.max_age_seconds`, and forward-compatible warnings).

use std::collections::BTreeMap;

use jiff::civil::Date as CivilDate;
use lookup_parallel_api::types::error::ConversionError as ParallelConversionError;
use lookup_parallel_api::{
    ApiKey as ParallelKey, Client as ParallelClient, types as parallel_types,
};
use reqwest::Client;

use super::search::{SearchHit, SearchQuery, SearchResult};
use crate::config::ParallelSearchMode;
use crate::paid_fetch::redact_secret;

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
        ParallelSearchMode::Turbo => parallel_types::Mode::Turbo,
        ParallelSearchMode::Fast => parallel_types::Mode::Fast,
        ParallelSearchMode::Basic => parallel_types::Mode::Basic,
        ParallelSearchMode::Advanced => parallel_types::Mode::Advanced,
    };
    let max_results = i64::try_from(request.limit.clamp(1, 20)).unwrap_or(20);
    let source_policy = if request.include_domains.is_empty()
        && request.exclude_domains.is_empty()
        && since_date.is_none()
    {
        None
    } else {
        let mut policy = parallel_types::SourcePolicy::builder();
        if !request.include_domains.is_empty() {
            policy = policy.include_domains(request.include_domains.clone());
        }
        if !request.exclude_domains.is_empty() {
            policy = policy.exclude_domains(request.exclude_domains.clone());
        }
        if let Some(date) = since_date {
            policy = policy.after_date(Some(date));
        }
        let built: parallel_types::SourcePolicy = policy
            .try_into()
            .map_err(|err: ParallelConversionError| err.to_string())?;
        Some(built)
    };
    let fetch_policy = match request.parallel_max_age_seconds {
        Some(seconds) => {
            let max_age = i64::try_from(seconds)
                .map_err(|err| format!("invalid parallel.max_age_seconds: {err}"))?;
            let built: parallel_types::FetchPolicy = parallel_types::FetchPolicy::builder()
                .max_age_seconds(Some(max_age))
                .try_into()
                .map_err(|err: ParallelConversionError| err.to_string())?;
            Some(built)
        }
        None => None,
    };
    let advanced: parallel_types::AdvancedSearchSettings =
        parallel_types::AdvancedSearchSettings::builder()
            .max_results(Some(max_results))
            .source_policy(source_policy)
            .fetch_policy(fetch_policy)
            .try_into()
            .map_err(|err: ParallelConversionError| err.to_string())?;

    let response = client
        .search()
        .body_map(|body| {
            body.objective(Some(request.query.clone()))
                .search_queries(vec![request.query.clone()])
                .mode(Some(mode))
                .advanced_settings(Some(advanced))
        })
        .send()
        .await
        .map_err(|err| redact_secret(&err.to_string(), key))?
        .into_inner();

    let mut notes = Vec::new();
    for warning in response.warnings.unwrap_or_default() {
        notes.push(format!(
            "parallel warning ({}): {}",
            warning.type_, warning.message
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
        decisions: BTreeMap::new(),
        synthesis: None,
        notes,
        telemetry: None,
    })
}
