//! Clap parser and `ctl-core` `App` entry point for `lookup`.

mod decide;
pub mod output;

use std::ffi::OsString;
use std::path::PathBuf;
use std::time::Duration;
use std::{env, io};

use anyhow::{Error, Result};
use ctl_core::completion::CompletionCommand;
use ctl_core::prelude::*;
use ctl_core::shell;
use lookup_core::cache::{CachePolicy, PaidMode, open_cache_with_limits, resolve_cache_root};
use lookup_core::client::{
    AnswerCallOptions, CrawlCallOptions, FetchCallOptions, LookupClient, MapCallOptions,
    SearchCallOptions, SynthesizeCallOptions,
};
use lookup_core::config::{
    AnswerProvider, Config, DecideProvider, ExaSearchMode, PaidFetchProvider, SearchProvider,
    load_config,
};
use lookup_core::credentials::{ProviderKey, SecretBroker};
use lookup_core::daemon::{
    DaemonBind, DaemonFetchError, default_socket_path, install_service, serve_daemon_with_config,
    uninstall_service,
};
use lookup_core::fetch::FetchError;
use lookup_core::search::SearchError;
use tokio::runtime::Builder;
use unixd::os::shutdown::Shutdown;

pub use self::decide::DecideArgs;
use self::decide::run_decide_cmd;
use crate::format::formats;
use crate::output::{
    AnswerOutput, AuthStatusOutput, CachePathOutput, CachePruneOutput, CommandOutput, CrawlOutput,
    FetchOutput, MapOutput, SearchOutput, StatusOutput,
};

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
    /// Optional TOML configuration file path (overrides `LOOKUP_CONFIG`).
    #[arg(long, global = true)]
    pub config: Option<PathBuf>,
    /// Subcommand to execute.
    #[command(subcommand)]
    pub command: Command,
}

/// Top-level `lookup` subcommands.
#[derive(Debug, Subcommand)]
pub enum Command {
    /// Fetch a URL through the free source order, then optional paid fallbacks.
    Fetch(FetchArgs),
    /// Discover candidate URLs on a host (`llms.txt`, `sitemap.xml`, 1-hop HTML
    /// links, and optional Firecrawl `/v2/map` fallback).
    Map(MapArgs),
    /// Fetch a seed URL and bounded child pages through the free-first fetch
    /// pipeline and cache.
    Crawl(CrawlArgs),
    /// Search the web (default order: Exa `lite`, Perplexity `fast`,
    /// `DuckDuckGo` HTML).
    Search(SearchArgs),
    /// Synthesize a grounded Markdown brief across Exa deep (or auto) search
    /// results.
    Synthesize(SynthesizeArgs),
    /// Synthesize a cited web answer (default order: Perplexity Agent, Exa
    /// `/answer`).
    Answer(AnswerArgs),
    /// Evaluate typed System-1 decision questions (`noul`, `choice`, `score`)
    /// over text, a file, stdin, or a fetched URL.
    Decide(DecideArgs),
    /// Serve the Model Context Protocol (MCP) server over stdin/stdout.
    Mcp,
    /// Manage provider API keys in the native OS keystore.
    Auth {
        /// Credential action.
        #[command(subcommand)]
        action: AuthAction,
    },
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
    /// Print shell completion scripts (`bash`, `zsh`, `fish`, `powershell`,
    /// `elvish`).
    #[command(flatten)]
    Completion(CompletionCommand),
}

/// Shared execution flags flattened into `fetch`, `search`, and `answer`.
#[derive(Debug, Args)]
pub struct ExecutionArgs {
    /// Disable paid provider steps.
    #[arg(long)]
    pub no_paid: bool,
    /// Skip reading and writing the local cache.
    #[arg(long)]
    pub no_cache: bool,
    /// Bypass fresh cached entries and write the refreshed result.
    #[arg(long)]
    pub refresh: bool,
}

impl ExecutionArgs {
    const fn paid_mode(&self) -> PaidMode {
        if self.no_paid { PaidMode::Disabled } else { PaidMode::Allowed }
    }

    const fn cache_policy(&self) -> CachePolicy {
        match (self.no_cache, self.refresh) {
            (true, _) => CachePolicy::Bypass,
            (false, true) => CachePolicy::Refresh,
            (false, false) => CachePolicy::Normal,
        }
    }
}

/// Arguments for `lookup fetch`.
#[derive(Debug, Args)]
pub struct FetchArgs {
    /// URL to fetch (adds `https://` when omitted).
    pub url: String,
    /// Request timeout in seconds (1 to 45; defaults to `[http].timeout`).
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..=45))]
    pub timeout: Option<u64>,
    /// Run one explicit paid fetch provider (`exa`, `perplexity`, `firecrawl`,
    /// `parallel`) with no fallback.
    #[arg(long)]
    pub provider: Option<PaidFetchProvider>,
    /// Also fetch up to N bounded child subpages under the seed URL's path
    /// prefix (depth 1).
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..=50))]
    pub subpages: Option<u64>,
    /// Optional query-focused highlight prompt forwarded to providers that
    /// extract passages alongside full Markdown (such as Perplexity Context).
    #[arg(long = "highlights-query", conflicts_with = "subpages")]
    pub highlights_query: Option<String>,
    /// Optional per-URL token budget for highlight extraction (1 to 16,384).
    #[arg(
        long = "highlights-max-tokens",
        conflicts_with = "subpages",
        value_parser = clap::value_parser!(u64).range(1..=16_384)
    )]
    pub highlights_max_tokens: Option<u64>,
    /// Evaluate one or more typed decision specs (`noul`, `choice`, `score`,
    /// or JSON) against the full fetched page body in one batched call.
    #[arg(long = "decide", conflicts_with = "subpages")]
    pub decide: Vec<String>,
    /// Explicit decider provider (`typesafe`, `perplexity`) used with
    /// `--decide`.
    #[arg(long = "decide-provider", conflicts_with = "subpages")]
    pub decide_provider: Option<DecideProvider>,
    /// Shared paid-mode and cache flags.
    #[command(flatten)]
    pub exec: ExecutionArgs,
}

/// Arguments for `lookup map`.
#[derive(Debug, Args)]
pub struct MapArgs {
    /// Seed URL whose host will be mapped.
    pub url: String,
    /// Optional relevance query filtering discovered URLs.
    #[arg(long)]
    pub search: Option<String>,
    /// Keep only URLs matching these path prefixes (repeatable).
    #[arg(long = "include-path")]
    pub include_paths: Vec<String>,
    /// Exclude URLs matching these path prefixes (repeatable).
    #[arg(long = "exclude-path")]
    pub exclude_paths: Vec<String>,
    /// Include subdomains of the seed host.
    #[arg(long)]
    pub include_subdomains: bool,
    /// Preserve query parameters instead of collapsing them.
    #[arg(long)]
    pub keep_query_params: bool,
    /// Maximum number of URLs to return (1 to 500).
    #[arg(long, default_value_t = 100, value_parser = clap::value_parser!(u64).range(1..=500))]
    pub limit: u64,
    /// Disable paid Firecrawl `/v2/map` fallback.
    #[arg(long)]
    pub no_paid: bool,
}

/// Arguments for `lookup crawl`.
#[derive(Debug, Args)]
pub struct CrawlArgs {
    /// Seed URL to crawl.
    pub url: String,
    /// Maximum total pages fetched including the seed URL.
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..=100))]
    pub max_pages: Option<u64>,
    /// Maximum BFS discovery depth from the seed URL.
    #[arg(long, value_parser = clap::value_parser!(u64).range(0..=5))]
    pub max_depth: Option<u64>,
    /// Maximum concurrent page fetches.
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..=32))]
    pub concurrency: Option<u64>,
    /// Allow links outside the seed URL's child path prefix.
    #[arg(long)]
    pub all_paths: bool,
    /// Preserve query parameters instead of collapsing them.
    #[arg(long)]
    pub keep_query_params: bool,
    /// Include subdomains of the seed host.
    #[arg(long)]
    pub include_subdomains: bool,
    /// Shared paid-mode and cache flags.
    #[command(flatten)]
    pub exec: ExecutionArgs,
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
    /// Exa search type (`lite`, `auto`, `deep`), overriding `[exa].search`.
    #[arg(long = "type")]
    pub search_type: Option<ExaSearchMode>,
    /// Attach an Exa Decisions question (`[NAME=]QUESTION`, `noul:`, `choice:`,
    /// `score:`, or JSON; repeatable; Exa only).
    #[arg(long = "decision")]
    pub decisions: Vec<String>,
    /// Evaluate one or more typed decision specs against the returned search
    /// hits via standalone decider providers (`typesafe`, `perplexity`).
    #[arg(long = "decide")]
    pub decide: Vec<String>,
    /// Explicit decider provider (`typesafe`, `perplexity`) used with
    /// `--decide`.
    #[arg(long = "decide-provider")]
    pub decide_provider: Option<DecideProvider>,
    /// Run one explicit search provider (`exa`, `perplexity`, `parallel`,
    /// `duckduckgo`) with no fallback.
    #[arg(long)]
    pub provider: Option<SearchProvider>,
    /// Request timeout in seconds (1 to 45; defaults to `[http].timeout`).
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..=45))]
    pub timeout: Option<u64>,
    /// Shared paid-mode and cache flags.
    #[command(flatten)]
    pub exec: ExecutionArgs,
}

/// Arguments for `lookup synthesize`.
#[derive(Debug, Args)]
pub struct SynthesizeArgs {
    /// Research query to synthesize via Exa deep search.
    pub query: String,
    /// Maximum number of supporting hits to return (1 to 20).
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
    /// Exa search type (`deep` default, or `auto`; `lite` is rejected).
    #[arg(long = "type", default_value = "deep")]
    pub search_type: ExaSearchMode,
    /// Attach an Exa Decisions question (`[NAME=]QUESTION`, `noul:`, `choice:`,
    /// `score:`, or JSON; repeatable).
    #[arg(long = "decision")]
    pub decisions: Vec<String>,
    /// Request timeout in seconds (1 to 60; defaults to 45 s).
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..=60))]
    pub timeout: Option<u64>,
    /// Shared paid-mode and cache flags.
    #[command(flatten)]
    pub exec: ExecutionArgs,
}

/// Arguments for `lookup answer`.
#[derive(Debug, Args)]
pub struct AnswerArgs {
    /// Natural-language question to answer with web citations.
    pub question: String,
    /// Run one explicit answer provider (`perplexity`, `exa`) with no fallback.
    #[arg(long)]
    pub provider: Option<AnswerProvider>,
    /// Request timeout in seconds (1 to 60; defaults to 30 s).
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..=60))]
    pub timeout: Option<u64>,
    /// Shared paid-mode and cache flags.
    #[command(flatten)]
    pub exec: ExecutionArgs,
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

/// Subcommands under `lookup auth`.
#[derive(Debug, Subcommand)]
pub enum AuthAction {
    /// Store a provider API key in the native OS keystore (reads the key from
    /// stdin so secrets never appear on the command line).
    Set {
        /// Provider name (`exa`, `perplexity`, `firecrawl`, or `typesafe`).
        provider: ProviderKey,
    },
    /// Show configured status and credential source for every paid provider
    /// without revealing any secret values.
    Status,
    /// Remove a stored provider API key from the native OS keystore.
    Delete {
        /// Provider name (`exa`, `perplexity`, `firecrawl`, or `typesafe`).
        provider: ProviderKey,
    },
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
        .mounted_as("lookup")
        .completion()
        .formats(formats())
        .view(|cli| {
            if matches!(cli.command, Command::Completion(_)) {
                shell::view(cli.output.format)
            } else {
                cli.output.view()
            }
        })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DaemonRouting {
    DefaultSocket,
    Direct,
}

fn dispatch(cli: Cli) -> Result<CommandOutput> {
    let has_custom_config =
        cli.config.is_some() || env::var_os("LOOKUP_CONFIG").is_some_and(|val| !val.is_empty());
    let daemon = if has_custom_config {
        DaemonRouting::Direct
    } else {
        DaemonRouting::DefaultSocket
    };
    let load = || {
        load_config(cli.config.as_deref())
            .map_err(|err| command_error("invalid_config".to_owned(), err.to_string()))
    };
    match cli.command {
        Command::Completion(command) => Ok(CommandOutput::Script(command.script("lookup")?)),
        Command::Fetch(args) => {
            let config = load()?;
            args.subpages.map_or_else(
                || run_fetch_cmd(&args, &config, daemon).map(CommandOutput::Fetch),
                |subpages| {
                    run_subpages_cmd(&args, subpages, &config, daemon).map(CommandOutput::Crawl)
                },
            )
        }
        Command::Map(args) => run_map_cmd(&args, &load()?).map(CommandOutput::Map),
        Command::Crawl(args) => run_crawl_cmd(&args, &load()?, daemon).map(CommandOutput::Crawl),
        Command::Search(args) => run_search_cmd(&args, &load()?).map(CommandOutput::Search),
        Command::Synthesize(args) => run_synthesize_cmd(&args, &load()?).map(CommandOutput::Search),
        Command::Answer(args) => run_answer_cmd(&args, &load()?).map(CommandOutput::Answer),
        Command::Decide(args) => run_decide_cmd(&args, &load()?, daemon).map(CommandOutput::Decide),
        Command::Mcp => run_mcp_cmd(&load()?, daemon),
        Command::Auth { action } => run_auth(&action, &load()?),
        Command::Cache { action } => run_cache(&action, &load()?),
        Command::Daemon { action } => run_daemon(&action, &load()?),
    }
}

fn run_async<T>(future: impl Future<Output = Result<T>>) -> Result<T> {
    Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(future)
}

fn build_sdk_client(config: &Config, daemon: DaemonRouting) -> Result<LookupClient> {
    let mut builder = LookupClient::builder().config(config.clone());
    if daemon == DaemonRouting::DefaultSocket {
        builder = builder.daemon_socket(default_socket_path());
    }
    builder
        .build()
        .map_err(|err| command_error("client_init".to_owned(), err.to_string()))
}

fn run_fetch_cmd(args: &FetchArgs, config: &Config, daemon: DaemonRouting) -> Result<FetchOutput> {
    let paid = args.exec.paid_mode();
    let policy = args.exec.cache_policy();
    let effective_timeout = args
        .timeout
        .map_or(config.http.timeout, Duration::from_secs)
        .max(Duration::from_millis(1));

    let result = run_async(async {
        let client = build_sdk_client(config, daemon)?;
        let opts = FetchCallOptions {
            timeout: Some(effective_timeout),
            provider: args.provider,
            paid,
            cache_policy: policy,
            highlights_query: args.highlights_query.clone(),
            highlights_max_tokens: args.highlights_max_tokens,
            decide: args.decide.clone(),
            decide_provider: args.decide_provider,
        };
        client
            .fetch(&args.url, opts)
            .await
            .map_err(|error| map_fetch_error(&error, paid))
    })?;
    Ok(FetchOutput::from(result))
}

fn execute_crawl(
    url: &str,
    opts: CrawlCallOptions,
    config: &Config,
    daemon: DaemonRouting,
) -> Result<CrawlOutput> {
    let result = run_async(async {
        let client = build_sdk_client(config, daemon)?;
        client
            .crawl(url, opts)
            .await
            .map_err(|err| command_error("crawl_failed".to_owned(), err.to_string()))
    })?;
    Ok(CrawlOutput::from(result))
}

fn run_subpages_cmd(
    args: &FetchArgs,
    subpages: u64,
    config: &Config,
    daemon: DaemonRouting,
) -> Result<CrawlOutput> {
    let subpage_count = usize::try_from(subpages).unwrap_or(50);
    let opts = CrawlCallOptions {
        max_pages: Some(subpage_count.saturating_add(1)),
        max_depth: Some(1),
        concurrency: None,
        child_prefix_only: Some(true),
        ignore_query_params: None,
        include_subdomains: false,
        provider: args.provider,
        timeout: args.timeout.map(Duration::from_secs),
        paid: args.exec.paid_mode(),
        cache_policy: args.exec.cache_policy(),
    };
    execute_crawl(&args.url, opts, config, daemon)
}

fn run_map_cmd(args: &MapArgs, config: &Config) -> Result<MapOutput> {
    let opts = MapCallOptions {
        search: args.search.clone(),
        include_paths: args.include_paths.clone(),
        exclude_paths: args.exclude_paths.clone(),
        include_subdomains: args.include_subdomains,
        ignore_query_params: !args.keep_query_params,
        limit: usize::try_from(args.limit).unwrap_or(100),
        timeout: None,
        paid: if args.no_paid { PaidMode::Disabled } else { PaidMode::Allowed },
    };
    let result = run_async(async {
        let client = build_sdk_client(config, DaemonRouting::Direct)?;
        client
            .map(&args.url, opts)
            .await
            .map_err(|err| command_error("map_failed".to_owned(), err.to_string()))
    })?;
    Ok(MapOutput::from(result))
}

fn run_crawl_cmd(args: &CrawlArgs, config: &Config, daemon: DaemonRouting) -> Result<CrawlOutput> {
    let opts = CrawlCallOptions {
        max_pages: args.max_pages.map(|v| usize::try_from(v).unwrap_or(100)),
        max_depth: args.max_depth.map(|v| usize::try_from(v).unwrap_or(5)),
        concurrency: args.concurrency.map(|v| usize::try_from(v).unwrap_or(32)),
        child_prefix_only: args.all_paths.then_some(false),
        ignore_query_params: args.keep_query_params.then_some(false),
        include_subdomains: args.include_subdomains,
        provider: None,
        timeout: None,
        paid: args.exec.paid_mode(),
        cache_policy: args.exec.cache_policy(),
    };
    execute_crawl(&args.url, opts, config, daemon)
}

fn run_search_cmd(args: &SearchArgs, config: &Config) -> Result<SearchOutput> {
    let client = build_sdk_client(config, DaemonRouting::Direct)?;
    let opts = SearchCallOptions {
        query: args.query.clone(),
        limit: args.limit,
        include_domains: args.include_domains.clone(),
        exclude_domains: args.exclude_domains.clone(),
        since: args.since.clone(),
        search_type: args.search_type,
        decisions: args.decisions.clone(),
        decide: args.decide.clone(),
        decide_provider: args.decide_provider,
        synthesize: false,
        provider: args.provider,
        timeout: args.timeout.map(Duration::from_secs),
        paid: args.exec.paid_mode(),
        cache_policy: args.exec.cache_policy(),
    };
    let result = run_async(async {
        client.search(opts).await.map_err(|err| match err {
            SearchError::UnsupportedFlag(msg) => command_error("unsupported_flag".to_owned(), msg),
            SearchError::Failed(msg) => command_error("search_failed".to_owned(), msg),
        })
    })?;
    Ok(SearchOutput::from(result))
}

fn run_synthesize_cmd(args: &SynthesizeArgs, config: &Config) -> Result<SearchOutput> {
    let client = build_sdk_client(config, DaemonRouting::Direct)?;
    let opts = SynthesizeCallOptions {
        query: args.query.clone(),
        limit: args.limit,
        include_domains: args.include_domains.clone(),
        exclude_domains: args.exclude_domains.clone(),
        since: args.since.clone(),
        search_type: args.search_type,
        decisions: args.decisions.clone(),
        timeout: args.timeout.map(Duration::from_secs),
        paid: args.exec.paid_mode(),
        cache_policy: args.exec.cache_policy(),
    };
    let result = run_async(async {
        client.synthesize(opts).await.map_err(|err| match err {
            SearchError::UnsupportedFlag(msg) => command_error("unsupported_flag".to_owned(), msg),
            SearchError::Failed(msg) => command_error("synthesize_failed".to_owned(), msg),
        })
    })?;
    Ok(SearchOutput::from(result))
}

fn run_answer_cmd(args: &AnswerArgs, config: &Config) -> Result<AnswerOutput> {
    let client = build_sdk_client(config, DaemonRouting::Direct)?;
    let opts = AnswerCallOptions {
        question: args.question.clone(),
        provider: args.provider,
        timeout: args.timeout.map(Duration::from_secs),
        paid: args.exec.paid_mode(),
        cache_policy: args.exec.cache_policy(),
    };
    let result = run_async(async {
        client
            .answer(opts)
            .await
            .map_err(|err| command_error("answer_failed".to_owned(), err.to_string()))
    })?;
    Ok(AnswerOutput::from(result))
}

fn run_mcp_cmd(config: &Config, daemon: DaemonRouting) -> Result<CommandOutput> {
    let client = build_sdk_client(config, daemon)?;
    run_async(async {
        lookup_mcp::serve_stdio(client)
            .await
            .map_err(|err| command_error("mcp_error".to_owned(), err.to_string()))
    })?;
    Ok(CommandOutput::Empty)
}

fn run_auth(action: &AuthAction, config: &Config) -> Result<CommandOutput> {
    let broker = SecretBroker::new(&config.secrets);
    match action {
        AuthAction::Set { provider } => {
            let backend = run_async(async {
                broker
                    .set_secret_from_reader(*provider, io::stdin().lock())
                    .await
                    .map_err(|err| command_error("auth_error".to_owned(), err.to_string()))
            })?;
            Ok(CommandOutput::Message(StatusOutput {
                status: format!("stored {} key in {backend}", provider.as_str()),
                path: None,
            }))
        }
        AuthAction::Status => {
            let providers = run_async(async { Ok(broker.status().await) })?;
            Ok(CommandOutput::AuthStatus(AuthStatusOutput { providers }))
        }
        AuthAction::Delete { provider } => {
            let deleted = run_async(async {
                broker
                    .delete_secret(*provider)
                    .await
                    .map_err(|err| command_error("auth_error".to_owned(), err.to_string()))
            })?;
            let status = if deleted {
                format!("deleted {} key", provider.as_str())
            } else {
                format!("no stored {} key found", provider.as_str())
            };
            Ok(CommandOutput::Message(StatusOutput { status, path: None }))
        }
    }
}

fn run_cache(action: &CacheAction, config: &Config) -> Result<CommandOutput> {
    let root = resolve_cache_root().ok_or_else(|| {
        command_error(
            "cache_error".to_owned(),
            "cannot determine per-user cache directory".to_owned(),
        )
    })?;
    let cache = open_cache_with_limits(&root, config.cache.disk)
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
            let shutdown = Shutdown::new();
            run_async(async {
                serve_daemon_with_config(bind, &root, config, &shutdown)
                    .await
                    .map_err(|err| command_error("daemon_error".to_owned(), err.to_string()))
            })?;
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
