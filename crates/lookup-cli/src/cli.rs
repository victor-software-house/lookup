//! Clap parser and `ctl-core` `App` entry point for `lookup`.

use std::ffi::OsString;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Error, Result};
use ctl_core::prelude::*;
use tokio::runtime::Builder;
use unixd::os::shutdown::Shutdown;
use unixd::protocol::Lifecycle;
use unixd::tokio::AsyncRpcError;

use crate::answer::{AnswerEndpoints, AnswerQuery, answer_cached, run_answer};
use crate::cache::{CachePolicy, PaidMode, fetch_cached_with_paid, open_cache, resolve_cache_root};
use crate::config::{
    AnswerProvider, Config, ExaSearchMode, PaidFetchProvider, SearchProvider, load_config,
};
use crate::daemon::{
    DaemonBind, DaemonFetchError, DaemonRequest, default_socket_path, install_service,
    serve_daemon_with_order, try_daemon_fetch, uninstall_service,
};
use crate::fetch::{FetchError, FetchOptions};
use crate::format::formats;
use crate::http::build_fetch_client;
use crate::output::{
    AnswerOutput, CachePathOutput, CachePruneOutput, CommandOutput, FetchOutput, SearchOutput,
    StatusOutput,
};
use crate::paid_fetch::{PaidEndpoints, PaidFetchOptions, PaidKeys, fetch_with_paid};
use crate::search::{SearchEndpoints, SearchError, SearchQuery, run_search, search_cached};

/// Command-line interface for `lookup`.
#[derive(Debug, Parser)]
#[command(
    name = "lookup",
    version,
    about = "Search, fetch, scrape, and synthesize web content, trying free sources first",
    env_prefix = "LOOKUP"
)]
pub struct Cli {
    /// Shared output flags (`--format`, `--json`, `--color`, `--no-color`,
    /// `--quiet`).
    #[command(flatten)]
    pub output: OutputArgs,
    /// Optional YAML configuration file path (overrides `LOOKUP_CONFIG`).
    #[arg(long, global = true)]
    pub config: Option<PathBuf>,
    /// Subcommand to execute.
    #[command(subcommand)]
    pub command: Command,
}

/// Top-level `lookup` subcommands.
#[derive(Debug, Subcommand)]
pub enum Command {
    /// Fetch a URL through the free source order (steps 0 to 7), then optional
    /// paid fallbacks.
    Fetch(FetchArgs),
    /// Search the web (default order: Exa `lite`, Perplexity `fast`,
    /// `DuckDuckGo` HTML).
    Search(SearchArgs),
    /// Synthesize a cited web answer (default order: Perplexity Agent, Exa
    /// `/answer`).
    Answer(AnswerArgs),
    /// Inspect or clean the on-disk `unixd-cache` store.
    Cache {
        /// Cache action.
        #[command(subcommand)]
        action: CacheAction,
    },
    /// Run or install the optional socket-activated `unixd` daemon.
    Daemon {
        /// Daemon action.
        #[command(subcommand)]
        action: DaemonAction,
    },
}

/// Arguments for `lookup fetch`.
#[derive(Debug, Args)]
pub struct FetchArgs {
    /// URL to fetch (adds `https://` when omitted).
    pub url: String,
    /// Request timeout in seconds (1 to 45).
    #[arg(long, default_value_t = 20, value_parser = clap::value_parser!(u64).range(1..=45))]
    pub timeout: u64,
    /// Disable paid fallback steps.
    #[arg(long)]
    pub no_paid: bool,
    /// Run one explicit paid fetch provider (`exa`, `perplexity`, `firecrawl`)
    /// with no fallback.
    #[arg(long)]
    pub provider: Option<PaidFetchProvider>,
    /// Skip reading and writing the local cache.
    #[arg(long)]
    pub no_cache: bool,
    /// Bypass fresh cached entries and write the refreshed result.
    #[arg(long)]
    pub refresh: bool,
}

/// Arguments for `lookup search`.
#[derive(Debug, Args)]
pub struct SearchArgs {
    /// Search query text.
    pub query: String,
    /// Maximum number of hits to return (1 to 20).
    #[arg(long, default_value_t = 10, value_parser = clap::value_parser!(u64).range(1..=20))]
    pub limit: u64,
    /// Restrict results to one or more domains.
    #[arg(long = "include-domain")]
    pub include_domains: Vec<String>,
    /// Exclude results from one or more domains.
    #[arg(long = "exclude-domain")]
    pub exclude_domains: Vec<String>,
    /// Inclusive lower bound on publication date (`YYYY-MM-DD`).
    #[arg(long)]
    pub since: Option<String>,
    /// Exa search type (`lite`, `auto`, `deep`), overriding `search.exa.mode`.
    #[arg(long = "type")]
    pub search_type: Option<ExaSearchMode>,
    /// Attach an Exa Decisions yes/no question (`QUESTION` or `NAME=QUESTION`,
    /// repeatable; Exa only).
    #[arg(long = "decision")]
    pub decisions: Vec<String>,
    /// Run one explicit search provider (`exa`, `perplexity`, `duckduckgo`)
    /// with no fallback.
    #[arg(long)]
    pub provider: Option<SearchProvider>,
    /// Request timeout in seconds (1 to 45).
    #[arg(long, default_value_t = 20, value_parser = clap::value_parser!(u64).range(1..=45))]
    pub timeout: u64,
    /// Disable paid search providers (leaves `duckduckgo` only).
    #[arg(long)]
    pub no_paid: bool,
    /// Skip reading and writing the local cache.
    #[arg(long)]
    pub no_cache: bool,
    /// Bypass fresh cached entries and write the refreshed result.
    #[arg(long)]
    pub refresh: bool,
}

/// Arguments for `lookup answer`.
#[derive(Debug, Args)]
pub struct AnswerArgs {
    /// Natural-language question to answer with web citations.
    pub question: String,
    /// Run one explicit answer provider (`perplexity`, `exa`) with no fallback.
    #[arg(long)]
    pub provider: Option<AnswerProvider>,
    /// Request timeout in seconds (1 to 60).
    #[arg(long, default_value_t = 30, value_parser = clap::value_parser!(u64).range(1..=60))]
    pub timeout: u64,
    /// Disable paid providers.
    #[arg(long)]
    pub no_paid: bool,
    /// Skip reading and writing the local cache.
    #[arg(long)]
    pub no_cache: bool,
    /// Bypass fresh cached entries and write the refreshed result.
    #[arg(long)]
    pub refresh: bool,
}

/// Subcommands under `lookup cache`.
#[derive(Debug, Subcommand)]
pub enum CacheAction {
    /// Print the cache root path and current entry count and size.
    Path,
    /// Remove expired, unused, and over-cap cache entries.
    Prune,
    /// Remove every entry from the local cache.
    Clear,
}

/// Subcommands under `lookup daemon`.
#[derive(Debug, Subcommand)]
pub enum DaemonAction {
    /// Serve `lookup` RPC requests over a per-user Unix socket.
    Serve {
        /// Adopt a socket-activated listener from `launchd` or `systemd
        /// --user`.
        #[arg(long)]
        activated: bool,
        /// Explicit Unix socket path when running in managed mode.
        #[arg(long)]
        socket: Option<PathBuf>,
    },
    /// Install the user service unit (`launchd` or `systemd --user`).
    Install,
    /// Remove the user service unit.
    Uninstall,
}

/// Runs `lookup` against process arguments.
pub fn run() -> ExitCode {
    build_app().run(dispatch)
}

/// Runs `lookup` against explicit arguments (for integration tests).
pub fn run_from<I, T>(args: I) -> ExitCode
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    build_app().run_from(args, dispatch)
}

fn build_app() -> App<Cli> {
    App::<Cli>::new("lookup")
        .formats(formats())
        .view(|cli| cli.output.view())
}

fn dispatch(cli: Cli) -> Result<CommandOutput> {
    let config = load_config(cli.config.as_deref())
        .map_err(|err| command_error("invalid_config".to_owned(), err.to_string()))?;
    match cli.command {
        Command::Fetch(args) => run_fetch_cmd(&args, &config).map(CommandOutput::Fetch),
        Command::Search(args) => run_search_cmd(&args, &config).map(CommandOutput::Search),
        Command::Answer(args) => run_answer_cmd(&args, &config).map(CommandOutput::Answer),
        Command::Cache { action } => run_cache(&action),
        Command::Daemon { action } => run_daemon(&action, &config),
    }
}

fn resolve_policy(no_cache: bool, refresh: bool) -> CachePolicy {
    if no_cache {
        CachePolicy::Bypass
    } else if refresh {
        CachePolicy::Refresh
    } else {
        CachePolicy::Normal
    }
}

fn resolve_paid(no_paid: bool) -> PaidMode {
    if no_paid {
        PaidMode::Disabled
    } else {
        PaidMode::Allowed
    }
}

fn run_fetch_cmd(args: &FetchArgs, config: &Config) -> Result<FetchOutput> {
    let runtime = Builder::new_multi_thread().enable_all().build()?;
    let options = FetchOptions {
        timeout: Duration::from_secs(args.timeout),
        ..FetchOptions::default()
    };
    let paid = resolve_paid(args.no_paid);
    let policy = resolve_policy(args.no_cache, args.refresh);

    let result = runtime.block_on(async {
        if policy != CachePolicy::Bypass {
            let socket = default_socket_path();
            let req = DaemonRequest {
                url: args.url.clone(),
                timeout_secs: args.timeout,
                no_paid: args.no_paid,
                refresh: args.refresh,
                provider: args.provider.map(|p| p.as_str().to_owned()),
                paid_order: config.fetch.paid.clone(),
            };
            let outcome = try_daemon_fetch(&socket, &req).await;
            if let Ok(Some(hit)) = outcome {
                return Ok(hit);
            }
            if let Err(AsyncRpcError::Remote(fault)) = outcome {
                return Err(command_error(fault.code, fault.message));
            }
        }

        let free_client = build_fetch_client()
            .map_err(|err| map_fetch_error(&FetchError::ClientInit(err), paid))?;
        let keys = PaidKeys::from_env();
        let endpoints = PaidEndpoints::default();
        let paid_opts = PaidFetchOptions {
            order: &config.fetch.paid,
            only: args.provider,
            paid,
            keys: &keys,
            endpoints: &endpoints,
        };

        if policy != CachePolicy::Bypass
            && let Some(root) = resolve_cache_root()
            && let Ok(cache) = open_cache(&root)
        {
            return fetch_cached_with_paid(
                &free_client,
                &cache,
                &args.url,
                &options,
                policy,
                &paid_opts,
            )
            .await
            .map_err(|error| map_fetch_error(&error, paid));
        }

        fetch_with_paid(&free_client, &args.url, &options, &paid_opts)
            .await
            .map_err(|error| map_fetch_error(&error, paid))
    })?;
    Ok(FetchOutput::from(result))
}

fn run_search_cmd(args: &SearchArgs, config: &Config) -> Result<SearchOutput> {
    let runtime = Builder::new_multi_thread().enable_all().build()?;
    let paid = resolve_paid(args.no_paid);
    let policy = resolve_policy(args.no_cache, args.refresh);
    let request = SearchQuery {
        query: args.query.clone(),
        limit: args.limit,
        include_domains: args.include_domains.clone(),
        exclude_domains: args.exclude_domains.clone(),
        since: args.since.clone(),
        exa_mode: args.search_type.unwrap_or(config.exa.search),
        perplexity_type: config.perplexity.search,
        decisions: args.decisions.clone(),
        timeout: Duration::from_secs(args.timeout),
    };
    let keys = PaidKeys::from_env();
    let endpoints = SearchEndpoints::default();

    let result = runtime.block_on(async {
        let outcome = if policy != CachePolicy::Bypass
            && let Some(root) = resolve_cache_root()
            && let Ok(cache) = open_cache(&root)
        {
            search_cached(
                &cache,
                &request,
                &config.search.order,
                args.provider,
                paid,
                policy,
                &keys,
                &endpoints,
            )
            .await
        } else {
            run_search(
                &request,
                &config.search.order,
                args.provider,
                paid,
                &keys,
                &endpoints,
            )
            .await
        };
        outcome.map_err(|err| match err {
            SearchError::UnsupportedFlag(msg) => command_error("unsupported_flag".to_owned(), msg),
            SearchError::Failed(msg) => command_error("search_failed".to_owned(), msg),
        })
    })?;
    Ok(SearchOutput::from(result))
}

fn run_answer_cmd(args: &AnswerArgs, config: &Config) -> Result<AnswerOutput> {
    let runtime = Builder::new_multi_thread().enable_all().build()?;
    let paid = resolve_paid(args.no_paid);
    let policy = resolve_policy(args.no_cache, args.refresh);
    let request = AnswerQuery {
        question: args.question.clone(),
        perplexity_target: config.perplexity.target.clone(),
        timeout: Duration::from_secs(args.timeout),
    };
    let keys = PaidKeys::from_env();
    let endpoints = AnswerEndpoints::default();

    let result = runtime.block_on(async {
        let outcome = if policy != CachePolicy::Bypass
            && let Some(root) = resolve_cache_root()
            && let Ok(cache) = open_cache(&root)
        {
            answer_cached(
                &cache,
                &request,
                &config.answer.order,
                args.provider,
                paid,
                policy,
                &keys,
                &endpoints,
            )
            .await
        } else {
            run_answer(
                &request,
                &config.answer.order,
                args.provider,
                paid,
                &keys,
                &endpoints,
            )
            .await
        };
        outcome.map_err(|err| command_error("answer_failed".to_owned(), err.to_string()))
    })?;
    Ok(AnswerOutput::from(result))
}

fn run_cache(action: &CacheAction) -> Result<CommandOutput> {
    let root = resolve_cache_root().ok_or_else(|| {
        command_error(
            "cache_error".to_owned(),
            "cannot determine per-user cache directory".to_owned(),
        )
    })?;
    let cache = open_cache(&root)
        .map_err(|err| command_error("cache_error".to_owned(), err.to_string()))?;
    let path_str = root.display().to_string();
    match action {
        CacheAction::Path => {
            let usage = cache
                .usage()
                .map_err(|err| command_error("cache_error".to_owned(), err.to_string()))?;
            Ok(CommandOutput::CachePath(CachePathOutput {
                path: path_str,
                entries: usage.entries,
                bytes: usage.bytes,
            }))
        }
        CacheAction::Prune => {
            let report = cache
                .prune()
                .map_err(|err| command_error("cache_error".to_owned(), err.to_string()))?;
            Ok(CommandOutput::CachePrune(CachePruneOutput {
                path: path_str,
                before_entries: report.before_entries,
                after_entries: report.after_entries,
                before_bytes: report.before_bytes,
                after_bytes: report.after_bytes,
                expired_removed: report.expired_removed,
                unused_removed: report.unused_removed,
                capacity_removed: report.capacity_removed,
            }))
        }
        CacheAction::Clear => {
            cache
                .clear()
                .map_err(|err| command_error("cache_error".to_owned(), err.to_string()))?;
            Ok(CommandOutput::Message(StatusOutput {
                status: "cleared".to_owned(),
                path: Some(path_str),
            }))
        }
    }
}

fn run_daemon(action: &DaemonAction, config: &Config) -> Result<CommandOutput> {
    match action {
        DaemonAction::Serve { activated, socket } => {
            let root = resolve_cache_root().ok_or_else(|| {
                command_error(
                    "cache_error".to_owned(),
                    "cannot determine per-user cache directory".to_owned(),
                )
            })?;
            let bind = if *activated {
                DaemonBind::Activated
            } else {
                DaemonBind::Managed(socket.clone().unwrap_or_else(default_socket_path))
            };
            let runtime = Builder::new_multi_thread().enable_all().build()?;
            let shutdown = Shutdown::new();
            runtime
                .block_on(serve_daemon_with_order(
                    bind,
                    &root,
                    config.fetch.paid.clone(),
                    Lifecycle::default(),
                    &shutdown,
                ))
                .map_err(|err| command_error("daemon_error".to_owned(), err.to_string()))?;
            Ok(CommandOutput::Message(StatusOutput {
                status: "stopped".to_owned(),
                path: None,
            }))
        }
        DaemonAction::Install => {
            let socket = install_service()
                .map_err(|err| command_error("daemon_error".to_owned(), err.to_string()))?;
            Ok(CommandOutput::Message(StatusOutput {
                status: "installed".to_owned(),
                path: Some(socket.display().to_string()),
            }))
        }
        DaemonAction::Uninstall => {
            uninstall_service()
                .map_err(|err| command_error("daemon_error".to_owned(), err.to_string()))?;
            Ok(CommandOutput::Message(StatusOutput {
                status: "uninstalled".to_owned(),
                path: None,
            }))
        }
    }
}

fn map_fetch_error(error: &FetchError, paid: PaidMode) -> Error {
    let (code, message) = DaemonFetchError::from_fetch(error, paid).into_parts();
    command_error(code, message)
}

fn command_error(code: String, message: String) -> Error {
    Error::new(CommandError::new(message).kind(code))
}
