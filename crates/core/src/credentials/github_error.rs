//! Structured error type for host-scoped GitHub authentication, OAuth Device
//! Flow, token refresh, and rate-limited REST requests.

use thiserror::Error as ThisError;

use super::CredentialError;

/// Structured error returned by GitHub authentication, OAuth Device Flow, or
/// rate-limited GitHub REST calls. Never contains token bytes.
#[derive(Debug, ThisError)]
pub enum GitHubAuthError {
    /// No GitHub App OAuth `client_id` was configured or available from the
    /// manifest URL.
    #[error(
        "no GitHub App client_id configured (set `--client-id`, `LOOKUP_GITHUB_CLIENT_ID`, or `[github].oauth_client_id`)"
    )]
    MissingClientId,
    /// Endpoint URL was malformed or failed scheme validation.
    #[error("invalid GitHub endpoint URL `{url}`: {detail}")]
    InvalidEndpoint {
        /// Rejected endpoint URL.
        url: String,
        /// Reason the URL was rejected.
        detail: String,
    },
    /// Fetching or parsing the public App manifest URL failed.
    #[error("failed to load GitHub App manifest from `{url}`: {detail}")]
    ManifestFetch {
        /// Manifest URL.
        url: String,
        /// Underlying transport or parse detail.
        detail: String,
    },
    /// GitHub rejected the Device Flow request with an OAuth error code.
    #[error("GitHub device flow rejected ({code}): {description}")]
    DeviceFlowRejected {
        /// OAuth `error` code.
        code: String,
        /// Optional `error_description`.
        description: String,
    },
    /// Device authorization code expired before the user confirmed in the
    /// browser.
    #[error("GitHub device authorization code expired before confirmation")]
    DeviceFlowExpired,
    /// User declined the authorization request in GitHub.
    #[error("GitHub device authorization was denied by the user")]
    DeviceFlowDenied,
    /// Refresh-token exchange failed.
    #[error("GitHub OAuth token refresh failed: {detail}")]
    RefreshFailed {
        /// Provider or HTTP error detail.
        detail: String,
    },
    /// Underlying HTTP client or transport failure.
    #[error("GitHub HTTP error: {source}")]
    Http {
        /// Transport error.
        #[source]
        source: reqwest::Error,
    },
    /// Unexpected non-2xx HTTP status from a GitHub OAuth endpoint.
    #[error("GitHub returned HTTP {status}: {detail}")]
    HttpStatus {
        /// HTTP status code.
        status: u16,
        /// Truncated response body.
        detail: String,
    },
    /// Response JSON did not match the expected OAuth schema.
    #[error("invalid GitHub OAuth response: {detail}")]
    InvalidResponse {
        /// Parse failure detail.
        detail: String,
    },
    /// GitHub API returned `403` rate-limit exhaustion or `429`.
    #[error(
        "GitHub {resource} rate limit reached on {host}{}{}",
        format_rate_limit_wait(*.reset_epoch, *.retry_after_secs),
        if *.authenticated { "" } else { " (run `lookup auth login github` or set `GITHUB_TOKEN` for higher limits)" }
    )]
    RateLimited {
        /// GitHub hostname.
        host: String,
        /// GitHub rate-limit resource bucket (`core`, `search`, ...).
        resource: String,
        /// Optional Unix epoch when the window resets.
        reset_epoch: Option<u64>,
        /// Optional `Retry-After` delay in seconds.
        retry_after_secs: Option<u64>,
        /// Whether the exhausted request carried authentication.
        authenticated: bool,
    },
    /// Underlying OS keystore error.
    #[error(transparent)]
    Credential(#[from] CredentialError),
}

impl GitHubAuthError {
    /// Returns `true` when this error indicates GitHub rate-limit exhaustion.
    #[must_use]
    pub const fn is_rate_limited(&self) -> bool {
        matches!(
            self,
            Self::RateLimited {
                host: _,
                resource: _,
                reset_epoch: _,
                retry_after_secs: _,
                authenticated: _,
            }
        )
    }
}

fn format_rate_limit_wait(reset_epoch: Option<u64>, retry_after_secs: Option<u64>) -> String {
    if let Some(secs) = retry_after_secs {
        return format!(" (retry after {secs}s)");
    }
    if let Some(epoch) = reset_epoch {
        return format!(" (resets at unix {epoch})");
    }
    String::new()
}
