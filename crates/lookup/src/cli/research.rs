//! `lookup extract` and `lookup research` subcommand arguments and dispatch.

use std::time::Duration;

use anyhow::Result;
use ctl_core::prelude::*;
use lookup_core::{
    cache::PaidMode,
    config::Config,
    firecrawl_batch::FirecrawlExtractRequest,
    research::{
        DEFAULT_RESEARCH_POLL_INTERVAL, FindAllMatchCondition, ParallelResearchMode,
        ResearchPollConfig, ResearchProvider, ResearchRequest,
    },
};

use super::{DaemonRouting, build_sdk_client, command_error, run_async};
use crate::output::{ExtractOutput, ResearchOutput};

/// Arguments for `lookup extract` (Firecrawl v2 `/extract`).
#[derive(Debug, Args)]
pub struct ExtractArgs {
    /// Target URLs or URL globs to extract structured data from (1 to 20).
    #[arg(required = true, num_args = 1..=20)]
    pub urls: Vec<String>,
    /// Natural-language extraction prompt.
    #[arg(long)]
    pub prompt: Option<String>,
    /// JSON object schema describing the fields to extract.
    #[arg(long)]
    pub schema: Option<String>,
    /// Per-request HTTP timeout in seconds (1 to 180; defaults to
    /// `[http].timeout`).
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..=180))]
    pub timeout: Option<u64>,
    /// Disable paid provider requests.
    #[arg(long)]
    pub no_paid: bool,
}

/// Arguments for `lookup research` (Exa `/agent/runs`, Perplexity
/// `/v1/async/sonar`, Parallel `/v1/tasks/runs`, Parallel
/// `/v1beta/findall/runs`, and Parallel `/v1/responses`).
#[derive(Debug, Args)]
pub struct ResearchArgs {
    /// Research query, prompt, objective, or task input.
    pub query: String,
    /// Research provider (`exa`, `perplexity`, `parallel`).
    #[arg(long, default_value = "exa")]
    pub provider: ResearchProvider,
    /// Execution mode for `--provider parallel` (`task`, `response`, or
    /// `findall`).
    #[arg(long)]
    pub mode: Option<ParallelResearchMode>,
    /// Effort tier for `--provider exa` (`minimal`, `low`, `medium`, `high`,
    /// `xhigh`, `auto`, `ultra`).
    #[arg(long)]
    pub effort: Option<String>,
    /// Model name for `--provider perplexity` (default `sonar-deep-research`)
    /// or `--provider parallel --mode response` (default `speed`).
    #[arg(long)]
    pub model: Option<String>,
    /// Processor or generator tier for `--provider parallel` (`task` or
    /// `findall`; default `core`).
    #[arg(long)]
    pub processor: Option<String>,
    /// Optional system prompt or instructions (`exa`, `perplexity`, or
    /// `parallel --mode response`).
    #[arg(long = "system-prompt")]
    pub system_prompt: Option<String>,
    /// Optional JSON object schema for `--provider exa` (validated to <= 8
    /// properties and depth <= 5).
    #[arg(long = "output-schema")]
    pub output_schema: Option<String>,
    /// Optional entity type for `--provider parallel --mode findall` (inferred
    /// via `/v1beta/findall/ingest` when omitted).
    #[arg(long = "entity-type")]
    pub candidate_category: Option<String>,
    /// Repeatable match condition (`name: description` or description) for
    /// `--provider parallel --mode findall`.
    #[arg(long = "match-condition")]
    pub match_conditions: Vec<String>,
    /// Maximum matched entities for `--provider parallel --mode findall`
    /// (5 to 1000; default 20).
    #[arg(long = "match-limit", value_parser = clap::value_parser!(i64).range(5..=1000))]
    pub match_limit: Option<i64>,
    /// Polling interval in milliseconds for async jobs (10 to 30000; default
    /// 1000).
    #[arg(long = "poll-interval-ms", value_parser = clap::value_parser!(u64).range(10..=30_000))]
    pub poll_interval_ms: Option<u64>,
    /// Overall wall-clock timeout in seconds (1 to 600; default 120, or 60 for
    /// `parallel --mode response`).
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..=600))]
    pub timeout: Option<u64>,
    /// Disable paid provider requests.
    #[arg(long)]
    pub no_paid: bool,
}

pub(super) fn run_extract_cmd(args: &ExtractArgs, config: &Config) -> Result<ExtractOutput> {
    let schema = args
        .schema
        .as_deref()
        .map(|raw| {
            FirecrawlExtractRequest::parse_schema_json(raw)
                .map_err(|err| command_error("invalid_schema".to_owned(), err.to_string()))
        })
        .transpose()?;
    let request = FirecrawlExtractRequest::new(args.urls.clone())
        .maybe_prompt(args.prompt.clone())
        .maybe_schema(schema)
        .with_timeout(
            args.timeout
                .map_or(config.http.timeout, Duration::from_secs),
        );
    let paid = if args.no_paid { PaidMode::Disabled } else { PaidMode::Allowed };
    let client = build_sdk_client(config, DaemonRouting::Direct)?;
    let result = run_async(async {
        client
            .firecrawl_extract(request, paid)
            .await
            .map_err(|err| command_error("extract_failed".to_owned(), err.to_string()))
    })?;
    Ok(ExtractOutput::from(result))
}

pub(super) fn run_research_cmd(args: &ResearchArgs, config: &Config) -> Result<ResearchOutput> {
    let default_timeout = args.provider.default_timeout(args.mode);
    let poll = ResearchPollConfig {
        poll_interval: args
            .poll_interval_ms
            .map_or(DEFAULT_RESEARCH_POLL_INTERVAL, Duration::from_millis),
        timeout: args.timeout.map_or(default_timeout, Duration::from_secs),
    };
    let match_conditions = args
        .match_conditions
        .iter()
        .enumerate()
        .map(|(idx, raw)| {
            FindAllMatchCondition::parse_spec(raw, idx)
                .map_err(|err| command_error("invalid_match_condition".to_owned(), err.to_string()))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let request = ResearchRequest::new(args.provider, args.query.clone())
        .maybe_mode(args.mode)
        .maybe_effort(args.effort.clone())
        .maybe_model(args.model.clone())
        .maybe_processor(args.processor.clone())
        .maybe_system_prompt(args.system_prompt.clone())
        .maybe_output_schema(args.output_schema.clone())
        .maybe_candidate_category(args.candidate_category.clone())
        .with_match_conditions(match_conditions)
        .maybe_match_limit(args.match_limit)
        .with_poll(poll);
    let paid = if args.no_paid { PaidMode::Disabled } else { PaidMode::Allowed };
    let client = build_sdk_client(config, DaemonRouting::Direct)?;
    let result = run_async(async {
        client
            .research(request, paid)
            .await
            .map_err(|err| command_error("research_failed".to_owned(), err.to_string()))
    })?;
    Ok(ResearchOutput::from(result))
}
