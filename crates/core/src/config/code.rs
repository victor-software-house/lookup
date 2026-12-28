//! Multi-engine public code search configuration (`[code]`).

use bok::With;
use serde::Deserialize;
use url::Url;

use super::{ConfigError, EmptyPolicy, parse_provider_list};
use crate::providers::CodeProvider;

/// Default official `grep.app` MCP Streamable HTTP endpoint.
pub const DEFAULT_GREP_APP_MCP_URL: &str = "https://mcp.grep.app";

/// Default public Sourcegraph endpoint.
pub const DEFAULT_SOURCEGRAPH_ENDPOINT: &str = "https://sourcegraph.com";

/// Default GitLab instance base URL.
pub const DEFAULT_GITLAB_BASE_URL: &str = "https://gitlab.com";

/// Default maximum hits returned by `lookup code`.
pub const DEFAULT_CODE_LIMIT: u64 = 10;

/// Maximum hits accepted by `lookup code`.
pub const MAX_CODE_LIMIT: u64 = 30;

/// Default code-search provider order (`grep-app` free MCP first, then
/// authenticated GitHub, Sourcegraph, GitLab, and paid Firecrawl developer
/// search).
#[must_use]
pub fn default_code_order() -> Vec<CodeProvider> {
    vec![
        CodeProvider::GrepApp,
        CodeProvider::GitHub,
        CodeProvider::Sourcegraph,
        CodeProvider::GitLab,
        CodeProvider::Firecrawl,
    ]
}

/// Code search provider ordering and engine endpoints (`[code]`).
#[derive(Clone, Debug, PartialEq, Eq, With)]
pub struct CodeConfig {
    /// Ordered code-search providers tried until one returns hits.
    #[bok(iter)]
    pub order: Vec<CodeProvider>,
    /// Default result limit (1 to 30; default `10`).
    pub default_limit: u64,
    /// Official `grep.app` MCP Streamable HTTP URL.
    pub grep_app_mcp_url: String,
    /// Sourcegraph instance base URL (overridden by `SRC_ENDPOINT`).
    pub sourcegraph_endpoint: String,
    /// GitLab instance base URL (overridden by `GITLAB_HOST`).
    pub gitlab_base_url: String,
}

impl Default for CodeConfig {
    fn default() -> Self {
        Self {
            order: default_code_order(),
            default_limit: DEFAULT_CODE_LIMIT,
            grep_app_mcp_url: DEFAULT_GREP_APP_MCP_URL.to_owned(),
            sourcegraph_endpoint: DEFAULT_SOURCEGRAPH_ENDPOINT.to_owned(),
            gitlab_base_url: DEFAULT_GITLAB_BASE_URL.to_owned(),
        }
    }
}

/// Raw deserializable `[code]` section validated into [`CodeConfig`].
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawCodeConfig {
    pub order: Option<Vec<String>>,
    pub default_limit: Option<u64>,
    pub grep_app_mcp_url: Option<String>,
    pub sourcegraph_endpoint: Option<String>,
    pub gitlab_base_url: Option<String>,
}

impl RawCodeConfig {
    pub(super) fn resolve(self) -> Result<CodeConfig, ConfigError> {
        let defaults = CodeConfig::default();
        let order = match self.order {
            Some(list) => {
                parse_provider_list::<CodeProvider>("code.order", &list, EmptyPolicy::Reject)?
            }
            None => defaults.order,
        };
        let default_limit = self.default_limit.unwrap_or(defaults.default_limit);
        if !(1..=MAX_CODE_LIMIT).contains(&default_limit) {
            return Err(ConfigError::Invalid {
                key: "code.default_limit",
                message: format!("must be between 1 and {MAX_CODE_LIMIT}"),
            });
        }
        let grep_app_mcp_url = validate_endpoint_url(
            "code.grep_app_mcp_url",
            self.grep_app_mcp_url,
            defaults.grep_app_mcp_url,
        )?;
        let sourcegraph_endpoint = validate_endpoint_url(
            "code.sourcegraph_endpoint",
            self.sourcegraph_endpoint,
            defaults.sourcegraph_endpoint,
        )?;
        let gitlab_base_url = validate_endpoint_url(
            "code.gitlab_base_url",
            self.gitlab_base_url,
            defaults.gitlab_base_url,
        )?;
        Ok(CodeConfig {
            order,
            default_limit,
            grep_app_mcp_url,
            sourcegraph_endpoint,
            gitlab_base_url,
        })
    }
}

pub(super) fn validate_endpoint_url(
    key: &'static str,
    raw: Option<String>,
    default: String,
) -> Result<String, ConfigError> {
    let Some(candidate) = raw else {
        return Ok(default);
    };
    let trimmed = candidate.trim().trim_end_matches('/');
    let parsed = Url::parse(trimmed).map_err(|err| ConfigError::Invalid {
        key,
        message: format!("invalid URL: {err}"),
    })?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return Err(ConfigError::Invalid {
            key,
            message: "must use http or https with a host".to_owned(),
        });
    }
    Ok(trimmed.to_owned())
}
