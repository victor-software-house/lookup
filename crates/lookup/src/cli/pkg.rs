//! `lookup pkg` subcommand arguments and dispatch.

use std::time::Duration;

use anyhow::Result;
use ctl_core::prelude::*;
use lookup_core::cache::CachePolicy;
use lookup_core::client::PkgCallOptions;
use lookup_core::config::{Config, MAX_INDEX_LIMIT, PkgProvider};
use lookup_core::pkg::{PkgEcosystem, PkgQuery};

use super::{DaemonRouting, build_sdk_client, command_error, run_async};
use crate::output::PkgOutput;

/// Arguments for `lookup pkg`.
#[derive(Debug, Args)]
pub struct PkgArgs {
    /// Package name or registry search query.
    pub query: String,
    /// Target ecosystem (`cargo`, `npm`, `pypi`, `go`, `maven`, `nuget`).
    #[arg(long)]
    pub ecosystem: Option<PkgEcosystem>,
    /// Optional pinned package version (used by `deps-dev` and `osv`).
    #[arg(long)]
    pub version: Option<String>,
    /// Prioritize security advisory lookup (`osv`, `deps-dev`).
    #[arg(long)]
    pub advisories: bool,
    /// Maximum hits to return (1 to 30; defaults to `[pkg].default_limit`).
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..=MAX_INDEX_LIMIT))]
    pub limit: Option<u64>,
    /// Run one explicit package provider (`crates-io`, `npm`, `pkg-go-dev`,
    /// `deps-dev`, `osv`) with no fallback.
    #[arg(long)]
    pub provider: Option<PkgProvider>,
    /// Request timeout in seconds (1 to 45; defaults to `[http].timeout`).
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..=45))]
    pub timeout: Option<u64>,
    /// Skip reading and writing the local cache.
    #[arg(long)]
    pub no_cache: bool,
    /// Bypass fresh cached entries and write the refreshed result.
    #[arg(long)]
    pub refresh: bool,
}

pub(super) fn run_pkg_cmd(args: &PkgArgs, config: &Config) -> Result<PkgOutput> {
    let client = build_sdk_client(config, DaemonRouting::Direct)?;
    let mut query = PkgQuery::new(args.query.clone())
        .maybe_ecosystem(args.ecosystem)
        .maybe_version(args.version.clone())
        .with_limit(args.limit.unwrap_or(config.pkg.default_limit))
        .with_timeout(
            args.timeout
                .map_or(config.http.timeout, Duration::from_secs),
        );
    query.advisories = args.advisories;
    let cache_policy = match (args.no_cache, args.refresh) {
        (true, _) => CachePolicy::Bypass,
        (false, true) => CachePolicy::Refresh,
        (false, false) => CachePolicy::Normal,
    };
    let opts = PkgCallOptions {
        query,
        provider: args.provider,
        cache_policy,
    };
    let result = run_async(async {
        client
            .pkg(opts)
            .await
            .map_err(|err| command_error("pkg_failed".to_owned(), err.to_string()))
    })?;
    Ok(PkgOutput::from(result))
}
