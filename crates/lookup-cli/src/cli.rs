//! Clap parser and `ctl-core` `App` entry point for `lookup`.

use std::ffi::OsString;
use std::time::Duration;

use anyhow::Result;
use ctl_core::prelude::*;
use serde::Serialize;
use tokio::runtime::Builder;

use crate::fetch::{FetchError, FetchOptions, FetchResult, fetch_free};
use crate::format::formats;
use crate::http::HttpError;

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
    /// Subcommand to execute.
    #[command(subcommand)]
    pub command: Command,
}

/// Top-level `lookup` subcommands.
#[derive(Debug, Subcommand)]
pub enum Command {
    /// Fetch a URL through the free source order (steps 0 to 7).
    Fetch(FetchArgs),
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
}

#[derive(Debug, Serialize)]
struct FetchOutput {
    url: String,
    final_url: String,
    content_type: String,
    method: String,
    truncated: bool,
    notes: Vec<String>,
    body: String,
}

impl From<FetchResult> for FetchOutput {
    fn from(result: FetchResult) -> Self {
        Self {
            url: result.url,
            final_url: result.final_url,
            content_type: result.content_type,
            method: result.method,
            truncated: result.truncated,
            notes: result.notes,
            body: result.body,
        }
    }
}

impl Present for FetchOutput {
    fn present(&self) -> Document {
        let mut fields = Fields::new()
            .row("url", &self.url)
            .row("final_url", &self.final_url)
            .row("content_type", &self.content_type)
            .row("method", &self.method);
        if self.truncated {
            fields = fields.row("truncated", "true");
        }
        if !self.notes.is_empty() {
            fields = fields.row("notes", self.notes.join("; "));
        }
        Document::new().fields(fields).verbatim(&self.body)
    }
}

/// Runs `lookup` against process arguments.
#[must_use]
pub fn run() -> ExitCode {
    build_app().run(dispatch)
}

/// Runs `lookup` against explicit arguments (for integration tests).
#[must_use]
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

fn dispatch(cli: Cli) -> Result<FetchOutput> {
    match cli.command {
        Command::Fetch(args) => run_fetch(&args),
    }
}

#[derive(Clone, Copy)]
enum PaidPolicy {
    Allowed,
    Disabled,
}

fn run_fetch(args: &FetchArgs) -> Result<FetchOutput> {
    let runtime = Builder::new_multi_thread().enable_all().build()?;
    let options = FetchOptions {
        timeout: Duration::from_secs(args.timeout),
        ..FetchOptions::default()
    };
    let paid = if args.no_paid {
        PaidPolicy::Disabled
    } else {
        PaidPolicy::Allowed
    };
    let result = runtime
        .block_on(fetch_free(&args.url, &options))
        .map_err(|error| map_fetch_error(error, paid))?;
    Ok(FetchOutput::from(result))
}

fn map_fetch_error(error: FetchError, paid: PaidPolicy) -> anyhow::Error {
    match error {
        FetchError::InvalidUrl(url) => {
            anyhow::Error::new(CommandError::new(format!("invalid URL: {url}")).kind("invalid_url"))
        }
        FetchError::Http(HttpError::UnsupportedContentType { content_type }) => {
            let reason = match paid {
                PaidPolicy::Disabled => format!(
                    "content type `{content_type}` cannot be converted locally and `--no-paid` is set"
                ),
                PaidPolicy::Allowed => {
                    format!("content type `{content_type}` cannot be converted locally")
                }
            };
            anyhow::Error::new(CommandError::new(reason).kind("unsupported_content_type"))
        }
        FetchError::Http(HttpError::Timeout) => {
            anyhow::Error::new(CommandError::new("request timed out").kind("timeout"))
        }
        FetchError::ClientInit(err) | FetchError::Http(HttpError::Transport(err)) => {
            anyhow::Error::new(CommandError::new(err.to_string()).kind("fetch_failed"))
        }
        FetchError::Http(HttpError::Status { status, url }) => anyhow::Error::new(
            CommandError::new(format!("HTTP {status} from {url}")).kind("fetch_failed"),
        ),
        FetchError::NoUsableContent => anyhow::Error::new(
            CommandError::new(FetchError::NoUsableContent.to_string()).kind("no_usable_content"),
        ),
    }
}
