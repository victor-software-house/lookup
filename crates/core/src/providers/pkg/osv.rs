//! Open Source Vulnerabilities (`OSV.dev` v1) advisory lookup adapter
//! (`POST /v1/query`).

use std::time::{Duration, Instant};

use reqwest::Client;
use reqwest::header::{ACCEPT, CONTENT_TYPE};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use url::Url;

use super::{PkgAdvisory, PkgEcosystem, PkgHit, PkgQuery};
use crate::http::{build_index_client, read_bounded_utf8};

const MAX_OSV_BYTES: usize = 2 * 1024 * 1024;
const MAX_OSV_PAGES: usize = 5;

#[derive(Deserialize)]
struct OsvQueryResponse {
    #[serde(default)]
    vulns: Vec<OsvVuln>,
    #[serde(default)]
    next_page_token: Option<String>,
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

/// Diagnostic note prefix emitted when OSV pagination stops early due to an
/// error or timeout so the cache layer avoids storing error-truncated results.
pub(super) const OSV_PARTIAL_ERROR_PREFIX: &str = "osv pagination interrupted: ";

/// Output of one OSV query including an optional error-truncation note.
pub(super) struct OsvQueryOutput {
    pub(super) hits: Vec<PkgHit>,
    pub(super) partial_note: Option<String>,
}

fn build_osv_query_body(
    pkg_name: &str,
    ecosystem: PkgEcosystem,
    version: Option<&str>,
) -> Map<String, Value> {
    let mut body_obj = Map::new();
    body_obj.insert(
        "package".to_owned(),
        json!({
            "name": pkg_name,
            "ecosystem": ecosystem.osv_ecosystem(),
        }),
    );
    if let Some(ver) = version.map(str::trim).filter(|s| !s.is_empty()) {
        body_obj.insert("version".to_owned(), Value::String(ver.to_owned()));
    }
    body_obj
}

pub(super) async fn query_osv(
    base_url: &str,
    user_agent: &str,
    query: &PkgQuery,
) -> Result<OsvQueryOutput, String> {
    let Some(ecosystem) = query.ecosystem else {
        return Err("osv requires `--ecosystem`".to_owned());
    };
    let pkg_name = query.query.trim();
    let trimmed = base_url.trim().trim_end_matches('/');
    let url = Url::parse(&format!("{trimmed}/v1/query"))
        .map_err(|err| format!("invalid OSV URL: {err}"))?;
    let body_obj = build_osv_query_body(pkg_name, ecosystem, query.version.as_deref());

    let client = build_index_client(query.timeout, user_agent).map_err(|err| err.to_string())?;
    let deadline = Instant::now() + query.timeout;
    let mut advisories = Vec::new();
    let mut page_token: Option<String> = None;
    let mut has_more = false;
    let mut error_reason: Option<String> = None;

    for page_idx in 0..MAX_OSV_PAGES {
        let Some(remaining) = deadline
            .checked_duration_since(Instant::now())
            .filter(|dur| !dur.is_zero())
        else {
            error_reason = Some("request deadline exceeded".to_owned());
            has_more = true;
            break;
        };
        let parsed = match fetch_osv_page(
            &client,
            &url,
            &body_obj,
            page_token.take(),
            remaining,
            deadline,
        )
        .await
        {
            Ok(parsed) => parsed,
            Err(err) if advisories.is_empty() => return Err(err),
            Err(err) => {
                error_reason = Some(err);
                has_more = true;
                break;
            }
        };
        advisories.extend(parsed.vulns.into_iter().map(convert_osv_vuln));
        let next = parsed
            .next_page_token
            .map(|t| t.trim().to_owned())
            .filter(|t| !t.is_empty());
        match next {
            Some(tok) if page_idx + 1 < MAX_OSV_PAGES => page_token = Some(tok),
            Some(_) => {
                has_more = true;
                break;
            }
            None => break,
        }
    }

    if advisories.is_empty() {
        if has_more {
            return Err("OSV query incomplete: more pages remain".to_owned());
        }
        return Ok(OsvQueryOutput {
            hits: Vec::new(),
            partial_note: None,
        });
    }

    let description = if has_more {
        format!(
            "{} OSV advisory(ies) for {pkg_name} (more pages available)",
            advisories.len()
        )
    } else {
        format!("{} OSV advisory(ies) for {pkg_name}", advisories.len())
    };
    let canonical_url = advisories
        .first()
        .and_then(|adv| adv.url.clone())
        .unwrap_or_else(|| format!("https://osv.dev/list?q={pkg_name}"));
    Ok(OsvQueryOutput {
        hits: vec![
            PkgHit::new(
                "osv",
                ecosystem.as_str(),
                pkg_name,
                description,
                canonical_url,
            )
            .maybe_version(query.version.clone())
            .with_advisories(advisories),
        ],
        partial_note: error_reason.map(|reason| format!("{OSV_PARTIAL_ERROR_PREFIX}{reason}")),
    })
}

async fn fetch_osv_page(
    client: &Client,
    url: &Url,
    base_body: &Map<String, Value>,
    page_token: Option<String>,
    remaining: Duration,
    deadline: Instant,
) -> Result<OsvQueryResponse, String> {
    let mut req_obj = base_body.clone();
    if let Some(tok) = page_token {
        req_obj.insert("page_token".to_owned(), Value::String(tok));
    }
    let response = client
        .post(url.clone())
        .timeout(remaining)
        .header(ACCEPT, "application/json")
        .header(CONTENT_TYPE, "application/json")
        .body(Value::Object(req_obj).to_string())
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
    serde_json::from_str(&body).map_err(|err| format!("invalid OSV JSON: {err}"))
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
