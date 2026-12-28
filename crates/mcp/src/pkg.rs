//! MCP `pkg` tool parameters and execution handler.

use std::time::Duration;

use lookup_core::cache::CachePolicy;
use lookup_core::client::{LookupClient, PkgCallOptions};
use lookup_core::config::{MAX_INDEX_LIMIT, PkgProvider};
use lookup_core::pkg::{PkgEcosystem, PkgQuery};
use rmcp::ErrorData as McpError;
use rmcp::model::{CallToolResult, ContentBlock};
use rmcp::schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;

use crate::render::render_pkg_markdown;
use crate::schema::PkgToolOutput;
use crate::store::SessionArtifactStore;
use crate::{record_artifact_block, structured_success_with_blocks, tool_error};

/// Input parameters for the MCP `pkg` tool.
#[derive(Clone, Debug, Default, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
#[serde(deny_unknown_fields)]
pub struct PkgToolParams {
    /// Package name or registry search query.
    pub query: String,
    /// Optional target ecosystem (`cargo`, `npm`, `pypi`, `go`, `maven`,
    /// `nuget`).
    #[serde(default)]
    pub ecosystem: Option<String>,
    /// Optional pinned package version (used by `deps-dev` and `osv`).
    #[serde(default)]
    pub version: Option<String>,
    /// Prioritize security advisory lookup (`osv`, `deps-dev`).
    #[serde(default)]
    pub advisories: bool,
    /// Maximum hits to return (`1..=30`, default `[pkg].default_limit`).
    #[serde(default)]
    pub limit: Option<u64>,
    /// Explicit package provider (`crates-io`, `npm`, `pkg-go-dev`,
    /// `deps-dev`, `osv`).
    #[serde(default)]
    pub provider: Option<String>,
    /// Request timeout in seconds (`1..=45`).
    #[serde(default)]
    pub timeout_secs: Option<u64>,
    /// Bypass fresh cache reads.
    #[serde(default)]
    pub refresh: bool,
}

pub(crate) async fn run_pkg_tool(
    client: &LookupClient,
    artifacts: &SessionArtifactStore,
    params: PkgToolParams,
) -> Result<CallToolResult, McpError> {
    let ecosystem = match params.ecosystem.as_deref() {
        Some(raw) => Some(
            raw.parse::<PkgEcosystem>()
                .map_err(|err| McpError::invalid_params(err.to_string(), None))?,
        ),
        None => None,
    };
    let provider = match params.provider.as_deref() {
        Some(raw) => Some(
            raw.parse::<PkgProvider>()
                .map_err(|err| McpError::invalid_params(err.to_string(), None))?,
        ),
        None => None,
    };
    let limit = params
        .limit
        .unwrap_or_else(|| client.config().pkg.default_limit)
        .clamp(1, MAX_INDEX_LIMIT);
    let mut query = PkgQuery::new(params.query)
        .maybe_ecosystem(ecosystem)
        .maybe_version(params.version)
        .with_limit(limit)
        .with_timeout(params.timeout_secs.map_or_else(
            || client.config().http.timeout,
            |s| Duration::from_secs(s.clamp(1, 45)),
        ));
    query.advisories = params.advisories;

    let opts = PkgCallOptions {
        query,
        provider,
        cache_policy: if params.refresh { CachePolicy::Refresh } else { CachePolicy::Normal },
    };

    match client.pkg(opts).await {
        Ok(result) => {
            let title = format!("pkg ({}): {}", result.method, result.query);
            let output = PkgToolOutput::from(result.clone());
            let mut structured = serde_json::to_value(&output).unwrap_or(Value::Null);
            let (artifact_uri, artifact_link) =
                record_artifact_block(artifacts, "pkg", title, &mut structured);
            let text = render_pkg_markdown(&result, artifact_uri.as_deref());
            let mut blocks = vec![ContentBlock::text(text)];
            if let Some(link) = artifact_link {
                blocks.push(link);
            }
            Ok(structured_success_with_blocks(blocks, structured))
        }
        Err(err) => Ok(tool_error("pkg_failed", &err.to_string())),
    }
}
