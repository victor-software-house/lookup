//! `lookup decide` CLI argument parser and command handler (`LKP-017`).

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, IsTerminal as _, Read as _};
use std::path::PathBuf;
use std::time::Duration;

use anyhow::Result;
use ctl_core::prelude::*;
use lookup_core::client::{DecideCallOptions, FetchCallOptions};
use lookup_core::config::{Config, DecideProvider};
use lookup_core::decisions::{
    DecideError, DecisionQuestion, parse_decision_specs, parse_questions_json,
};

use super::{
    DaemonRouting, ExecutionArgs, build_sdk_client, command_error, map_fetch_error, run_async,
};
use crate::output::DecideOutput;

/// Arguments for `lookup decide`.
#[derive(Debug, Args)]
pub struct DecideArgs {
    /// Inline text state to evaluate (mutually exclusive with `--file`,
    /// `--url`, and piped stdin).
    #[arg(long, conflicts_with_all = ["file", "url"])]
    pub text: Option<String>,
    /// Local UTF-8 file whose contents become the evaluated state.
    #[arg(long, conflicts_with_all = ["text", "url"])]
    pub file: Option<PathBuf>,
    /// URL to fetch first through the free-first pipeline before evaluating
    /// against its full extracted body.
    #[arg(long, conflicts_with_all = ["text", "file"])]
    pub url: Option<String>,
    /// Decision question spec (`[NAME=]QUESTION`, `[NAME=]noul:PROMPT`,
    /// `[NAME=]choice:a,b|PROMPT`, `[NAME=]score:low,high|PROMPT`, or JSON;
    /// repeatable).
    #[arg(short = 'q', long = "question")]
    pub questions: Vec<String>,
    /// Path to a JSON file containing a `{ "name": { "type": ... } }` question
    /// map.
    #[arg(long = "questions-file")]
    pub questions_file: Option<PathBuf>,
    /// Run one explicit decider provider (`typesafe`, `perplexity`) with no
    /// fallback.
    #[arg(long)]
    pub provider: Option<DecideProvider>,
    /// Override the decider model name (defaults to `[decide]` settings).
    #[arg(long)]
    pub model: Option<String>,
    /// Request timeout in seconds (1 to 60; defaults to 30 s).
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..=60))]
    pub timeout: Option<u64>,
    /// Shared paid-mode and cache flags.
    #[command(flatten)]
    pub exec: ExecutionArgs,
}

pub(super) fn run_decide_cmd(
    args: &DecideArgs,
    config: &Config,
    daemon: DaemonRouting,
) -> Result<DecideOutput> {
    let questions = load_questions(args)?;
    let paid = args.exec.paid_mode();
    let cache_policy = args.exec.cache_policy();
    let timeout = args.timeout.map(Duration::from_secs);

    let result = run_async(async {
        let client = build_sdk_client(config, daemon)?;
        let state = if let Some(url) = args.url.as_deref() {
            let page = client
                .fetch(
                    url,
                    FetchCallOptions {
                        timeout,
                        paid,
                        cache_policy,
                        ..FetchCallOptions::default()
                    },
                )
                .await
                .map_err(|err| map_fetch_error(&err, paid))?;
            page.body
        } else {
            read_local_state(args)?
        };
        let opts = DecideCallOptions {
            state,
            questions,
            provider: args.provider,
            model: args.model.clone(),
            timeout,
            paid,
            cache_policy,
        };
        client.decide(opts).await.map_err(|err| match err {
            DecideError::InvalidInput(msg) => command_error("invalid_input".to_owned(), msg),
            DecideError::Failed(msg) => command_error("decide_failed".to_owned(), msg),
        })
    })?;
    Ok(DecideOutput::from(result))
}

fn load_questions(args: &DecideArgs) -> Result<BTreeMap<String, DecisionQuestion>> {
    let mut questions = BTreeMap::new();
    if let Some(path) = &args.questions_file {
        let raw = fs::read_to_string(path).map_err(|err| {
            command_error(
                "invalid_input".to_owned(),
                format!(
                    "failed to read `--questions-file` {}: {err}",
                    path.display()
                ),
            )
        })?;
        questions = parse_questions_json(&raw)
            .map_err(|msg| command_error("invalid_input".to_owned(), msg))?;
    }
    if !args.questions.is_empty() {
        let from_flags = parse_decision_specs(&args.questions)
            .map_err(|msg| command_error("invalid_input".to_owned(), msg))?;
        for (name, question) in from_flags {
            if questions.insert(name.clone(), question).is_some() {
                return Err(command_error(
                    "invalid_input".to_owned(),
                    format!(
                        "duplicate decision name `{name}` across `--question` and `--questions-file`"
                    ),
                ));
            }
        }
    }
    if questions.is_empty() {
        return Err(command_error(
            "invalid_input".to_owned(),
            "provide at least one `--question` or `--questions-file`".to_owned(),
        ));
    }
    Ok(questions)
}

fn read_local_state(args: &DecideArgs) -> Result<String> {
    if let Some(text) = &args.text {
        return Ok(text.clone());
    }
    if let Some(path) = &args.file {
        return fs::read_to_string(path).map_err(|err| {
            command_error(
                "invalid_input".to_owned(),
                format!("failed to read `--file` {}: {err}", path.display()),
            )
        });
    }
    if io::stdin().is_terminal() {
        return Err(command_error(
            "invalid_input".to_owned(),
            "provide `--text`, `--file`, `--url`, or pipe UTF-8 text on stdin".to_owned(),
        ));
    }
    let mut buf = String::new();
    io::stdin().read_to_string(&mut buf).map_err(|err| {
        command_error(
            "invalid_input".to_owned(),
            format!("failed to read stdin: {err}"),
        )
    })?;
    Ok(buf)
}
