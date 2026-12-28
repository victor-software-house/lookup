//! Open Source Vulnerabilities (`OSV.dev` v1) advisory lookup adapter
//! (`POST /v1/query`).

use std::time::Instant;

use reqwest::header::{ACCEPT, CONTENT_TYPE};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use url::Url;

use super::{PkgAdvisory, PkgEcosystem, PkgHit, PkgQuery};
use crate::http::{build_index_client, read_bounded_utf8};

const MAX_OSV_BYTES: usize = 2 * 1024 * 1024;

#[derive(Deserialize)]
struct OsvQueryResponse {
    #[serde(default)]
    vulns: Vec<OsvVuln>,
}

#[derive(Deserialize)]
struct OsvVuln {
    id: String,
    summary: Option<String>,
    details: Option<String>,
    #[serde(default)]
    severity: Vec<OsvSeverity>,
    #[serde(default)]
    references: Vec<OsvReference>,
    #[serde(default)]
    affected: Vec<OsvAffected>,
}

#[derive(Deserialize)]
struct OsvSeverity {
    score: Option<String>,
}

#[derive(Deserialize)]
struct OsvReference {
    url: Option<String>,
}

#[derive(Deserialize)]
struct OsvAffected {
    #[serde(default)]
    ranges: Vec<OsvRange>,
}

#[derive(Deserialize)]
struct OsvRange {
    #[serde(default)]
    events: Vec<OsvEvent>,
}

#[derive(Deserialize)]
struct OsvEvent {
    fixed: Option<String>,
}

pub(super) async fn query_osv(
    base_url: &str,
    user_agent: &str,
    query: &PkgQuery,
) -> Result<Vec<PkgHit>, String> {
    let ecosystem = query.ecosystem.unwrap_or(PkgEcosystem::Cargo);
    let pkg_name = query.query.trim();
    let trimmed = base_url.trim().trim_end_matches('/');
    let url = Url::parse(&format!("{trimmed}/v1/query"))
        .map_err(|err| format!("invalid OSV URL: {err}"))?;

    let mut body_obj = Map::new();
    body_obj.insert(
        "package".to_owned(),
        json!({
            "name": pkg_name,
            "ecosystem": ecosystem.osv_ecosystem(),
        }),
    );
    if let Some(ver) = query
        .version
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        body_obj.insert("version".to_owned(), Value::String(ver.to_owned()));
    }

    let client = build_index_client(query.timeout, user_agent).map_err(|err| err.to_string())?;
    let deadline = Instant::now() + query.timeout;
    let response = client
        .post(url)
        .header(ACCEPT, "application/json")
        .header(CONTENT_TYPE, "application/json")
        .body(Value::Object(body_obj).to_string())
        .send()
        .await
        .map_err(|err| format!("request failed: {err}"))?;
    let status = response.status();
    let (body, _) = read_bounded_utf8(response, deadline, MAX_OSV_BYTES)
        .await
        .map_err(|err| format!("response read failed: {err}"))?;
    if !status.is_success() {
        return Err(format!("HTTP {}", status.as_u16()));
    }

    let parsed: OsvQueryResponse =
        serde_json::from_str(&body).map_err(|err| format!("invalid OSV JSON: {err}"))?;
    let limit = usize::try_from(query.limit).unwrap_or(10);
    let advisories: Vec<PkgAdvisory> = parsed
        .vulns
        .into_iter()
        .take(limit)
        .map(convert_osv_vuln)
        .collect();

    let description = if advisories.is_empty() {
        format!("0 known OSV advisories for {pkg_name}")
    } else {
        format!("{} OSV advisory(ies) for {pkg_name}", advisories.len())
    };
    let canonical_url = advisories
        .first()
        .and_then(|adv| adv.url.clone())
        .unwrap_or_else(|| format!("https://osv.dev/list?q={pkg_name}"));
    Ok(vec![
        PkgHit::new(
            "osv",
            ecosystem.as_str(),
            pkg_name,
            description,
            canonical_url,
        )
        .maybe_version(query.version.clone())
        .with_advisories(advisories),
    ])
}

fn convert_osv_vuln(vuln: OsvVuln) -> PkgAdvisory {
    let summary = vuln
        .summary
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            vuln.details
                .and_then(|d| d.lines().next().map(str::to_owned))
        })
        .unwrap_or_else(|| vuln.id.clone());
    let severity = vuln
        .severity
        .into_iter()
        .find_map(|s| s.score.filter(|v| !v.trim().is_empty()));
    let url = vuln
        .references
        .into_iter()
        .find_map(|r| r.url.filter(|u| !u.trim().is_empty()))
        .or_else(|| Some(format!("https://osv.dev/vulnerability/{}", vuln.id)));
    let fixed_in = vuln
        .affected
        .into_iter()
        .flat_map(|a| a.ranges)
        .flat_map(|r| r.events)
        .find_map(|e| e.fixed.filter(|f| !f.trim().is_empty()));
    PkgAdvisory {
        id: vuln.id,
        summary: summary.trim().to_owned(),
        severity,
        url,
        fixed_in,
    }
}
