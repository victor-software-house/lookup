//! Paid Firecrawl Alexandria developer documentation search adapter
//! (`POST /search/developer`) backed by `lookup-firecrawl-api`.

use lookup_firecrawl_api::client::DeveloperSearchPostParams;
use lookup_firecrawl_api::types::{DeveloperSearchPostBody, DeveloperSearchTypesItem};
use lookup_firecrawl_api::{ApiKey as FirecrawlKey, Client as FirecrawlClient};

use super::{DocsHit, DocsQuery};
use crate::client::render::join_paragraphs;
use crate::paid_fetch::{build_paid_client, redact_secret};

pub(super) async fn search_alexandria_docs(
    base_url: &str,
    api_key: &str,
    query: &DocsQuery,
) -> Result<Vec<DocsHit>, String> {
    let http = build_paid_client(query.timeout).map_err(|err| err.to_string())?;
    let key = FirecrawlKey::new(api_key).map_err(|err| redact_secret(&err.to_string(), api_key))?;
    let client = FirecrawlClient::new_with_client(base_url, http, key);

    let search_text = query
        .topic
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map_or_else(
            || query.query.trim().to_owned(),
            |topic| format!("{} {topic}", query.query.trim()),
        );
    let repos = query
        .query
        .trim()
        .contains('/')
        .then(|| vec![query.query.trim().trim_matches('/').to_owned()]);

    let body = DeveloperSearchPostBody {
        archived: None,
        fork: None,
        k: Some(query.limit),
        language: None,
        license: None,
        max_stars: None,
        min_stars: None,
        passages: Some(2),
        query: search_text,
        repos,
        skills: None,
        sources: None,
        topic: query
            .topic
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        types: Some(vec![
            DeveloperSearchTypesItem::Doc,
            DeveloperSearchTypesItem::Readme,
        ]),
    };

    let response = client
        .developer_search_post(DeveloperSearchPostParams { body })
        .send()
        .await
        .map_err(|err| redact_secret(&err.to_string(), api_key))?
        .into_value();

    let hits = response
        .results
        .unwrap_or_default()
        .into_iter()
        .filter_map(|entry| {
            let url = entry.url?;
            let title = entry.title.unwrap_or_else(|| url.clone());
            let passages: Vec<String> = entry
                .passages
                .unwrap_or_default()
                .into_iter()
                .filter_map(|p| p.text)
                .map(|t| t.trim().to_owned())
                .filter(|t| !t.is_empty())
                .collect();
            let snippet = join_paragraphs(&passages);
            Some(
                DocsHit::new("alexandria", query.query.trim(), title, url, snippet)
                    .maybe_version(query.version.clone())
                    .with_category("docset"),
            )
        })
        .collect();
    Ok(hits)
}
