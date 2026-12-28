//! Bounded asynchronous research workflows over Exa `/agent/runs`,
//! Perplexity `/v1/async/sonar`, Parallel `/v1/tasks/runs`, and synchronous
//! Parallel `/v1/responses`.

mod runners;

use std::time::Duration;

use bok::With;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error as ThisError;

pub use self::runners::{
    run_exa_agent, run_parallel_response, run_parallel_task, run_perplexity_async_sonar,
};

/// Default poll interval for async research endpoints (1 second).
pub const DEFAULT_RESEARCH_POLL_INTERVAL: Duration = Duration::from_secs(1);

/// Default overall deadline for async research endpoints (120 seconds).
pub const DEFAULT_RESEARCH_TIMEOUT: Duration = Duration::from_secs(120);

/// Why a bounded async research workflow failed.
#[derive(Clone, Debug, PartialEq, Eq, ThisError)]
pub enum ResearchError {
    /// Caller-supplied request parameters were invalid.
    #[error("{0}")]
    InvalidInput(String),
    /// Caller-supplied Exa output schema JSON could not be deserialized.
    #[error("invalid Exa output schema: {detail}")]
    InvalidSchema {
        /// Underlying JSON schema parse detail.
        detail: String,
    },
    /// Paid access is disabled via `--no-paid`.
    #[error("provider `{provider}` requires paid access and `--no-paid` is set")]
    PaidDisabled {
        /// Provider name.
        provider: &'static str,
    },
    /// Required provider API key is missing.
    #[error("provider `{provider}` requires `{env_var}` to be set")]
    MissingApiKey {
        /// Provider name.
        provider: &'static str,
        /// Missing environment variable name.
        env_var: &'static str,
    },
    /// Initializing the HTTP client failed.
    #[error("HTTP client init failed: {detail}")]
    HttpClientInit {
        /// Underlying initialization detail.
        detail: String,
    },
    /// Upstream provider returned an HTTP or job-level failure.
    #[error("{provider}: {detail}")]
    ProviderFailed {
        /// Provider name.
        provider: &'static str,
        /// Redacted error detail.
        detail: String,
    },
    /// Async job did not reach a terminal state before the configured deadline.
    #[error("{provider} run `{run_id}` timed out after {elapsed_ms}ms")]
    TimedOut {
        /// Provider name.
        provider: &'static str,
        /// Upstream run or request identifier.
        run_id: String,
        /// Elapsed milliseconds before timing out.
        elapsed_ms: u64,
    },
}

/// Polling bounds shared by async research workflows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, With)]
pub struct ResearchPollConfig {
    /// Sleep duration between status polls (clamped to `>= 10ms`).
    pub poll_interval: Duration,
    /// Overall wall-clock timeout covering submission and polling.
    pub timeout: Duration,
}

impl Default for ResearchPollConfig {
    fn default() -> Self {
        Self {
            poll_interval: DEFAULT_RESEARCH_POLL_INTERVAL,
            timeout: DEFAULT_RESEARCH_TIMEOUT,
        }
    }
}

impl ResearchPollConfig {
    pub(super) fn validate(self) -> Result<Duration, ResearchError> {
        if self.timeout.is_zero() {
            return Err(ResearchError::InvalidInput(
                "research timeout must be greater than zero".to_owned(),
            ));
        }
        Ok(self.poll_interval.max(Duration::from_millis(10)))
    }
}

/// One supporting citation returned by an async research workflow.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResearchCitation {
    /// Optional source page title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Source URL.
    pub url: String,
}

/// Request parameters for Exa `POST /agent/runs` + `GET /agent/runs/{id}`.
#[derive(Clone, Debug, PartialEq, Eq, With)]
pub struct ExaAgentRunRequest {
    /// Research query executed by the Exa agent.
    pub query: String,
    /// Optional effort tier (`minimal`, `low`, `medium`, `high`, `xhigh`,
    /// `auto`, `ultra`).
    pub effort: Option<String>,
    /// Optional system prompt steering synthesis.
    pub system_prompt: Option<String>,
    /// Optional JSON object schema validated by `lookup`'s 8-property /
    /// depth-5 client guard.
    pub output_schema: Option<String>,
    /// Polling interval and timeout bounds.
    pub poll: ResearchPollConfig,
}

impl ExaAgentRunRequest {
    /// Creates a default Exa agent run request for `query`.
    #[must_use]
    pub fn new(query: impl Into<String>) -> Self {
        Self {
            query: query.into(),
            effort: None,
            system_prompt: None,
            output_schema: None,
            poll: ResearchPollConfig::default(),
        }
    }
}

/// Completed Exa `/agent/runs` result.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ExaAgentRunResult {
    /// Upstream agent run ID.
    pub id: String,
    /// Terminal run status (`completed`).
    pub status: String,
    /// Synthesized Markdown prose.
    pub text: String,
    /// Optional structured JSON output when `output_schema` was supplied.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub structured: Option<Value>,
    /// Flattened grounding citations.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub citations: Vec<ResearchCitation>,
    /// Total upstream USD cost reported by Exa.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
}

/// Request parameters for Perplexity `POST /v1/async/sonar` +
/// `GET /v1/async/sonar/{api_request}`.
#[derive(Clone, Debug, PartialEq, Eq, With)]
pub struct PerplexityAsyncSonarRequest {
    /// User research prompt.
    pub prompt: String,
    /// Sonar model name (default `sonar-deep-research`).
    pub model: String,
    /// Optional system prompt.
    pub system_prompt: Option<String>,
    /// Polling interval and timeout bounds.
    pub poll: ResearchPollConfig,
}

impl PerplexityAsyncSonarRequest {
    /// Creates a default async Sonar deep-research request for `prompt`.
    #[must_use]
    pub fn new(prompt: impl Into<String>) -> Self {
        Self {
            prompt: prompt.into(),
            model: "sonar-deep-research".to_owned(),
            system_prompt: None,
            poll: ResearchPollConfig::default(),
        }
    }
}

/// Completed Perplexity `/v1/async/sonar` result.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PerplexityAsyncSonarResult {
    /// Upstream async request ID.
    pub id: String,
    /// Model name echoed by Perplexity.
    pub model: String,
    /// Terminal status (`COMPLETED`).
    pub status: String,
    /// Synthesized completion text.
    pub content: String,
    /// Supporting citation URLs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub citations: Vec<String>,
    /// Upstream total USD cost when reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
}

/// Request parameters for Parallel `POST /v1/tasks/runs` + status/result
/// polling.
#[derive(Clone, Debug, PartialEq, Eq, With)]
pub struct ParallelTaskRunRequest {
    /// Natural-language research task input.
    pub input: String,
    /// Parallel processor tier (default `core`).
    pub processor: String,
    /// Polling interval and timeout bounds.
    pub poll: ResearchPollConfig,
}

impl ParallelTaskRunRequest {
    /// Creates a default Parallel task run request for `input`.
    #[must_use]
    pub fn new(input: impl Into<String>) -> Self {
        Self {
            input: input.into(),
            processor: "core".to_owned(),
            poll: ResearchPollConfig::default(),
        }
    }
}

/// Completed Parallel `/v1/tasks/runs/{run_id}/result` output.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParallelTaskRunResult {
    /// Upstream run identifier.
    pub run_id: String,
    /// Processor tier echoed by Parallel.
    pub processor: String,
    /// Terminal status (`completed`).
    pub status: String,
    /// Synthesized text content (or pretty JSON for structured outputs).
    pub content: String,
    /// Structured JSON map when the task returned a `json` output.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub structured: Option<Value>,
    /// Supporting citations extracted from field basis entries.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub citations: Vec<ResearchCitation>,
}

/// Request parameters for synchronous Parallel `POST /v1/responses`.
#[derive(Clone, Debug, PartialEq, Eq, With)]
pub struct ParallelResponseRequest {
    /// Input prompt text.
    pub input: String,
    /// Parallel model identifier (default `speed`).
    pub model: String,
    /// Optional system instructions.
    pub instructions: Option<String>,
    /// Request timeout (default 60 seconds).
    pub timeout: Duration,
}

impl ParallelResponseRequest {
    /// Creates a default Parallel `/v1/responses` request for `input`.
    #[must_use]
    pub fn new(input: impl Into<String>) -> Self {
        Self {
            input: input.into(),
            model: "speed".to_owned(),
            instructions: None,
            timeout: Duration::from_secs(60),
        }
    }
}

/// Decoded Parallel `POST /v1/responses` result.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParallelResponseResult {
    /// Response identifier.
    pub id: String,
    /// Model name echoed by Parallel.
    pub model: String,
    /// Terminal response status.
    pub status: String,
    /// Concatenated assistant output text.
    pub text: String,
    /// URL citation annotations attached to output text blocks.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub citations: Vec<ResearchCitation>,
}
