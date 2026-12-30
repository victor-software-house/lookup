//! MCP `extract` and `research` tool parameters, registration, and handlers.

use std::{collections::HashSet, time::Duration};

use lookup_core::{
    cache::PaidMode,
    client::LookupClient,
    firecrawl_batch::FirecrawlExtractRequest,
    research::{
        DEFAULT_RESEARCH_POLL_INTERVAL, FindAllMatchCondition, ParallelResearchMode,
        ResearchPollConfig, ResearchProvider, ResearchRequest,
    },
};
use rmcp::{
    ErrorData as McpError,
    model::{CallToolResult, ContentBlock, Tool},
    schemars::JsonSchema,
};
use serde::Deserialize;
use serde_json::Value;

use crate::{
    LookupMcpServer, ToolBehavior, build_tool, record_artifact_block,
    render::{render_extract_markdown, render_research_markdown},
    schema::{ExtractToolOutput, ResearchToolOutput},
    store::SessionArtifactStore,
    structured_success_with_blocks, tool_error,
};

impl LookupMcpServer {
    /// Executes the MCP `extract` tool (Firecrawl v2 `/extract`).
    ///
    /// # Errors
    ///
    /// Returns [`McpError`] only on invalid parameters; upstream extraction
    /// errors are returned as tool-level `CallToolResult::error`.
    pub async fn execute_extract(
        &self,
        params: ExtractToolParams,
    ) -> Result<CallToolResult, McpError> {
        run_extract_tool(&self.client, &self.artifacts, params).await
    }

    /// Executes the MCP `research` tool (Exa `/agent/runs`, Perplexity
    /// `/v1/async/sonar`, Parallel `/v1/tasks/runs`, or Parallel
    /// `/v1/responses`).
    ///
    /// # Errors
    ///
    /// Returns [`McpError`] only on invalid parameters; upstream research
    /// failures or timeouts are returned as tool-level `CallToolResult::error`.
    pub async fn execute_research(
        &self,
        params: ResearchToolParams,
    ) -> Result<CallToolResult, McpError> {
        run_research_tool(&self.client, &self.artifacts, params).await
    }
}

/// Input parameters for the MCP `extract` tool (Firecrawl v2 `/extract`).
#[derive(Clone, Debug, Default, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
#[serde(deny_unknown_fields)]
pub struct ExtractToolParams {
    /// Target URLs or URL globs to extract structured data from (1 to 20).
    pub urls: Vec<String>,
    /// Natural-language extraction prompt.
    #[serde(default)]
    pub prompt: Option<String>,
    /// Optional JSON object schema describing the fields to extract.
    #[serde(default)]
    pub schema: Option<String>,
    /// Per-request HTTP timeout in seconds (`1..=180`).
    #[serde(default)]
    pub timeout_secs: Option<u64>,
    /// Disable paid provider requests.
    #[serde(default)]
    pub no_paid: bool,
}

/// Input parameters for the MCP `research` tool (Exa `/agent/runs`, Perplexity
/// `/v1/async/sonar`, Parallel `/v1/tasks/runs`, and Parallel `/v1/responses`).
#[derive(Clone, Debug, Default, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
#[serde(deny_unknown_fields)]
pub struct ResearchToolParams {
    /// Research query, prompt, objective, or task input.
    pub query: String,
    /// Research provider (`exa`, `perplexity`, `parallel`; default `exa`).
    #[serde(default)]
    pub provider: Option<String>,
    /// Optional execution mode for `parallel` (`task`, `response`, or
    /// `findall`).
    #[serde(default)]
    pub mode: Option<String>,
    /// Optional Exa effort tier (`minimal`, `low`, `medium`, `high`, `xhigh`,
    /// `auto`, `ultra`).
    #[serde(default)]
    pub effort: Option<String>,
    /// Optional model name (Perplexity async sonar or Parallel response).
    #[serde(default)]
    pub model: Option<String>,
    /// Optional Parallel task processor or `FindAll` generator tier (default
    /// `core`).
    #[serde(default)]
    pub processor: Option<String>,
    /// Optional system prompt or instructions.
    #[serde(default)]
    pub system_prompt: Option<String>,
    /// Optional JSON object schema for Exa `/agent/runs`.
    #[serde(default)]
    pub output_schema: Option<String>,
    /// Optional entity type for Parallel `FindAll` (`mode = "findall"`).
    #[serde(default, rename = "entity_type")]
    pub candidate_category: Option<String>,
    /// Optional match conditions (`name: description` or description) for
    /// Parallel `FindAll` (`mode = "findall"`).
    #[serde(default)]
    pub match_conditions: Vec<String>,
    /// Optional maximum matched entities (`5..=1000`) for Parallel `FindAll`
    /// (`mode = "findall"`).
    #[serde(default)]
    pub match_limit: Option<i64>,
    /// Optional polling interval in milliseconds (`10..=30000`, default 1000).
    #[serde(default)]
    pub poll_interval_ms: Option<u64>,
    /// Optional overall wall-clock timeout in seconds (`1..=600`).
    #[serde(default)]
    pub timeout_secs: Option<u64>,
    /// Disable paid provider requests.
    #[serde(default)]
    pub no_paid: bool,
}

pub(crate) fn append_tools(enabled: &HashSet<String>, tools: &mut Vec<Tool>) {
    if enabled.contains("extract") {
        tools.push(build_tool::<ExtractToolParams, ExtractToolOutput>(
            "extract",
            "Structured URL Extraction",
            "Extract structured JSON fields from one or more URLs via Firecrawl /extract with a natural-language prompt and optional JSON object schema.",
            ToolBehavior::DynamicWeb,
        ));
    }
    if enabled.contains("research") {
        tools.push(build_tool::<ResearchToolParams, ResearchToolOutput>(
            "research",
            "Bounded Deep Research",
            "Run bounded async or synchronous research across Exa /agent/runs, Perplexity /v1/async/sonar, Parallel /v1/tasks/runs, Parallel /v1beta/findall/runs, and Parallel /v1/responses.",
            ToolBehavior::DynamicWeb,
        ));
    }
}

pub(crate) async fn run_extract_tool(
    client: &LookupClient,
    artifacts: &SessionArtifactStore,
    params: ExtractToolParams,
) -> Result<CallToolResult, McpError> {
    if params.urls.is_empty() || params.urls.len() > 20 {
        return Err(McpError::invalid_params(
            "`urls` must contain between 1 and 20 URLs".to_owned(),
            None,
        ));
    }
    let schema = params
        .schema
        .as_deref()
        .map(|raw| {
            FirecrawlExtractRequest::parse_schema_json(raw)
                .map_err(|err| McpError::invalid_params(err.to_string(), None))
        })
        .transpose()?;
    let request = FirecrawlExtractRequest::new(params.urls)
        .maybe_prompt(params.prompt)
        .maybe_schema(schema)
        .with_timeout(params.timeout_secs.map_or_else(
            || client.config().http.timeout,
            |s| Duration::from_secs(s.clamp(1, 180)),
        ));
    let paid = if params.no_paid { PaidMode::Disabled } else { PaidMode::Allowed };
    match client.firecrawl_extract(request, paid).await {
        Ok(result) => {
            let title = format!("extract ({})", result.job_id);
            let output = ExtractToolOutput::from(result.clone());
            let mut structured = serde_json::to_value(&output).unwrap_or(Value::Null);
            let (artifact_uri, artifact_link) =
                record_artifact_block(artifacts, "extract", title, &mut structured);
            let text = render_extract_markdown(&result, artifact_uri.as_deref());
            let mut blocks = vec![ContentBlock::text(text)];
            if let Some(link) = artifact_link {
                blocks.push(link);
            }
            Ok(structured_success_with_blocks(blocks, structured))
        }
        Err(err) => Ok(tool_error("extract_failed", &err.to_string())),
    }
}

pub(crate) async fn run_research_tool(
    client: &LookupClient,
    artifacts: &SessionArtifactStore,
    params: ResearchToolParams,
) -> Result<CallToolResult, McpError> {
    let provider = match params.provider.as_deref() {
        Some(raw) => raw
            .parse::<ResearchProvider>()
            .map_err(|err| McpError::invalid_params(err.to_string(), None))?,
        None => ResearchProvider::Exa,
    };
    let mode = match params.mode.as_deref() {
        Some(raw) => Some(
            raw.parse::<ParallelResearchMode>()
                .map_err(|err| McpError::invalid_params(err.to_string(), None))?,
        ),
        None => None,
    };
    let default_timeout = provider.default_timeout(mode);
    let poll = ResearchPollConfig {
        poll_interval: params
            .poll_interval_ms
            .map_or(DEFAULT_RESEARCH_POLL_INTERVAL, |ms| {
                Duration::from_millis(ms.clamp(10, 30_000))
            }),
        timeout: params
            .timeout_secs
            .map_or(default_timeout, |s| Duration::from_secs(s.clamp(1, 600))),
    };
    let match_conditions = params
        .match_conditions
        .iter()
        .enumerate()
        .map(|(idx, raw)| {
            FindAllMatchCondition::parse_spec(raw, idx)
                .map_err(|err| McpError::invalid_params(err.to_string(), None))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let request = ResearchRequest::new(provider, params.query)
        .maybe_mode(mode)
        .maybe_effort(params.effort)
        .maybe_model(params.model)
        .maybe_processor(params.processor)
        .maybe_system_prompt(params.system_prompt)
        .maybe_output_schema(params.output_schema)
        .maybe_candidate_category(params.candidate_category)
        .with_match_conditions(match_conditions)
        .maybe_match_limit(params.match_limit)
        .with_poll(poll);
    let paid = if params.no_paid { PaidMode::Disabled } else { PaidMode::Allowed };
    match client.research(request, paid).await {
        Ok(result) => {
            let title = format!(
                "research ({}/{}): {}",
                result.provider.as_str(),
                result.mode.as_str(),
                result.id
            );
            let output = ResearchToolOutput::from(result.clone());
            let mut structured = serde_json::to_value(&output).unwrap_or(Value::Null);
            let (artifact_uri, artifact_link) =
                record_artifact_block(artifacts, "research", title, &mut structured);
            let text = render_research_markdown(&result, artifact_uri.as_deref());
            let mut blocks = vec![ContentBlock::text(text)];
            if let Some(link) = artifact_link {
                blocks.push(link);
            }
            Ok(structured_success_with_blocks(blocks, structured))
        }
        Err(err) => Ok(tool_error("research_failed", &err.to_string())),
    }
}
