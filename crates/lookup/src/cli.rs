//! Clap parser and `ctl-core` `App` entry point for `lookup`.

mod auth;
mod code;
mod daemon;
mod decide;
mod docs;
pub mod output;
mod pkg;
mod research;
mod search_args;
mod skill;

use std::{env, ffi::OsString, path::PathBuf, time::Duration};

use anyhow::{Error, Result};
use ctl_core::{completion::CompletionCommand, diagnostic::DiagnosticError, prelude::*, shell};
use lookup_core::{
    cache::{CachePolicy, PaidMode, open_cache_with_limits, resolve_cache_root},
    client::{
        AnswerCallOptions, CrawlCallOptions, FetchCallOptions, LookupClient, MapCallOptions,
        SearchCallOptions, SynthesizeCallOptions,
    },
    config::{
        AnswerProvider, Config, DecideProvider, ExaSearchMode, PaidFetchProvider, SearchProvider,
        load_config,
    },
    daemon::{DaemonFetchError, default_socket_path},
    fetch::FetchError,
    firecrawl_search::FirecrawlSearchOptions,
    search::{ExaSearchFilters, PerplexitySearchOptions},
};
use tokio::runtime::Builder;

use self::{
    auth::run_auth,
    code::run_code_cmd,
    daemon::run_daemon,
    decide::run_decide_cmd,
    docs::run_docs_cmd,
    pkg::run_pkg_cmd,
    research::{run_extract_cmd, run_research_cmd},
};
pub use self::{
    auth::{AuthAction, AuthLoginProvider, AuthLogoutProvider},
    code::CodeArgs,
    daemon::DaemonAction,
    decide::DecideArgs,
    docs::DocsArgs,
    pkg::PkgArgs,
    research::{ExtractArgs, ResearchArgs},
    search_args::{ExaExpansionArgs, FirecrawlSearchArgs, PerplexitySearchArgs, SearchFilterArgs},
};
use crate::{
    format::formats,
    output::{
        AnswerOutput, CachePathOutput, CachePruneOutput, CommandOutput, CrawlOutput, FetchOutput,
        MapOutput, SearchOutput, StatusOutput,
    },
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
    Search(Box<SearchArgs>),
    /// Search public source code, repositories, issues, and commits across
    /// `grep-app`, GitHub, Sourcegraph, GitLab, and Firecrawl developer index.
    Code(CodeArgs),
    /// Search free developer package registries (`crates.io`, `npm`,
    /// `pkg.go.dev`, `deps.dev`) and `OSV.dev` security advisories.
    Pkg(PkgArgs),
    /// Look up library and crate documentation across Context7, `docs.rs`
    /// rustdoc JSON, `DeepWiki` MCP, and Firecrawl Alexandria.
    Docs(DocsArgs),
    /// Synthesize a grounded Markdown brief across Exa deep (or auto) search
    /// results.
    Synthesize(SynthesizeArgs),
    /// Extract structured JSON fields from one or more URLs via Firecrawl
    /// `/extract`.
    Extract(ExtractArgs),
    /// Run bounded async or synchronous deep research via Exa `/agent/runs`,
    /// Perplexity `/v1/async/sonar`, or Parallel (`/v1/tasks/runs`,
    /// `/v1beta/findall/runs`, `/v1/responses`).
    Research(ResearchArgs),
    /// Synthesize a cited web answer (default order: Perplexity Agent, Exa
    /// `/answer`; optional Parallel `/v1/responses`).
    Answer(AnswerArgs),
    /// Evaluate typed System-1 decision questions (`noul`, `choice`, `score`)
    /// over text, a file, stdin, or a fetched URL.
    Decide(DecideArgs),
    /// Serve the Model Context Protocol (MCP) server over stdin/stdout.
    Mcp(McpArgs),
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
    /// Optional inline `noul` criteria evaluated by Perplexity `/v1/context`
    /// (`[NAME=]QUESTION`; repeatable).
    #[arg(long = "context-criteria", conflicts_with = "subpages")]
    pub context_criteria: Vec<String>,
    /// Evaluate one or more typed decision specs (`noul`, `choice`, `score`,
    /// or JSON) against the full fetched page body in one batched call.
    #[arg(long = "decide", conflicts_with = "subpages")]
    pub decide: Vec<String>,
    /// Explicit decider provider (`typesafe`, `perplexity`, `parallel`) used
    /// with `--decide`.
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
    /// Shared search domain and date filter flags.
    #[command(flatten)]
    pub filters: SearchFilterArgs,
    /// Exa search type (`instant`, `fast`, `lite`, `auto`, `deep-lite`,
    /// `deep`, `deep-reasoning`), overriding `[exa].search`.
    #[arg(id = "search_type", long = "type")]
    pub search_mode: Option<ExaSearchMode>,
    /// Shared Exa query-expansion, category, schema, and inline decision
    /// flags.
    #[command(flatten)]
    pub exa: ExaExpansionArgs,
    /// Perplexity-specific recency, language, and country filters.
    #[command(flatten)]
    pub perplexity: PerplexitySearchArgs,
    /// Firecrawl search, Alexandria discovery, and vertical flags.
    #[command(flatten)]
    pub firecrawl: FirecrawlSearchArgs,
    /// Optional geographic region or country hint for Parallel search
    /// (`advanced_settings.location`; Parallel only).
    #[arg(long = "location")]
    pub location: Option<String>,
    /// Evaluate one or more typed decision specs against the returned search
    /// hits via standalone decider providers (`typesafe`, `perplexity`,
    /// `parallel`).
    #[arg(long = "decide")]
    pub decide: Vec<String>,
    /// Explicit decider provider (`typesafe`, `perplexity`, `parallel`) used
    /// with `--decide`.
    #[arg(long = "decide-provider")]
    pub decide_provider: Option<DecideProvider>,
    /// Run one explicit search provider (`exa`, `perplexity`, `parallel`,
    /// `firecrawl`, `duckduckgo`) with no fallback.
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
    /// Shared search domain and date filter flags.
    #[command(flatten)]
    pub filters: SearchFilterArgs,
    /// Exa search type (`deep` default, or `auto`; `lite` is rejected).
    #[arg(id = "search_type", long = "type", default_value = "deep")]
    pub search_mode: ExaSearchMode,
    /// Shared Exa query-expansion and inline decision flags.
    #[command(flatten)]
    pub exa: ExaExpansionArgs,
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
    /// Run one explicit answer provider (`perplexity`, `exa`, `parallel`) with
    /// no fallback.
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

/// Arguments for `lookup mcp`.
#[derive(Debug, Args)]
pub struct McpArgs {
    /// Default character window returned per MCP `fetch` call.
    #[arg(long)]
    pub default_read_chars: Option<usize>,
    /// Hard maximum character window accepted per MCP `fetch` call.
    #[arg(long)]
    pub max_read_chars: Option<usize>,
    /// Disable bounded session `lookup://artifacts/{id}` JSON snapshots.
    #[arg(long)]
    pub no_artifacts: bool,
}

/// Builds the configured `ctl-core` [`App`] for `lookup` (for contract tests).
#[must_use]
pub fn app() -> App<Cli> {
    build_app()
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
        .command_metas(skill::command_meta())
        .skill(skill::doc())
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
        Command::Code(args) => run_code_cmd(&args, &load()?).map(CommandOutput::Code),
        Command::Pkg(args) => run_pkg_cmd(&args, &load()?).map(CommandOutput::Pkg),
        Command::Docs(args) => run_docs_cmd(&args, &load()?).map(CommandOutput::Docs),
        Command::Synthesize(args) => run_synthesize_cmd(&args, &load()?).map(CommandOutput::Search),
        Command::Extract(args) => run_extract_cmd(&args, &load()?).map(CommandOutput::Extract),
        Command::Research(args) => run_research_cmd(&args, &load()?).map(CommandOutput::Research),
        Command::Answer(args) => run_answer_cmd(&args, &load()?).map(CommandOutput::Answer),
        Command::Decide(args) => run_decide_cmd(&args, &load()?, daemon).map(CommandOutput::Decide),
        Command::Mcp(args) => run_mcp_cmd(&args, &load()?, daemon),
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
        let opts = FetchCallOptions::default()
            .with_timeout(effective_timeout)
            .maybe_provider(args.provider)
            .with_paid(paid)
            .with_cache_policy(policy)
            .maybe_highlights_query(args.highlights_query.clone())
            .maybe_highlights_max_tokens(args.highlights_max_tokens)
            .with_context_criteria(args.context_criteria.clone())
            .with_decide(args.decide.clone())
            .maybe_decide_provider(args.decide_provider);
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
    let opts = CrawlCallOptions::default()
        .with_max_pages(subpage_count.saturating_add(1))
        .with_max_depth(1)
        .with_child_prefix_only(true)
        .maybe_provider(args.provider)
        .maybe_timeout(args.timeout.map(Duration::from_secs))
        .with_paid(args.exec.paid_mode())
        .with_cache_policy(args.exec.cache_policy());
    execute_crawl(&args.url, opts, config, daemon)
}

fn run_map_cmd(args: &MapArgs, config: &Config) -> Result<MapOutput> {
    let mut opts = MapCallOptions::default()
        .maybe_search(args.search.clone())
        .with_include_paths(args.include_paths.clone())
        .with_exclude_paths(args.exclude_paths.clone())
        .with_limit(usize::try_from(args.limit).unwrap_or(100))
        .with_paid(if args.no_paid { PaidMode::Disabled } else { PaidMode::Allowed });
    opts.include_subdomains = args.include_subdomains;
    opts.ignore_query_params = !args.keep_query_params;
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
    let mut opts = CrawlCallOptions::default()
        .maybe_max_pages(args.max_pages.map(|v| usize::try_from(v).unwrap_or(100)))
        .maybe_max_depth(args.max_depth.map(|v| usize::try_from(v).unwrap_or(5)))
        .maybe_concurrency(args.concurrency.map(|v| usize::try_from(v).unwrap_or(32)))
        .maybe_child_prefix_only(args.all_paths.then_some(false))
        .maybe_ignore_query_params(args.keep_query_params.then_some(false))
        .with_paid(args.exec.paid_mode())
        .with_cache_policy(args.exec.cache_policy());
    opts.include_subdomains = args.include_subdomains;
    execute_crawl(&args.url, opts, config, daemon)
}

fn run_search_cmd(args: &SearchArgs, config: &Config) -> Result<SearchOutput> {
    let client = build_sdk_client(config, DaemonRouting::Direct)?;
    let mut fc = FirecrawlSearchOptions::default()
        .with_sources(args.firecrawl.sources.clone())
        .with_categories(args.firecrawl.categories.clone())
        .maybe_explicit_lane(args.firecrawl.lane)
        .maybe_gov_jurisdiction(args.firecrawl.gov_jurisdiction.clone())
        .maybe_gov_court(args.firecrawl.gov_court.clone())
        .with_paper_authors(args.firecrawl.paper_authors.clone())
        .with_paper_categories(args.firecrawl.paper_categories.clone());
    fc.domain_tools = args.firecrawl.domain_tools;
    let pplx = PerplexitySearchOptions::default()
        .maybe_recency(args.perplexity.recency)
        .with_languages(args.perplexity.languages.clone())
        .maybe_country(args.perplexity.country.clone())
        .maybe_updated_since(args.perplexity.updated_since.clone())
        .maybe_updated_until(args.perplexity.updated_until.clone());
    let exa_filters = ExaSearchFilters::default()
        .maybe_crawled_since(args.exa.crawled_since.clone())
        .maybe_crawled_until(args.exa.crawled_until.clone())
        .maybe_system_prompt(args.exa.system_prompt.clone());
    let opts = SearchCallOptions::new(args.query.clone())
        .with_limit(args.filters.limit)
        .with_include_domains(args.filters.include_domains.clone())
        .with_exclude_domains(args.filters.exclude_domains.clone())
        .maybe_since(args.filters.since.clone())
        .maybe_until(args.filters.until.clone())
        .maybe_search_mode(args.search_mode)
        .maybe_exa_category(args.exa.exa_category)
        .maybe_exa_output_schema(args.exa.output_schema.clone())
        .with_exa_filters(|_| exa_filters)
        .with_additional_queries(args.exa.additional_queries.clone())
        .with_decisions(args.exa.decisions.clone())
        .with_decide(args.decide.clone())
        .maybe_decide_provider(args.decide_provider)
        .with_perplexity(|_| pplx)
        .maybe_parallel_location(args.location.clone())
        .with_firecrawl(|_| fc)
        .maybe_provider(args.provider)
        .maybe_timeout(args.timeout.map(Duration::from_secs))
        .with_paid(args.exec.paid_mode())
        .with_cache_policy(args.exec.cache_policy());
    let result = run_async(async {
        client.search(opts).await.map_err(|err| {
            let code = if err.is_unsupported_flag() { "unsupported_flag" } else { "search_failed" };
            command_error(code.to_owned(), err.to_string())
        })
    })?;
    Ok(SearchOutput::from(result))
}

fn run_synthesize_cmd(args: &SynthesizeArgs, config: &Config) -> Result<SearchOutput> {
    let client = build_sdk_client(config, DaemonRouting::Direct)?;
    let exa_filters = ExaSearchFilters::default()
        .maybe_crawled_since(args.exa.crawled_since.clone())
        .maybe_crawled_until(args.exa.crawled_until.clone())
        .maybe_system_prompt(args.exa.system_prompt.clone());
    let opts = SynthesizeCallOptions::new(args.query.clone())
        .with_limit(args.filters.limit)
        .with_include_domains(args.filters.include_domains.clone())
        .with_exclude_domains(args.filters.exclude_domains.clone())
        .maybe_since(args.filters.since.clone())
        .maybe_until(args.filters.until.clone())
        .with_search_mode(args.search_mode)
        .maybe_exa_category(args.exa.exa_category)
        .maybe_exa_output_schema(args.exa.output_schema.clone())
        .with_exa_filters(|_| exa_filters)
        .with_additional_queries(args.exa.additional_queries.clone())
        .with_decisions(args.exa.decisions.clone())
        .maybe_timeout(args.timeout.map(Duration::from_secs))
        .with_paid(args.exec.paid_mode())
        .with_cache_policy(args.exec.cache_policy());
    let result = run_async(async {
        client.synthesize(opts).await.map_err(|err| {
            let code =
                if err.is_unsupported_flag() { "unsupported_flag" } else { "synthesize_failed" };
            command_error(code.to_owned(), err.to_string())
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

fn run_mcp_cmd(args: &McpArgs, config: &Config, daemon: DaemonRouting) -> Result<CommandOutput> {
    let mut effective = config.clone();
    if let Some(default_read_chars) = args.default_read_chars {
        effective.mcp.default_read_chars = default_read_chars;
    }
    if let Some(max_read_chars) = args.max_read_chars {
        effective.mcp.max_read_chars = max_read_chars;
    }
    if args.no_artifacts {
        effective.mcp.retain_artifacts = false;
    }
    let client = build_sdk_client(&effective, daemon)?;
    run_async(async {
        lookup_mcp::serve_stdio(client)
            .await
            .map_err(|err| command_error("mcp_error".to_owned(), err.to_string()))
    })?;
    Ok(CommandOutput::Empty)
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
                report,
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

fn map_fetch_error(error: &FetchError, paid: PaidMode) -> Error {
    let (code, message) = DaemonFetchError::from_fetch(error, paid).into_parts();
    command_error(code, message)
}

fn command_error(code: String, message: String) -> Error {
    let diag = Diagnostic::builder()
        .severity(Severity::Error)
        .code(code)
        .title(message)
        .build();
    Error::new(DiagnosticError::from_diagnostic(diag))
}
