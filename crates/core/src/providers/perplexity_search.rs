//! Perplexity `/search` provider implementation (`fast` and `web` modes).

use std::collections::BTreeMap;

use jiff::civil::Date as CivilDate;
use lookup_perplexity_api::client::SearchSearchPostParams;
use lookup_perplexity_api::types::{
    ApiSearchRequest, ApiSearchRequestQuery, ApiSearchRequestSearchType,
};
use lookup_perplexity_api::{ApiKey as PerplexityKey, Client as PerplexityClient};
use reqwest::Client;

use super::search::{SearchHit, SearchQuery, SearchResult};
use crate::config::PerplexitySearchMode;
use crate::paid_fetch::redact_secret;

pub(crate) async fn search_perplexity(
    http: &Client,
    base_url: &str,
    key: &str,
    request: &SearchQuery,
    since_date: Option<CivilDate>,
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

    let response = client
        .search_search_post(SearchSearchPostParams {
            body: ApiSearchRequest {
                query: ApiSearchRequestQuery::Text(Box::new(request.query.clone())),
                search_type: Some(search_type),
                max_results: Some(max_results),
                search_domain_filter: (!domains.is_empty()).then_some(domains),
                search_after_date_filter: after_filter,
                country: None,
                display_server_time: None,
                last_updated_after_filter: None,
                last_updated_before_filter: None,
                latitude: None,
                longitude: None,
                max_tokens_per_page: None,
                search_before_date_filter: None,
                search_language_filter: None,
                search_recency_filter: None,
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
