//! `lookup docs` subcommand arguments and dispatch.

use std::time::Duration;

use anyhow::Result;
use ctl_core::prelude::*;
use lookup_core::{
    client::DocsCallOptions,
    config::{Config, DocsProvider, MAX_INDEX_LIMIT},
    docs::{AlexandriaDocTool, DocsQuery},
};

use super::{DaemonRouting, ExecutionArgs, build_sdk_client, command_error, run_async};
use crate::output::DocsOutput;

/// Arguments for `lookup docs`.
#[derive(Debug, Args)]
pub struct DocsArgs {
    /// Library name, Rust crate name, Context7 ID (`/org/lib`), or GitHub
    /// repository (`owner/repo`).
    pub query: String,
    /// Optional symbol, API, or question focus within the documentation.
    #[arg(long)]
    pub topic: Option<String>,
    /// Optional pinned library or crate version (defaults to `latest`).
    #[arg(long)]
    pub version: Option<String>,
    /// Execute a catalogued Firecrawl Alexandria tool via `POST /scrape`
    /// (`devdocs`, `docs-rs`, `pkg-go-dev`, `github-releases`; implies
    /// `--provider alexandria`).
    #[arg(long = "alexandria-tool")]
    pub alexandria_tool: Option<AlexandriaDocTool>,
    /// Maximum hits to return (1 to 30; defaults to `[docs].default_limit`).
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..=MAX_INDEX_LIMIT))]
    pub limit: Option<u64>,
    /// Run one explicit documentation provider (`context7`, `docs-rs`,
    /// `deepwiki`, `alexandria`) with no fallback.
    #[arg(long)]
    pub provider: Option<DocsProvider>,
    /// Request timeout in seconds (1 to 45; defaults to `[http].timeout`).
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..=45))]
    pub timeout: Option<u64>,
    /// Shared paid-mode and cache flags.
    #[command(flatten)]
    pub exec: ExecutionArgs,
}

pub(super) fn run_docs_cmd(args: &DocsArgs, config: &Config) -> Result<DocsOutput> {
    let client = build_sdk_client(config, DaemonRouting::Direct)?;
    let query = DocsQuery::new(args.query.clone())
        .maybe_topic(args.topic.clone())
        .maybe_version(args.version.clone())
        .maybe_alexandria_tool(args.alexandria_tool)
        .with_limit(args.limit.unwrap_or(config.docs.default_limit))
        .with_timeout(
            args.timeout
                .map_or(config.http.timeout, Duration::from_secs),
        );
    let opts = DocsCallOptions {
        query,
        provider: args.provider,
        paid: args.exec.paid_mode(),
        cache_policy: args.exec.cache_policy(),
    };
    let result = run_async(async {
        client
            .docs(opts)
            .await
            .map_err(|err| command_error("docs_failed".to_owned(), err.to_string()))
    })?;
    Ok(DocsOutput::from(result))
}
