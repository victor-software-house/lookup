//! Google Open Source Insights (`deps.dev` v3) package and version metadata
//! adapter.

use std::time::Instant;

use reqwest::header::ACCEPT;
use serde::Deserialize;
use url::Url;
use url::form_urlencoded::byte_serialize;

use super::{PkgAdvisory, PkgHit, PkgQuery};
use crate::http::{build_index_client, read_bounded_utf8};

const MAX_DEPS_DEV_BYTES: usize = 2 * 1024 * 1024;

#[derive(Deserialize)]
struct DepsDevPackage {
    #[serde(default)]
    versions: Vec<DepsDevVersionSummary>,
}

#[derive(Deserialize)]
struct DepsDevVersionSummary {
    #[serde(rename = "versionKey")]
    version_key: DepsDevVersionKey,
    #[serde(default, rename = "isDefault")]
    is_default: bool,
}

#[derive(Deserialize)]
struct DepsDevVersionKey {
    version: String,
}

#[derive(Deserialize)]
struct DepsDevVersionDetail {
    #[serde(default)]
    licenses: Vec<String>,
    #[serde(default, rename = "advisoryKeys")]
    advisory_keys: Vec<DepsDevAdvisoryKey>,
    #[serde(default)]
    links: Vec<DepsDevLink>,
}

#[derive(Deserialize)]
struct DepsDevAdvisoryKey {
    id: String,
}

#[derive(Deserialize)]
struct DepsDevLink {
    label: String,
    url: String,
}

pub(super) async fn lookup_deps_dev(
    base_url: &str,
    user_agent: &str,
    query: &PkgQuery,
) -> Result<Vec<PkgHit>, String> {
    let Some(ecosystem) = query.ecosystem else {
        return Err("deps-dev requires `--ecosystem`".to_owned());
    };
    let system = ecosystem.deps_dev_system();
    let pkg_name = query.query.trim();
    let encoded_name: String = byte_serialize(pkg_name.as_bytes()).collect();
    let trimmed = base_url.trim().trim_end_matches('/');

    let client = build_index_client(query.timeout, user_agent).map_err(|err| err.to_string())?;
    let deadline = Instant::now() + query.timeout;

    let version = if let Some(ver) = query
        .version
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        ver.to_owned()
    } else {
        let pkg_url = Url::parse(&format!(
            "{trimmed}/v3/systems/{system}/packages/{encoded_name}"
        ))
        .map_err(|err| format!("invalid deps.dev package URL: {err}"))?;
        let pkg_body = fetch_json_text(&client, pkg_url, deadline).await?;
        let parsed: DepsDevPackage = serde_json::from_str(&pkg_body)
            .map_err(|err| format!("invalid deps.dev package JSON: {err}"))?;
        parsed
            .versions
            .iter()
            .find(|v| v.is_default)
            .or_else(|| parsed.versions.last())
            .map(|v| v.version_key.version.clone())
            .ok_or_else(|| format!("deps.dev found no versions for `{pkg_name}`"))?
    };

    let encoded_ver: String = byte_serialize(version.as_bytes()).collect();
    let ver_url = Url::parse(&format!(
        "{trimmed}/v3/systems/{system}/packages/{encoded_name}/versions/{encoded_ver}"
    ))
    .map_err(|err| format!("invalid deps.dev version URL: {err}"))?;
    let ver_body = fetch_json_text(&client, ver_url, deadline).await?;
    let detail: DepsDevVersionDetail = serde_json::from_str(&ver_body)
        .map_err(|err| format!("invalid deps.dev version JSON: {err}"))?;

    let license = (!detail.licenses.is_empty()).then(|| detail.licenses.join(", "));
    let repository = detail
        .links
        .iter()
        .find(|l| l.label.eq_ignore_ascii_case("SOURCE_REPO"))
        .or_else(|| detail.links.first())
        .map(|l| l.url.clone());
    let advisories: Vec<PkgAdvisory> = detail
        .advisory_keys
        .into_iter()
        .map(|k| {
            let url = format!("https://osv.dev/vulnerability/{}", k.id);
            PkgAdvisory {
                id: k.id,
                summary: "Reported by deps.dev".to_owned(),
                severity: None,
                url: Some(url),
                fixed_in: None,
            }
        })
        .collect();
    let canonical_url = format!(
        "https://deps.dev/{}/{encoded_name}/{encoded_ver}",
        ecosystem.as_str()
    );
    let description = format!(
        "deps.dev metadata for {pkg_name}@{version} ({} advisories)",
        advisories.len()
    );

    Ok(vec![
        PkgHit::new(
            "deps-dev",
            ecosystem.as_str(),
            pkg_name,
            description,
            canonical_url,
        )
        .with_version(version)
        .maybe_repository(repository)
        .maybe_license(license)
        .with_advisories(advisories),
    ])
}

async fn fetch_json_text(
    client: &reqwest::Client,
    url: Url,
    deadline: Instant,
) -> Result<String, String> {
    let response = client
        .get(url)
        .header(ACCEPT, "application/json")
        .send()
        .await
        .map_err(|err| format!("request failed: {err}"))?;
    let status = response.status();
    let (body, _) = read_bounded_utf8(response, deadline, MAX_DEPS_DEV_BYTES)
        .await
        .map_err(|err| format!("response read failed: {err}"))?;
    if !status.is_success() {
        return Err(format!("HTTP {}", status.as_u16()));
    }
    Ok(body)
}
