//! Perplexity `/search` provider implementation (`fast` and `web` modes).

use std::collections::BTreeMap;
use std::num::NonZeroU64;

use jiff::civil::Date as CivilDate;
use lookup_perplexity_api::types::{ApiSearchRequestSearchType, Query};
use lookup_perplexity_api::{
    ApiKey as PerplexityKey, Client as PerplexityClient, types as pplx_types,
};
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
    let query_str: pplx_types::QueryString = request
        .query
        .parse()
        .map_err(|err| format!("query rejected by Perplexity schema: {err}"))?;
    let search_type = match request.perplexity_mode {
        PerplexitySearchMode::Fast => ApiSearchRequestSearchType::Fast,
        PerplexitySearchMode::Web => ApiSearchRequestSearchType::Web,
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
                .query(Query::String(query_str))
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
        .map_err(|err| redact_secret(&err.to_string(), key))?
        .into_inner();

    if response.results.is_empty() {
        return Err("Perplexity returned no results".to_owned());
    }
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
        method: format!("perplexity-{}", request.perplexity_mode),
        results: hits,
        decisions: BTreeMap::new(),
        synthesis: None,
        notes: Vec::new(),
        telemetry: None,
    })
}
