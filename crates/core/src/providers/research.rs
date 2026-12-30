//! Bounded asynchronous research workflows over Exa `/agent/runs`,
//! Perplexity `/v1/async/sonar`, Parallel `/v1/tasks/runs`, Parallel
//! `/v1beta/findall/runs`, and synchronous Parallel `/v1/responses`.

mod findall;
mod runners;

use std::time::Duration;

use bok::{EnumStr, With};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error as ThisError;

pub use self::{
    findall::run_parallel_findall,
    runners::{
        run_exa_agent, run_parallel_response, run_parallel_task, run_perplexity_async_sonar,
    },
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
    /// Caller-supplied Parallel `FindAll` match limit is out of bounds.
    #[error("Parallel FindAll match_limit {limit} must be between {min} and {max}")]
    InvalidMatchLimit {
        /// Requested limit.
        limit: i64,
        /// Minimum allowed limit.
        min: i64,
        /// Maximum allowed limit.
        max: i64,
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
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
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
            model: "parallel".to_owned(),
            instructions: None,
            timeout: Duration::from_secs(60),
        }
    }
}

/// One named match condition for a Parallel `FindAll` run
/// (`POST /v1beta/findall/runs`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct FindAllMatchCondition {
    /// Short identifier for the condition.
    pub name: String,
    /// Natural-language criterion an entity must satisfy.
    pub description: String,
}

impl FindAllMatchCondition {
    /// Parses a CLI/MCP condition string formatted as `name: description` or a
    /// bare description (assigned `condition_<index>`).
    ///
    /// # Errors
    ///
    /// Returns [`ResearchError::InvalidInput`] if the description is blank.
    pub fn parse_spec(raw: &str, index: usize) -> Result<Self, ResearchError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(ResearchError::InvalidInput(
                "FindAll match condition must not be empty".to_owned(),
            ));
        }
        let (name, description) = match trimmed.split_once(':') {
            Some((lhs, rhs))
                if !lhs.trim().is_empty()
                    && !rhs.trim().is_empty()
                    && lhs
                        .trim()
                        .chars()
                        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-')) =>
            {
                (lhs.trim().to_owned(), rhs.trim().to_owned())
            }
            Some(_) | None => (format!("condition_{}", index + 1), trimmed.to_owned()),
        };
        Ok(Self { name, description })
    }
}

/// Request parameters for Parallel `FindAll` (`/v1beta/findall/ingest` +
/// `/v1beta/findall/runs` + status/result polling).
#[derive(Clone, Debug, PartialEq, Eq, With)]
pub struct ParallelFindAllRequest {
    /// Natural-language objective describing entities to discover.
    pub objective: String,
    /// Optional explicit entity type (inferred via `/v1beta/findall/ingest`
    /// when omitted).
    pub candidate_category: Option<String>,
    /// Optional explicit match conditions (inferred via
    /// `/v1beta/findall/ingest` when empty).
    #[bok(iter)]
    pub match_conditions: Vec<FindAllMatchCondition>,
    /// Generator tier (`base`, `core`, `pro`, `preview`; default `core`).
    pub generator: String,
    /// Maximum matched entities (`5..=1000`, default `20`).
    pub match_limit: i64,
    /// Polling interval and timeout bounds.
    pub poll: ResearchPollConfig,
}

impl ParallelFindAllRequest {
    /// Creates a default Parallel `FindAll` request for `objective`.
    #[must_use]
    pub fn new(objective: impl Into<String>) -> Self {
        Self {
            objective: objective.into(),
            candidate_category: None,
            match_conditions: Vec::new(),
            generator: "core".to_owned(),
            match_limit: 20,
            poll: ResearchPollConfig::default(),
        }
    }
}

/// Research provider selected by `lookup research` and the MCP `research` tool.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, EnumStr)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[bok(rename_all = "lowercase", copy, trim, case_insensitive, serde)]
pub enum ResearchProvider {
    /// Exa async `/agent/runs`.
    #[default]
    Exa,
    /// Perplexity async `/v1/async/sonar`.
    Perplexity,
    /// Parallel `/v1/tasks/runs`, `/v1beta/findall/runs`, or synchronous
    /// `/v1/responses`.
    Parallel,
}

impl ResearchProvider {
    /// Returns the default wall-clock timeout for `(provider, mode)`.
    #[must_use]
    pub const fn default_timeout(self, mode: Option<ParallelResearchMode>) -> Duration {
        match (self, mode) {
            (Self::Parallel, Some(ParallelResearchMode::Response)) => Duration::from_secs(60),
            (Self::Exa | Self::Perplexity, _)
            | (
                Self::Parallel,
                None | Some(ParallelResearchMode::Task | ParallelResearchMode::FindAll),
            ) => DEFAULT_RESEARCH_TIMEOUT,
        }
    }
}

/// Concrete upstream endpoint mode that produced a [`ResearchResult`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, EnumStr)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[bok(rename_all = "kebab-case", copy, trim, case_insensitive, serde)]
pub enum ResearchMode {
    /// Exa async `/agent/runs`.
    Agent,
    /// Perplexity async `/v1/async/sonar`.
    AsyncSonar,
    /// Parallel async `/v1/tasks/runs`.
    Task,
    /// Parallel synchronous `/v1/responses`.
    Response,
    /// Parallel async `/v1beta/findall/runs`.
    #[bok(rename = "findall")]
    FindAll,
}

/// Execution mode for `ResearchProvider::Parallel`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, EnumStr)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[bok(rename_all = "lowercase", copy, trim, case_insensitive, serde)]
pub enum ParallelResearchMode {
    /// Async deep task (`POST /v1/tasks/runs` + status/result polling).
    #[default]
    Task,
    /// Synchronous response (`POST /v1/responses`).
    Response,
    /// Async entity discovery (`POST /v1beta/findall/runs` + status/result
    /// polling).
    #[bok(rename = "findall")]
    FindAll,
}

/// Unified request for [`crate::client::LookupClient::research`], `lookup
/// research`, and the MCP `research` tool.
#[derive(Clone, Debug, PartialEq, Eq, With)]
pub struct ResearchRequest {
    /// Research query, prompt, objective, or task input.
    pub query: String,
    /// Target provider (`exa`, `perplexity`, or `parallel`).
    pub provider: ResearchProvider,
    /// Optional execution mode for `parallel` (`task`, `response`, or
    /// `findall`).
    pub mode: Option<ParallelResearchMode>,
    /// Optional Exa effort tier (`minimal`, `low`, `medium`, `high`, `xhigh`,
    /// `auto`, `ultra`).
    pub effort: Option<String>,
    /// Optional model name (Perplexity async sonar or Parallel response).
    pub model: Option<String>,
    /// Optional Parallel task processor or `FindAll` generator tier (default
    /// `core`).
    pub processor: Option<String>,
    /// Optional system prompt / instructions (Exa, Perplexity, or Parallel
    /// response).
    pub system_prompt: Option<String>,
    /// Optional JSON object schema for Exa `/agent/runs`.
    pub output_schema: Option<String>,
    /// Optional entity type for Parallel `FindAll` (`--mode findall`).
    pub candidate_category: Option<String>,
    /// Optional match conditions for Parallel `FindAll` (`--mode findall`).
    #[bok(iter)]
    pub match_conditions: Vec<FindAllMatchCondition>,
    /// Optional match limit (`5..=1000`) for Parallel `FindAll` (`--mode
    /// findall`).
    pub match_limit: Option<i64>,
    /// Polling interval and wall-clock timeout bounds.
    pub poll: ResearchPollConfig,
}

impl ResearchRequest {
    /// Creates a default research request targeting `provider` for `query`.
    #[must_use]
    pub fn new(provider: ResearchProvider, query: impl Into<String>) -> Self {
        Self {
            query: query.into(),
            provider,
            mode: None,
            effort: None,
            model: None,
            processor: None,
            system_prompt: None,
            output_schema: None,
            candidate_category: None,
            match_conditions: Vec::new(),
            match_limit: None,
            poll: ResearchPollConfig::default(),
        }
    }
}

/// Unified completed output returned by
/// [`crate::client::LookupClient::research`], individual research SDK helpers,
/// `lookup research`, and the MCP `research` tool.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct ResearchResult {
    /// Winning research provider (`exa`, `perplexity`, `parallel`).
    pub provider: ResearchProvider,
    /// Concrete endpoint mode (`agent`, `async-sonar`, `task`, `response`).
    pub mode: ResearchMode,
    /// Upstream run or response identifier.
    pub id: String,
    /// Terminal run or response status.
    pub status: String,
    /// Synthesized Markdown or plain-text answer.
    pub content: String,
    /// Optional model or processor tier reported by the provider.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Optional structured JSON output when returned by the provider.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub structured: Option<Value>,
    /// Supporting grounding citations.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub citations: Vec<ResearchCitation>,
    /// Total upstream USD cost when reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
}
