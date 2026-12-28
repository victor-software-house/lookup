//! MCP `decide` tool schema and handler.

use std::collections::BTreeMap;
use std::time::Duration;

use lookup_core::cache::{CachePolicy, PaidMode};
use lookup_core::client::{DecideCallOptions, LookupClient};
use lookup_core::config::DecideProvider;
use lookup_core::decisions::{DecisionQuestion, parse_decision_specs, parse_questions_json};
use rmcp::ErrorData as McpError;
use rmcp::model::{CallToolResult, ContentBlock};
use rmcp::schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;

use crate::render::render_decide_markdown;
use crate::schema::DecideToolOutput;
use crate::store::{SessionArtifactStore, SessionPageStore};
use crate::{record_artifact_block, structured_success_with_blocks, tool_error};

/// Input parameters for the MCP `decide` tool.
#[derive(Clone, Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
#[serde(deny_unknown_fields)]
pub struct DecideToolParams {
    /// Inline text state to evaluate (mutually exclusive with `page_id`).
    #[serde(default)]
    pub state: Option<String>,
    /// Retained `lookup://pages/<id>` (or legacy `lookup-page://<id>`) URI or
    /// page ID from an earlier `fetch` call whose full body becomes the
    /// evaluated state.
    #[serde(default)]
    pub page_id: Option<String>,
    /// Questions to evaluate in one batched call: either a JSON object mapping
    /// question names to typed `{ "type": "noul"|"choice"|"score", ... }`
    /// definitions, or an array of shorthand spec strings.
    pub questions: Value,
    /// Optional explicit decider provider (`typesafe`, `perplexity`,
    /// `parallel`).
    #[serde(default)]
    pub provider: Option<String>,
    /// Optional explicit model override.
    #[serde(default)]
    pub model: Option<String>,
    /// Request timeout in seconds (1 to 60; defaults to 30 s).
    #[serde(default)]
    pub timeout_secs: Option<u64>,
    /// Disable paid decider providers.
    #[serde(default)]
    pub no_paid: bool,
    /// Bypass fresh cache reads.
    #[serde(default)]
    pub refresh: bool,
}

enum StateSource<'a> {
    Inline(String),
    Page(&'a str),
}

pub(crate) async fn run_decide_tool(
    client: &LookupClient,
    pages: &SessionPageStore,
    artifacts: &SessionArtifactStore,
    params: DecideToolParams,
) -> Result<CallToolResult, McpError> {
    let inline_state = params.state.filter(|text| !text.trim().is_empty());
    let page_id = params
        .page_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty());
    let source = match (inline_state, page_id) {
        (Some(text), None) => StateSource::Inline(text),
        (None, Some(id)) => StateSource::Page(id),
        (Some(_), Some(_)) | (None, None) => {
            return Err(McpError::invalid_params(
                "provide exactly one of `state` or `page_id`",
                None,
            ));
        }
    };

    let provider = match params.provider.as_deref() {
        Some(raw) => Some(
            raw.parse::<DecideProvider>()
                .map_err(|err| McpError::invalid_params(err.to_string(), None))?,
        ),
        None => None,
    };
    let questions =
        decode_questions(&params.questions).map_err(|msg| McpError::invalid_params(msg, None))?;

    let state = match source {
        StateSource::Inline(text) => text,
        StateSource::Page(id) => {
            let Some(found) = pages.get(id) else {
                return Ok(tool_error(
                    "page_not_found",
                    &format!("page `{id}` is no longer in the session store; fetch the URL again"),
                ));
            };
            found.result.body
        }
    };

    let opts = DecideCallOptions {
        state,
        questions,
        provider,
        model: params.model,
        timeout: params
            .timeout_secs
            .map(|secs| Duration::from_secs(secs.clamp(1, 60))),
        paid: if params.no_paid { PaidMode::Disabled } else { PaidMode::Allowed },
        cache_policy: if params.refresh { CachePolicy::Refresh } else { CachePolicy::Normal },
    };

    match client.decide(opts).await {
        Ok(result) => {
            let title = format!(
                "decide: {} ({} questions)",
                result.provider,
                result.answers.len()
            );
            let output = DecideToolOutput::from(result.clone());
            let mut structured = serde_json::to_value(&output).unwrap_or(Value::Null);
            let (artifact_uri, artifact_link) =
                record_artifact_block(artifacts, "decide", title, &mut structured);
            let text = render_decide_markdown(&result, artifact_uri.as_deref());
            let mut blocks = vec![ContentBlock::text(text)];
            if let Some(link) = artifact_link {
                blocks.push(link);
            }
            Ok(structured_success_with_blocks(blocks, structured))
        }
        Err(err) => Ok(tool_error("decide_failed", &err.to_string())),
    }
}

fn decode_questions(value: &Value) -> Result<BTreeMap<String, DecisionQuestion>, String> {
    match value {
        Value::Object(_) => {
            let raw = serde_json::to_string(value).map_err(|err| err.to_string())?;
            parse_questions_json(&raw)
        }
        Value::Array(items) => {
            let mut specs = Vec::with_capacity(items.len());
            for item in items {
                let Some(text) = item.as_str() else {
                    return Err(
                        "when `questions` is an array, every item must be a spec string".to_owned(),
                    );
                };
                specs.push(text.to_owned());
            }
            if specs.is_empty() {
                return Err("`questions` must contain at least one question".to_owned());
            }
            parse_decision_specs(&specs)
        }
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => Err(
            "`questions` must be a JSON object of named typed questions or an array of spec strings"
                .to_owned(),
        ),
    }
}
