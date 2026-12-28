//! `lookup code` subcommand arguments and dispatch.

use std::time::Duration;

use anyhow::Result;
use ctl_core::prelude::*;
use lookup_core::client::CodeCallOptions;
use lookup_core::code::{CodeQuery, CodeSearchScope};
use lookup_core::config::{CodeProvider, Config, MAX_CODE_LIMIT};

use super::{DaemonRouting, ExecutionArgs, build_sdk_client, command_error, run_async};
use crate::output::CodeOutput;

/// Arguments for `lookup code`.
#[derive(Debug, Args)]
pub struct CodeArgs {
    /// Code pattern or query text.
    pub query: String,
    /// Search target scope (`code`, `repos`, `issues`, `commits`).
    #[arg(long = "kind", default_value = "code")]
    pub scope: CodeSearchScope,
    /// Restrict results by language (for example `Rust`, `TypeScript`).
    #[arg(long)]
    pub lang: Option<String>,
    /// Restrict results to one repository (`owner/repo`).
    #[arg(long)]
    pub repo: Option<String>,
    /// Restrict results to one organization or group.
    #[arg(long)]
    pub org: Option<String>,
    /// Restrict results by file path pattern.
    #[arg(long)]
    pub path: Option<String>,
    /// Interpret query as a regular expression (`grep-app`, `sourcegraph`,
    /// `gitlab`).
    #[arg(long)]
    pub regex: bool,
    /// Enforce case-sensitive matching where supported.
    #[arg(long)]
    pub case_sensitive: bool,
    /// Match whole words only where supported.
    #[arg(long)]
    pub whole_word: bool,
    /// Maximum hits to return (1 to 30; defaults to `[code].default_limit`).
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..=MAX_CODE_LIMIT))]
    pub limit: Option<u64>,
    /// Run one explicit code search provider (`grep-app`, `github`,
    /// `sourcegraph`, `gitlab`, `firecrawl`) with no fallback.
    #[arg(long)]
    pub provider: Option<CodeProvider>,
    /// Request timeout in seconds (1 to 45; defaults to `[http].timeout`).
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..=45))]
    pub timeout: Option<u64>,
    /// Shared paid-mode and cache flags.
    #[command(flatten)]
    pub exec: ExecutionArgs,
}

pub(super) fn run_code_cmd(args: &CodeArgs, config: &Config) -> Result<CodeOutput> {
    let client = build_sdk_client(config, DaemonRouting::Direct)?;
    let mut query = CodeQuery::new(args.query.clone())
        .with_scope(args.scope)
        .maybe_language(args.lang.clone())
        .maybe_repo(args.repo.clone())
        .maybe_org(args.org.clone())
        .maybe_path(args.path.clone())
        .with_limit(args.limit.unwrap_or(config.code.default_limit))
        .with_timeout(
            args.timeout
                .map_or(config.http.timeout, Duration::from_secs),
        );
    query.regex = args.regex;
    query.case_sensitive = args.case_sensitive;
    query.whole_word = args.whole_word;
    let opts = CodeCallOptions {
        query,
        provider: args.provider,
        paid: args.exec.paid_mode(),
        cache_policy: args.exec.cache_policy(),
    };
    let result = run_async(async {
        client
            .code(opts)
            .await
            .map_err(|err| command_error("code_failed".to_owned(), err.to_string()))
    })?;
    Ok(CodeOutput::from(result))
}
