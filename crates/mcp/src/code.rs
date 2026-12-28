//! MCP `code` tool parameters and execution handler.

use std::time::Duration;

use lookup_core::cache::{CachePolicy, PaidMode};
use lookup_core::client::{CodeCallOptions, LookupClient};
use lookup_core::code::{CodeQuery, CodeSearchScope};
use lookup_core::config::{CodeProvider, MAX_CODE_LIMIT};
use rmcp::ErrorData as McpError;
use rmcp::model::{CallToolResult, ContentBlock};
use rmcp::schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;

use crate::render::render_code_markdown;
use crate::schema::CodeToolOutput;
use crate::store::SessionArtifactStore;
use crate::{record_artifact_block, structured_success_with_blocks, tool_error};

/// Input parameters for the MCP `code` tool.
#[derive(Clone, Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
#[serde(deny_unknown_fields)]
pub struct CodeToolParams {
    /// Code pattern or query text.
    pub query: String,
    /// Target scope (`code`, `repos`, `issues`, `commits`; default `code`).
    #[serde(default, rename = "kind")]
    pub scope: Option<String>,
    /// Optional language filter (for example `Rust`, `TypeScript`).
    #[serde(default)]
    pub lang: Option<String>,
    /// Optional repository filter (`owner/repo`).
    #[serde(default)]
    pub repo: Option<String>,
    /// Optional organization or group filter.
    #[serde(default)]
    pub org: Option<String>,
    /// Optional file path filter.
    #[serde(default)]
    pub path: Option<String>,
    /// Interpret query as a regular expression.
    #[serde(default)]
    pub regex: Option<bool>,
    /// Enforce case-sensitive matching.
    #[serde(default)]
    pub case_sensitive: Option<bool>,
    /// Match whole words only.
    #[serde(default)]
    pub whole_word: Option<bool>,
    /// Maximum hits to return (`1..=30`, default `[code].default_limit`).
    #[serde(default)]
    pub limit: Option<u64>,
    /// Explicit code provider (`grep-app`, `github`, `sourcegraph`, `gitlab`,
    /// `firecrawl`).
    #[serde(default)]
    pub provider: Option<String>,
    /// Request timeout in seconds (`1..=45`).
    #[serde(default)]
    pub timeout_secs: Option<u64>,
    /// Disable paid providers (skips Firecrawl developer search).
    #[serde(default)]
    pub no_paid: bool,
    /// Bypass fresh cache reads.
    #[serde(default)]
    pub refresh: bool,
}

pub(crate) async fn run_code_tool(
    client: &LookupClient,
    artifacts: &SessionArtifactStore,
    params: CodeToolParams,
) -> Result<CallToolResult, McpError> {
    let scope = match params.scope.as_deref() {
        Some(raw) => raw
            .parse::<CodeSearchScope>()
            .map_err(|err| McpError::invalid_params(err.to_string(), None))?,
        None => CodeSearchScope::Code,
    };
    let provider = match params.provider.as_deref() {
        Some(raw) => Some(
            raw.parse::<CodeProvider>()
                .map_err(|err| McpError::invalid_params(err.to_string(), None))?,
        ),
        None => None,
    };
    let limit = params
        .limit
        .unwrap_or_else(|| client.config().code.default_limit)
        .clamp(1, MAX_CODE_LIMIT);
    let mut query = CodeQuery::new(params.query)
        .with_scope(scope)
        .maybe_language(params.lang)
        .maybe_repo(params.repo)
        .maybe_org(params.org)
        .maybe_path(params.path)
        .with_limit(limit)
        .with_timeout(params.timeout_secs.map_or_else(
            || client.config().http.timeout,
            |s| Duration::from_secs(s.clamp(1, 45)),
        ));
    query.regex = params.regex.unwrap_or(false);
    query.case_sensitive = params.case_sensitive.unwrap_or(false);
    query.whole_word = params.whole_word.unwrap_or(false);

    let opts = CodeCallOptions {
        query,
        provider,
        paid: if params.no_paid { PaidMode::Disabled } else { PaidMode::Allowed },
        cache_policy: if params.refresh { CachePolicy::Refresh } else { CachePolicy::Normal },
    };

    match client.code(opts).await {
        Ok(result) => {
            let title = format!("code ({}): {}", result.scope.as_str(), result.query);
            let output = CodeToolOutput::from(result.clone());
            let mut structured = serde_json::to_value(&output).unwrap_or(Value::Null);
            let (artifact_uri, artifact_link) =
                record_artifact_block(artifacts, "code", title, &mut structured);
            let text = render_code_markdown(&result, artifact_uri.as_deref());
            let mut blocks = vec![ContentBlock::text(text)];
            if let Some(link) = artifact_link {
                blocks.push(link);
            }
            Ok(structured_success_with_blocks(blocks, structured))
        }
        Err(err) => Ok(tool_error("code_failed", &err.to_string())),
    }
}
