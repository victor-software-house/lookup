//! `crates.io` public search API adapter (`GET /api/v1/crates?q=...`).

use std::time::Instant;

use reqwest::header::ACCEPT;
use serde::Deserialize;
use url::Url;

use super::{PkgHit, PkgQuery};
use crate::http::{build_index_client, read_bounded_utf8};

const MAX_CRATES_IO_BYTES: usize = 2 * 1024 * 1024;

#[derive(Deserialize)]
struct CratesSearchResponse {
    #[serde(default)]
    crates: Vec<CrateSummary>,
}

#[derive(Deserialize)]
struct CrateSummary {
    name: String,
    description: Option<String>,
    max_stable_version: Option<String>,
    max_version: Option<String>,
    downloads: Option<u64>,
    repository: Option<String>,
}

pub(super) async fn search_crates_io(
    base_url: &str,
    user_agent: &str,
    query: &PkgQuery,
) -> Result<Vec<PkgHit>, String> {
    let trimmed = base_url.trim().trim_end_matches('/');
    let mut url = Url::parse(&format!("{trimmed}/api/v1/crates"))
        .map_err(|err| format!("invalid crates.io URL: {err}"))?;
    url.query_pairs_mut()
        .append_pair("q", query.query.trim())
        .append_pair("per_page", &query.limit.to_string());

    let client = build_index_client(query.timeout, user_agent).map_err(|err| err.to_string())?;
    let deadline = Instant::now() + query.timeout;
    let response = client
        .get(url)
        .header(ACCEPT, "application/json")
        .send()
        .await
        .map_err(|err| format!("request failed: {err}"))?;
    let status = response.status();
    let (body, _) = read_bounded_utf8(response, deadline, MAX_CRATES_IO_BYTES)
        .await
        .map_err(|err| format!("response read failed: {err}"))?;
    if !status.is_success() {
        return Err(format!("HTTP {}", status.as_u16()));
    }

    let parsed: CratesSearchResponse =
        serde_json::from_str(&body).map_err(|err| format!("invalid crates.io JSON: {err}"))?;
    Ok(parsed
        .crates
        .into_iter()
        .map(|entry| {
            let version = entry
                .max_stable_version
                .filter(|v| !v.is_empty())
                .or(entry.max_version);
            let pkg_url = format!("https://crates.io/crates/{}", entry.name);
            PkgHit::new(
                "crates-io",
                "cargo",
                entry.name,
                entry.description.unwrap_or_default().trim(),
                pkg_url,
            )
            .maybe_version(version)
            .maybe_repository(entry.repository.filter(|s| !s.trim().is_empty()))
            .maybe_downloads(entry.downloads)
        })
        .collect())
}
