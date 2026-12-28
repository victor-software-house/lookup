//! GitHub REST `X-RateLimit-*` and `Retry-After` header parsing and in-memory
//! per-`(host, resource)` tracking.

use std::collections::BTreeMap;
use std::sync::Mutex;

use reqwest::StatusCode;
use reqwest::header::HeaderMap;
use serde::{Deserialize, Serialize};

use crate::config::normalize_github_host;
use crate::http::parse_retry_after_raw;

/// Snapshot of GitHub REST rate-limit headers for one `(host, resource)`
/// bucket.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitHubRateLimit {
    /// Total quota in the current window (`x-ratelimit-limit`).
    pub limit: u64,
    /// Remaining requests in the current window (`x-ratelimit-remaining`).
    pub remaining: u64,
    /// Requests consumed in the current window (`x-ratelimit-used`).
    pub used: u64,
    /// Unix epoch seconds when the window resets (`x-ratelimit-reset`).
    pub reset_epoch: u64,
    /// Resource bucket (`core`, `search`, `code_search`, ...).
    pub resource: String,
    /// Optional `Retry-After` delay in seconds when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_after_secs: Option<u64>,
}

/// Thread-safe in-memory tracker of GitHub API rate-limit headers keyed by
/// `(host, resource)`.
#[derive(Debug, Default)]
pub struct GitHubRateLimitTracker {
    buckets: Mutex<BTreeMap<(String, String), GitHubRateLimit>>,
}

impl GitHubRateLimitTracker {
    /// Parses `x-ratelimit-*` and `retry-after` headers from a GitHub API
    /// response and records them under `(normalized_host, resource)`.
    pub fn record_headers(&self, host: &str, headers: &HeaderMap) -> Option<GitHubRateLimit> {
        let parsed = parse_rate_limit_headers(headers)?;
        let key = (normalize_github_host(host), parsed.resource.clone());
        if let Ok(mut guard) = self.buckets.lock() {
            guard.insert(key, parsed.clone());
        }
        Some(parsed)
    }

    /// Returns all recorded rate-limit buckets for `host`, keyed by resource
    /// name.
    #[must_use]
    pub fn snapshot(&self, host: &str) -> BTreeMap<String, GitHubRateLimit> {
        let normalized = normalize_github_host(host);
        let Ok(guard) = self.buckets.lock() else {
            return BTreeMap::new();
        };
        guard
            .iter()
            .filter(|((entry_host, _), _)| entry_host == &normalized)
            .map(|((_, resource), bucket)| (resource.clone(), bucket.clone()))
            .collect()
    }
}

/// Parses GitHub `x-ratelimit-*` and `retry-after` headers into a
/// [`GitHubRateLimit`] snapshot when rate-limit headers are present.
#[must_use]
pub fn parse_rate_limit_headers(headers: &HeaderMap) -> Option<GitHubRateLimit> {
    let limit = header_u64(headers, "x-ratelimit-limit");
    let remaining = header_u64(headers, "x-ratelimit-remaining");
    let reset_epoch = header_u64(headers, "x-ratelimit-reset");
    if limit.is_none() && remaining.is_none() && reset_epoch.is_none() {
        return None;
    }
    let used = header_u64(headers, "x-ratelimit-used").unwrap_or_else(|| {
        limit
            .zip(remaining)
            .map_or(0, |(lim, rem)| lim.saturating_sub(rem))
    });
    let resource = headers
        .get("x-ratelimit-resource")
        .and_then(|val| val.to_str().ok())
        .map(str::trim)
        .filter(|val| !val.is_empty())
        .unwrap_or("core")
        .to_owned();
    let retry_after_secs = parse_retry_after_header(headers);
    Some(GitHubRateLimit {
        limit: limit.unwrap_or(0),
        remaining: remaining.unwrap_or(0),
        used,
        reset_epoch: reset_epoch.unwrap_or(0),
        resource,
        retry_after_secs,
    })
}

fn header_u64(headers: &HeaderMap, name: &str) -> Option<u64> {
    headers
        .get(name)
        .and_then(|val| val.to_str().ok())
        .and_then(|raw| raw.trim().parse::<u64>().ok())
}

pub(super) fn parse_retry_after_header(headers: &HeaderMap) -> Option<u64> {
    parse_retry_after_raw(headers.get("retry-after")).map(|dur| dur.as_secs())
}

pub(super) fn is_rate_limited(status: StatusCode, bucket: Option<&GitHubRateLimit>) -> bool {
    status == StatusCode::TOO_MANY_REQUESTS
        || (status == StatusCode::FORBIDDEN && bucket.is_some_and(|info| info.remaining == 0))
}
