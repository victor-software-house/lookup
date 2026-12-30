//! Free developer package registry and security advisory lookup (`lookup pkg`):
//! `crates.io`, `npm`, `pkg.go.dev`, `deps.dev` v3, and `OSV.dev` v1.

mod crates_io;
mod deps_dev;
mod npm;
mod osv;
mod pkg_go_dev;

use std::{collections::HashSet, str::FromStr, time::Duration};

use bok::{EnumStr, With};
use serde::{Deserialize, Serialize};
use thiserror::Error as ThisError;
use unixd::cache::{Cache, Error as CacheError, Key, Policy};

use self::osv::OSV_PARTIAL_ERROR_PREFIX;
use crate::{
    cache::{
        CACHE_SCHEMA_VERSION, CachePolicy, CacheSpec, CacheStatus, CacheableResult, CallTelemetry,
        cached_request,
    },
    config::{
        DEFAULT_CRATES_IO_URL, DEFAULT_DEPS_DEV_URL, DEFAULT_INDEX_LIMIT, DEFAULT_NPM_REGISTRY_URL,
        DEFAULT_OSV_URL, DEFAULT_PKG_GO_DEV_URL, MAX_INDEX_LIMIT, PkgConfig,
    },
    providers::{ParseProviderError, PkgProvider, ProviderSpec, provider_cache_part},
};

/// Package ecosystem identifier shared across registry, `deps.dev`, and `OSV`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, EnumStr)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[bok(rename_all = "lowercase", copy, trim, case_insensitive, no_from_str)]
#[serde(rename_all = "lowercase")]
pub enum PkgEcosystem {
    /// Rust / Cargo (`crates.io`).
    Cargo,
    /// JavaScript / TypeScript (`npm`).
    Npm,
    /// Python (`PyPI`).
    Pypi,
    /// Go modules (`pkg.go.dev`).
    Go,
    /// Java / JVM (`Maven`).
    Maven,
    /// .NET (`NuGet`).
    Nuget,
}

impl PkgEcosystem {
    /// `deps.dev` v3 system segment (`CARGO`, `NPM`, `PYPI`, `GO`, `MAVEN`,
    /// `NUGET`).
    #[must_use]
    pub const fn deps_dev_system(self) -> &'static str {
        match self {
            Self::Cargo => "CARGO",
            Self::Npm => "NPM",
            Self::Pypi => "PYPI",
            Self::Go => "GO",
            Self::Maven => "MAVEN",
            Self::Nuget => "NUGET",
        }
    }

    /// Canonical `OSV.dev` ecosystem name (`crates.io`, `npm`, `PyPI`, `Go`,
    /// `Maven`, `NuGet`).
    #[must_use]
    pub const fn osv_ecosystem(self) -> &'static str {
        match self {
            Self::Cargo => "crates.io",
            Self::Npm => "npm",
            Self::Pypi => "PyPI",
            Self::Go => "Go",
            Self::Maven => "Maven",
            Self::Nuget => "NuGet",
        }
    }

    /// Preferred primary [`PkgProvider`] for this ecosystem when walking.
    #[must_use]
    pub const fn primary_provider(self) -> PkgProvider {
        match self {
            Self::Cargo => PkgProvider::CratesIo,
            Self::Npm => PkgProvider::Npm,
            Self::Go => PkgProvider::PkgGoDev,
            Self::Pypi | Self::Maven | Self::Nuget => PkgProvider::DepsDev,
        }
    }
}

impl FromStr for PkgEcosystem {
    type Err = ParseProviderError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let normalized = s.trim().to_ascii_lowercase();
        match normalized.as_str() {
            "rust" | "crates" | "crates.io" | "crates-io" => return Ok(Self::Cargo),
            "python" => return Ok(Self::Pypi),
            "golang" => return Ok(Self::Go),
            _ => {}
        }
        Self::parse_str(&normalized).ok_or(ParseProviderError {
            command: "pkg --ecosystem",
            rejected: normalized,
            allowed: "cargo, npm, pypi, go, maven, nuget",
        })
    }
}

/// Parameters for one `lookup pkg` call.
#[derive(Clone, Debug, PartialEq, Eq, With)]
pub struct PkgQuery {
    /// Package name or registry search query.
    pub query: String,
    /// Optional target ecosystem (`cargo`, `npm`, `pypi`, `go`, `maven`,
    /// `nuget`).
    pub ecosystem: Option<PkgEcosystem>,
    /// Optional pinned package version (used by `deps-dev` and `osv`).
    pub version: Option<String>,
    /// Query security advisories (`osv`) instead of or alongside registry
    /// metadata.
    pub advisories: bool,
    /// Maximum hits to return (`1..=30`, default `10`).
    pub limit: u64,
    /// Per-provider HTTP timeout.
    pub timeout: Duration,
}

impl PkgQuery {
    /// Creates default package search parameters for `query`.
    #[must_use]
    pub fn new(query: impl Into<String>) -> Self {
        Self {
            query: query.into(),
            ecosystem: None,
            version: None,
            advisories: false,
            limit: DEFAULT_INDEX_LIMIT,
            timeout: Duration::from_secs(20),
        }
    }
}

/// One vulnerability advisory returned by `OSV.dev` or `deps.dev`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, With)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct PkgAdvisory {
    /// Canonical advisory identifier (for example `GHSA-...`, `RUSTSEC-...`, or
    /// `CVE-...`).
    pub id: String,
    /// Concise advisory summary.
    pub summary: String,
    /// Optional severity label or score.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub severity: Option<String>,
    /// Optional reference URL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Optional first fixed version reported by the advisory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fixed_in: Option<String>,
}

/// One structured package hit returned by `lookup pkg`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, With)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct PkgHit {
    /// Winning registry or advisory provider (`crates-io`, `npm`,
    /// `pkg-go-dev`, `deps-dev`, `osv`).
    pub provider: String,
    /// Package ecosystem label (`cargo`, `npm`, `pypi`, `go`, `maven`,
    /// `nuget`).
    pub ecosystem: String,
    /// Package or module name.
    pub name: String,
    /// Latest or requested version when reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// Concise package summary or description.
    pub description: String,
    /// Canonical package registry URL.
    pub url: String,
    /// Optional source repository URL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
    /// Optional SPDX license string.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub license: Option<String>,
    /// Optional total download counter when provided by the registry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub downloads: Option<u64>,
    /// Known security advisories associated with this package/version.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub advisories: Vec<PkgAdvisory>,
}

impl PkgHit {
    /// Constructs a [`PkgHit`] with required identity fields and empty
    /// optional metadata.
    #[must_use]
    pub fn new(
        provider: impl Into<String>,
        ecosystem: impl Into<String>,
        name: impl Into<String>,
        description: impl Into<String>,
        url: impl Into<String>,
    ) -> Self {
        Self {
            provider: provider.into(),
            ecosystem: ecosystem.into(),
            name: name.into(),
            version: None,
            description: description.into(),
            url: url.into(),
            repository: None,
            license: None,
            downloads: None,
            advisories: Vec::new(),
        }
    }
}

/// Structured result of `lookup pkg`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct PkgResult {
    /// Original package name or search query.
    pub query: String,
    /// Winning registry or advisory provider.
    pub method: String,
    /// Ranked package records.
    pub results: Vec<PkgHit>,
    /// Diagnostic notes (skipped registries, empty-hit fallthroughs, cache
    /// stale notices).
    pub notes: Vec<String>,
    /// Per-call cache, latency, and telemetry metadata.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub telemetry: Option<CallTelemetry>,
}

impl CacheableResult for PkgResult {
    fn push_note(&mut self, note: String) {
        self.notes.push(note);
    }

    fn apply_cache_outcome(&mut self, status: CacheStatus) {
        CallTelemetry::apply_cache_outcome(&mut self.telemetry, status);
    }

    fn is_partial(&self) -> bool {
        self.notes
            .iter()
            .any(|note| note.starts_with(OSV_PARTIAL_ERROR_PREFIX))
    }

    fn covers_partial(&self, partial: &Self) -> bool {
        let stale_ids: HashSet<&str> = self
            .results
            .iter()
            .flat_map(|hit| hit.advisories.iter().map(|adv| adv.id.as_str()))
            .collect();
        partial.results.iter().all(|hit| {
            hit.advisories
                .iter()
                .all(|adv| stale_ids.contains(adv.id.as_str()))
        })
    }
}

/// Base URLs for the five package/advisory providers (production defaults or
/// local test servers).
#[derive(Clone, Debug, PartialEq, Eq, With)]
pub struct PkgEndpoints {
    /// `crates.io` base URL.
    pub crates_io: String,
    /// `npm` registry base URL.
    pub npm: String,
    /// `pkg.go.dev` base URL.
    pub pkg_go_dev: String,
    /// `deps.dev` v3 API base URL.
    pub deps_dev: String,
    /// `OSV.dev` v1 API base URL.
    pub osv: String,
}

impl Default for PkgEndpoints {
    fn default() -> Self {
        Self {
            crates_io: DEFAULT_CRATES_IO_URL.to_owned(),
            npm: DEFAULT_NPM_REGISTRY_URL.to_owned(),
            pkg_go_dev: DEFAULT_PKG_GO_DEV_URL.to_owned(),
            deps_dev: DEFAULT_DEPS_DEV_URL.to_owned(),
            osv: DEFAULT_OSV_URL.to_owned(),
        }
    }
}

impl PkgEndpoints {
    /// Derives runtime endpoints from `[pkg]` configuration.
    #[must_use]
    pub fn from_config(cfg: &PkgConfig) -> Self {
        cfg.endpoints.clone()
    }

    fn cache_fingerprint(&self) -> String {
        [
            self.crates_io.as_str(),
            self.npm.as_str(),
            self.pkg_go_dev.as_str(),
            self.deps_dev.as_str(),
            self.osv.as_str(),
        ]
        .join("|")
    }
}

/// Structured error returned by `lookup pkg`.
#[derive(Debug, ThisError)]
pub enum PkgError {
    /// Empty or whitespace-only package query.
    #[error("package query must not be empty")]
    EmptyQuery,
    /// Limit outside `1..=30`.
    #[error("package limit {limit} must be between 1 and {max}")]
    InvalidLimit {
        /// Requested limit.
        limit: u64,
        /// Maximum permitted limit.
        max: u64,
    },
    /// Every candidate provider was skipped or failed.
    #[error("{detail}")]
    Failed {
        /// Final diagnostic message.
        detail: String,
    },
}

impl PkgError {
    /// Returns `true` when stale-if-error cache fallback should serve an older
    /// entry.
    #[must_use]
    pub const fn is_failed(&self) -> bool {
        matches!(self, Self::Failed { detail: _ })
    }
}

/// Computes the deterministic `unixd-cache` key for one `lookup pkg` call.
///
/// # Errors
///
/// Returns [`CacheError`] if `unixd-cache` key hashing fails.
pub fn pkg_cache_key(
    request: &PkgQuery,
    order: &[PkgProvider],
    only: Option<PkgProvider>,
    endpoints: &PkgEndpoints,
) -> Result<Key, CacheError> {
    let provider_part = provider_cache_part(order, only);
    let eco = request.ecosystem.map_or("", PkgEcosystem::as_str);
    let ver = request.version.as_deref().unwrap_or("");
    let adv = if request.advisories { "1" } else { "0" };
    let key = Key::builder("pkg")
        .part("schema", CACHE_SCHEMA_VERSION.to_string())?
        .part("provider", provider_part)?
        .part("endpoints", endpoints.cache_fingerprint())?
        .part("ecosystem", eco)?
        .part("version", ver)?
        .part("advisories", adv)?
        .part("limit", request.limit.to_string())?
        .part("query", request.query.trim())?
        .build();
    Ok(key)
}

/// Context bundled for one `lookup pkg` execution.
#[derive(Clone, Debug)]
pub struct PkgRunContext<'a> {
    /// Ordered providers to walk when [`Self::only`] is `None`.
    pub order: &'a [PkgProvider],
    /// Optional single explicit provider (disables fallback).
    pub only: Option<PkgProvider>,
    /// Effective HTTP `User-Agent` header value.
    pub user_agent: &'a str,
    /// Package registry base URLs.
    pub endpoints: &'a PkgEndpoints,
}

/// Runs `lookup pkg` through `unixd-cache` with stale-if-error fallback.
///
/// # Errors
///
/// Returns [`PkgError`] on invalid input or when every candidate provider
/// fails.
pub async fn run_pkg_search_cached(
    cache: &Cache,
    request: &PkgQuery,
    policy: CachePolicy,
    ttl: Policy,
    ctx: &PkgRunContext<'_>,
) -> Result<PkgResult, PkgError> {
    cached_request(
        CacheSpec {
            cache,
            policy,
            ttl,
            stale_note: "served stale cache entry after package lookup failure",
        },
        pkg_cache_key(request, ctx.order, ctx.only, ctx.endpoints),
        PkgError::is_failed,
        || run_pkg_search(request, ctx),
    )
    .await
}

/// Runs `lookup pkg` directly without reading or writing the disk cache.
///
/// # Errors
///
/// Returns [`PkgError`] on empty query, invalid limit, or when every candidate
/// provider fails.
pub async fn run_pkg_search(
    request: &PkgQuery,
    ctx: &PkgRunContext<'_>,
) -> Result<PkgResult, PkgError> {
    (!request.query.trim().is_empty())
        .then_some(())
        .ok_or(PkgError::EmptyQuery)?;
    (1..=MAX_INDEX_LIMIT)
        .contains(&request.limit)
        .then_some(())
        .ok_or(PkgError::InvalidLimit {
            limit: request.limit,
            max: MAX_INDEX_LIMIT,
        })?;

    if let Some(provider) = ctx.only {
        let (hits, partial_note) = run_single_pkg_provider(provider, request, ctx)
            .await
            .map_err(|detail| PkgError::Failed {
                detail: format!("{}: {detail}", provider.name()),
            })?;
        let mut notes = Vec::new();
        if let Some(note) = partial_note {
            notes.push(note);
        }
        return Ok(PkgResult {
            query: request.query.clone(),
            method: provider.name().to_owned(),
            results: hits,
            notes,
            telemetry: None,
        });
    }

    let walk = build_effective_order(request, ctx.order);
    let mut notes = Vec::new();
    let mut last_error: Option<String> = None;
    let mut empty_success: Option<PkgProvider> = None;

    for provider in walk {
        match run_single_pkg_provider(provider, request, ctx).await {
            Ok((hits, partial_note)) if !hits.is_empty() => {
                if let Some(note) = partial_note {
                    notes.push(note);
                }
                return Ok(PkgResult {
                    query: request.query.clone(),
                    method: provider.name().to_owned(),
                    results: hits,
                    notes,
                    telemetry: None,
                });
            }
            Ok(_) => {
                if empty_success.is_none() {
                    empty_success = Some(provider);
                }
                notes.push(format!("skipped {}: returned 0 matches", provider.name()));
            }
            Err(err) => {
                notes.push(format!("skipped {}: {err}", provider.name()));
                last_error = Some(format!("{}: {err}", provider.name()));
            }
        }
    }

    if let Some(provider) = empty_success {
        return Ok(PkgResult {
            query: request.query.clone(),
            method: provider.name().to_owned(),
            results: Vec::new(),
            notes,
            telemetry: None,
        });
    }

    Err(PkgError::Failed {
        detail: last_error.unwrap_or_else(|| "no package providers configured".to_owned()),
    })
}

fn build_effective_order(request: &PkgQuery, configured: &[PkgProvider]) -> Vec<PkgProvider> {
    if request.advisories {
        let mut order = vec![PkgProvider::Osv, PkgProvider::DepsDev];
        for &provider in configured {
            if !order.contains(&provider) {
                order.push(provider);
            }
        }
        return order;
    }
    let Some(eco) = request.ecosystem else {
        return configured.to_vec();
    };
    let primary = eco.primary_provider();
    let mut order = Vec::with_capacity(3);
    order.push(primary);
    if primary != PkgProvider::DepsDev {
        order.push(PkgProvider::DepsDev);
    }
    order.push(PkgProvider::Osv);
    order
}

async fn run_single_pkg_provider(
    provider: PkgProvider,
    request: &PkgQuery,
    ctx: &PkgRunContext<'_>,
) -> Result<(Vec<PkgHit>, Option<String>), String> {
    match provider {
        PkgProvider::CratesIo => {
            let hits =
                crates_io::search_crates_io(&ctx.endpoints.crates_io, ctx.user_agent, request)
                    .await?;
            Ok((hits, None))
        }
        PkgProvider::Npm => {
            let hits = npm::search_npm(&ctx.endpoints.npm, ctx.user_agent, request).await?;
            Ok((hits, None))
        }
        PkgProvider::PkgGoDev => {
            let hits =
                pkg_go_dev::search_pkg_go_dev(&ctx.endpoints.pkg_go_dev, ctx.user_agent, request)
                    .await?;
            Ok((hits, None))
        }
        PkgProvider::DepsDev => {
            let hits =
                deps_dev::lookup_deps_dev(&ctx.endpoints.deps_dev, ctx.user_agent, request).await?;
            Ok((hits, None))
        }
        PkgProvider::Osv => {
            let out = osv::query_osv(&ctx.endpoints.osv, ctx.user_agent, request).await?;
            Ok((out.hits, out.partial_note))
        }
    }
}
