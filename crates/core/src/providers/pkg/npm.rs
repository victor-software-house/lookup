//! `npm` registry search API adapter (`GET /-/v1/search?text=...`).

use std::time::Instant;

use reqwest::header::ACCEPT;
use serde::Deserialize;
use url::Url;

use super::{PkgHit, PkgQuery};
use crate::http::{build_index_client, read_bounded_utf8};

const MAX_NPM_BYTES: usize = 2 * 1024 * 1024;

#[derive(Deserialize)]
struct NpmSearchResponse {
    #[serde(default)]
    objects: Vec<NpmSearchObject>,
}

#[derive(Deserialize)]
struct NpmSearchObject {
    package: NpmPackageEntry,
}

#[derive(Deserialize)]
struct NpmPackageEntry {
    name: String,
    version: Option<String>,
    description: Option<String>,
    #[serde(default)]
    links: NpmPackageLinks,
}

#[derive(Default, Deserialize)]
struct NpmPackageLinks {
    npm: Option<String>,
    repository: Option<String>,
}

pub(super) async fn search_npm(
    base_url: &str,
    user_agent: &str,
    query: &PkgQuery,
) -> Result<Vec<PkgHit>, String> {
    let trimmed = base_url.trim().trim_end_matches('/');
    let mut url = Url::parse(&format!("{trimmed}/-/v1/search"))
        .map_err(|err| format!("invalid npm URL: {err}"))?;
    url.query_pairs_mut()
        .append_pair("text", query.query.trim())
        .append_pair("size", &query.limit.to_string());

    let client = build_index_client(query.timeout, user_agent).map_err(|err| err.to_string())?;
    let deadline = Instant::now() + query.timeout;
    let response = client
        .get(url)
        .header(ACCEPT, "application/json")
        .send()
        .await
        .map_err(|err| format!("request failed: {err}"))?;
    let status = response.status();
    let (body, _) = read_bounded_utf8(response, deadline, MAX_NPM_BYTES)
        .await
        .map_err(|err| format!("response read failed: {err}"))?;
    if !status.is_success() {
        return Err(format!("HTTP {}", status.as_u16()));
    }

    let parsed: NpmSearchResponse =
        serde_json::from_str(&body).map_err(|err| format!("invalid npm JSON: {err}"))?;
    Ok(parsed
        .objects
        .into_iter()
        .map(|obj| {
            let pkg = obj.package;
            let pkg_url = pkg
                .links
                .npm
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| format!("https://www.npmjs.com/package/{}", pkg.name));
            PkgHit::new(
                "npm",
                "npm",
                pkg.name,
                pkg.description.unwrap_or_default().trim(),
                pkg_url,
            )
            .maybe_version(pkg.version.filter(|s| !s.trim().is_empty()))
            .maybe_repository(pkg.links.repository.filter(|s| !s.trim().is_empty()))
        })
        .collect())
}
