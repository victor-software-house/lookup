//! Paid Firecrawl semantic developer index adapter (`POST /search/developer`)
//! backed by the generated typed `lookup-firecrawl-api` client.

use lookup_firecrawl_api::client::DeveloperSearchPostParams;
use lookup_firecrawl_api::types::{DeveloperSearchPostBody, DeveloperSearchTypesItem};
use lookup_firecrawl_api::{ApiKey as FirecrawlKey, Client as FirecrawlClient};

use super::{CodeHit, CodeQuery, CodeSearchScope};
use crate::client::render::join_paragraphs;
use crate::paid_fetch::{build_paid_client, redact_secret};

pub(super) async fn search_firecrawl_developer(
    base_url: &str,
    api_key: &str,
    query: &CodeQuery,
) -> Result<Vec<CodeHit>, String> {
    if query.regex {
        return Err(
            "firecrawl developer search is semantic and does not support `--regex`".to_owned(),
        );
    }
    if query.scope == CodeSearchScope::Commits {
        return Err("firecrawl developer search does not index `--kind commits`".to_owned());
    }

    let http = build_paid_client(query.timeout).map_err(|err| err.to_string())?;
    let key = FirecrawlKey::new(api_key).map_err(|err| redact_secret(&err.to_string(), api_key))?;
    let client = FirecrawlClient::new_with_client(base_url, http, key);

    let types = match query.scope {
        CodeSearchScope::Code | CodeSearchScope::Commits => None,
        CodeSearchScope::Repos => Some(vec![DeveloperSearchTypesItem::Readme]),
        CodeSearchScope::Issues => Some(vec![
            DeveloperSearchTypesItem::Issue,
            DeveloperSearchTypesItem::PullRequest,
        ]),
    };
    let repos = query
        .repo
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|repo| vec![repo.to_owned()]);
    let language = query
        .language
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let body = DeveloperSearchPostBody {
        archived: None,
        fork: None,
        k: Some(query.limit),
        language,
        license: None,
        max_stars: None,
        min_stars: None,
        passages: Some(2),
        query: query.query.trim().to_owned(),
        repos,
        skills: None,
        sources: None,
        topic: None,
        types,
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
            let repo = entry.id.as_deref().and_then(extract_repo_from_id);
            Some(CodeHit {
                provider: "firecrawl".to_owned(),
                scope: query.scope,
                repo,
                path: None,
                title,
                url,
                snippet,
                language: query.language.clone(),
                ref_name: None,
                line: None,
            })
        })
        .collect();
    Ok(hits)
}

fn extract_repo_from_id(id: &str) -> Option<String> {
    let (_, rest) = id.split_once(':')?;
    let slug = rest.split('#').next().unwrap_or(rest).trim();
    (slug.contains('/') && !slug.is_empty()).then(|| slug.to_owned())
}
