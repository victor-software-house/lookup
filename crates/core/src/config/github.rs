//! GitHub authentication, API host, and Device Flow configuration (`[github]`).

use std::time::Duration;

use bok::{Defaults, With};
use serde::Deserialize;
use unixd::os::duration::deserialize as deserialize_duration;
use url::Url;

use super::ConfigError;

/// GitHub host, API origin, Device Flow OAuth, and `gh` CLI fallback settings
/// (`[github]`).
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Defaults, With)]
#[bok(file = "src/assets/defaults.toml", section = "github")]
#[serde(default, deny_unknown_fields)]
pub struct GitHubConfig {
    /// Default GitHub hostname (`github.com` or a GitHub Enterprise host).
    pub host: String,
    /// Optional explicit GitHub REST API base URL for [`Self::host`]
    /// (defaults to `https://api.github.com` for `github.com` or
    /// `https://{host}/api/v3` for enterprise hosts).
    pub api_base: Option<String>,
    /// Public GitHub App OAuth `client_id` used by `lookup auth login github`.
    /// Overridable via `LOOKUP_GITHUB_CLIENT_ID` or `--client-id`.
    pub oauth_client_id: String,
    /// Optional static HTTPS manifest URL returning `{"client_id": "..."}`,
    /// checked to pick up live client ID rotations when `oauth_client_id` is
    /// empty or left at the baked default.
    pub oauth_client_id_url: String,
    /// Allow falling back to a bounded `gh auth token --hostname <host>`
    /// subprocess when env, keystore, and `gh` `hosts.yml` yield no token
    /// (default `true`).
    pub gh_cli_fallback: bool,
    /// Hard timeout applied to `gh auth token` fallback calls (default `2s`).
    #[serde(deserialize_with = "deserialize_duration")]
    pub gh_cli_timeout: Duration,
}

impl GitHubConfig {
    /// Returns [`Self::host`] trimmed and lowercased, defaulting to
    /// `github.com` if blank.
    #[must_use]
    pub fn normalized_host(&self) -> String {
        normalize_github_host(&self.host)
    }

    /// Returns the REST API base URL for `host` (`https://api.github.com` for
    /// `github.com`, `https://{host}/api/v3` for enterprise hosts, or
    /// [`Self::api_base`] when `host` matches [`Self::host`]).
    #[must_use]
    pub fn effective_api_base(&self, host: &str) -> String {
        let normalized = normalize_github_host(host);
        if normalized == self.normalized_host()
            && let Some(explicit) = self.api_base.as_deref()
            && !explicit.trim().is_empty()
        {
            return explicit.trim().trim_end_matches('/').to_owned();
        }
        default_api_base_for_host(&normalized)
    }

    /// Validates all `[github]` fields after TOML deserialization.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError::Invalid`] if `host` is invalid, `api_base` is
    /// malformed, `oauth_client_id_url` is not a valid `https://` URL when
    /// non-empty, or `gh_cli_timeout` is zero while fallback is enabled.
    pub(super) fn validate(&self) -> Result<(), ConfigError> {
        let host = self.host.trim();
        if host.is_empty()
            || host.contains(['/', '?', '#', '@', ' ', '\t', '\n', '\r'])
            || host.contains("://")
        {
            return Err(ConfigError::Invalid {
                key: "github.host",
                message: "must be a bare hostname such as `github.com`".to_owned(),
            });
        }
        if let Some(raw_base) = self.api_base.as_deref() {
            let trimmed = raw_base.trim();
            if trimmed.is_empty() {
                return Err(ConfigError::Invalid {
                    key: "github.api_base",
                    message: "must not be empty when set".to_owned(),
                });
            }
            let parsed = Url::parse(trimmed).map_err(|err| ConfigError::Invalid {
                key: "github.api_base",
                message: format!("invalid URL: {err}"),
            })?;
            if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
                return Err(ConfigError::Invalid {
                    key: "github.api_base",
                    message: "must use http or https with a host".to_owned(),
                });
            }
        }
        let manifest_url = self.oauth_client_id_url.trim();
        if !manifest_url.is_empty() {
            let parsed = Url::parse(manifest_url).map_err(|err| ConfigError::Invalid {
                key: "github.oauth_client_id_url",
                message: format!("invalid URL: {err}"),
            })?;
            if parsed.scheme() != "https" || parsed.host_str().is_none() {
                return Err(ConfigError::Invalid {
                    key: "github.oauth_client_id_url",
                    message: "must be an https:// URL".to_owned(),
                });
            }
        }
        if self.gh_cli_fallback && self.gh_cli_timeout.is_zero() {
            return Err(ConfigError::Invalid {
                key: "github.gh_cli_timeout",
                message: "must be greater than zero when `github.gh_cli_fallback` is enabled"
                    .to_owned(),
            });
        }
        Ok(())
    }
}

/// Normalizes a GitHub hostname to lowercase without surrounding whitespace or
/// a leading `www.` prefix.
#[must_use]
pub fn normalize_github_host(raw: &str) -> String {
    let trimmed = raw.trim().to_ascii_lowercase();
    let stripped = trimmed.strip_prefix("www.").unwrap_or(&trimmed);
    if stripped.is_empty() { "github.com".to_owned() } else { stripped.to_owned() }
}

/// Returns the canonical REST API base URL for a normalized GitHub host.
#[must_use]
pub fn default_api_base_for_host(normalized_host: &str) -> String {
    if normalized_host == "github.com" {
        "https://api.github.com".to_owned()
    } else {
        format!("https://{normalized_host}/api/v3")
    }
}
