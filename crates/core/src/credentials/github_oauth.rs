//! GitHub App OAuth Device Flow ([RFC 8628](https://datatracker.ietf.org/doc/html/rfc8628))
//! and rotating refresh-token exchange backed by [`super::SecretBroker`].

use std::{
    collections::HashMap,
    fmt,
    sync::Mutex,
    time::{Duration, Instant as StdInstant, SystemTime, UNIX_EPOCH},
};

use reqwest::{
    Client,
    header::{ACCEPT, CONTENT_TYPE},
};
use serde::{Deserialize, Serialize};
use tokio::time::{self, Instant};
use unixd::secrets::Zeroize as _;
use url::{Url, form_urlencoded::Serializer};

use super::{SecretBroker, github::GitHubAuthError, non_empty_env};
use crate::{
    config::{GitHubConfig, normalize_github_host},
    http::read_bounded_utf8,
};

/// Default lead time before token expiry that triggers a single-flight
/// `refresh_token` exchange (120 seconds).
pub const REFRESH_LEAD_SECS: i64 = 120;

/// Timeout applied when fetching the static public App manifest from
/// `[github].oauth_client_id_url`.
const MANIFEST_FETCH_TIMEOUT: Duration = Duration::from_secs(3);

/// Maximum response body accepted from OAuth or manifest endpoints (64 KiB).
const MAX_OAUTH_BODY_BYTES: usize = 64 * 1024;

/// RFC 8628 grant type required by GitHub's Device Flow token endpoint.
const DEVICE_CODE_GRANT_TYPE: &str = "urn:ietf:params:oauth:grant-type:device_code";

/// Persisted GitHub App user-to-server OAuth session stored as JSON inside
/// [`super::SecretBroker`]'s native OS keystore.
///
/// `Debug` redacts access and refresh token material.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitHubOAuthSession {
    /// Normalized GitHub hostname (`github.com` or GHE host).
    pub host: String,
    /// Public GitHub App `client_id` that minted this token.
    pub client_id: String,
    /// Active `ghu_` access token.
    pub access_token: String,
    /// Authorization scheme reported by GitHub (typically `bearer`).
    #[serde(rename = "token_type")]
    pub scheme: String,
    /// Optional Unix timestamp (seconds) when [`Self::access_token`] expires.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
    /// Optional rotating `ghr_` refresh token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    /// Optional Unix timestamp (seconds) when [`Self::refresh_token`] expires.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_token_expires_at: Option<i64>,
}

impl fmt::Debug for GitHubOAuthSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GitHubOAuthSession")
            .field("host", &self.host)
            .field("client_id", &self.client_id)
            .field("access_token", &"<redacted>")
            .field("scheme", &self.scheme)
            .field("expires_at", &self.expires_at)
            .field(
                "refresh_token",
                &self.refresh_token.as_ref().map(|_| "<redacted>"),
            )
            .field("refresh_token_expires_at", &self.refresh_token_expires_at)
            .finish()
    }
}

impl Drop for GitHubOAuthSession {
    fn drop(&mut self) {
        self.access_token.zeroize();
        if let Some(refresh) = &mut self.refresh_token {
            refresh.zeroize();
        }
    }
}

impl GitHubOAuthSession {
    /// Returns `true` when [`Self::access_token`] expires within
    /// [`REFRESH_LEAD_SECS`] of `now_epoch` and a non-empty refresh token is
    /// present.
    #[must_use]
    pub fn needs_refresh(&self, now_epoch: i64) -> bool {
        let has_refresh = self
            .refresh_token
            .as_deref()
            .is_some_and(|token| !token.trim().is_empty());
        if !has_refresh {
            return false;
        }
        self.expires_at
            .is_some_and(|exp| now_epoch.saturating_add(REFRESH_LEAD_SECS) >= exp)
    }

    /// Returns `true` when [`Self::access_token`] is already expired at
    /// `now_epoch`.
    #[must_use]
    pub fn is_expired(&self, now_epoch: i64) -> bool {
        self.expires_at.is_some_and(|exp| now_epoch >= exp)
    }
}

/// Interactive verification prompt displayed to the user during
/// `lookup auth login github`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitHubDevicePrompt {
    /// Browser verification page URL (for example
    /// `https://github.com/login/device`).
    pub verification_uri: String,
    /// One-time user code entered in the browser.
    pub user_code: String,
    /// Lifetime of the device code in seconds.
    pub expires_in: u64,
    /// Minimum polling interval in seconds.
    #[serde(default = "default_poll_interval")]
    pub interval: u64,
}

/// Static JSON manifest hosted at `[github].oauth_client_id_url`.
#[derive(Clone, Debug, Deserialize)]
struct GitHubAppManifest {
    client_id: String,
}

#[derive(Deserialize)]
struct DeviceCodeGrant {
    device_code: String,
}

const fn default_poll_interval() -> u64 {
    5
}

#[derive(Deserialize)]
struct TokenExchangeResponse {
    access_token: Option<String>,
    #[serde(rename = "token_type")]
    scheme: Option<String>,
    expires_in: Option<i64>,
    refresh_token: Option<String>,
    refresh_token_expires_in: Option<i64>,
    error: Option<String>,
    error_description: Option<String>,
    interval: Option<u64>,
}

/// Returns the deterministic OS keystore account name storing the OAuth
/// session for `host` (for example `GITHUB_OAUTH_TOKEN_GITHUB_COM`).
#[must_use]
pub fn oauth_account_name(host: &str) -> String {
    let normalized = normalize_github_host(host);
    let mut suffix = String::with_capacity(normalized.len());
    for ch in normalized.chars() {
        if ch.is_ascii_alphanumeric() {
            suffix.push(ch.to_ascii_uppercase());
        } else {
            suffix.push('_');
        }
    }
    format!("GITHUB_OAUTH_TOKEN_{suffix}")
}

/// Whether process environment variables may be read during lookup.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EnvReadPolicy {
    /// Read process environment variables.
    Enabled,
    /// Ignore process environment variables.
    Disabled,
}

/// Transport scheme policy for GitHub API and manifest origins.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OriginSecurity {
    /// Require `https://` origins (production default).
    HttpsOnly,
    /// Allow `http://` origins for local wiremock test servers.
    AllowInsecureTest,
}

/// Resolves the GitHub App `client_id` for `host` in strict precedence:
/// explicit override, `LOOKUP_GITHUB_CLIENT_ID` environment variable, explicit
/// custom `[github].oauth_client_id`, live `[github].oauth_client_id_url`, and
/// finally the baked `github.com` default when the default manifest URL fails.
///
/// The baked `Lookup Search` client ID and default manifest URL apply only to
/// `github.com`; GitHub Enterprise hosts must supply an explicit client ID or
/// custom manifest URL.
///
/// # Errors
///
/// Returns [`GitHubAuthError::MissingClientId`] if no source supplies a
/// non-empty client ID for `host`, or [`GitHubAuthError::ManifestFetch`] if a
/// custom manifest URL fails or no baked fallback applies.
pub(crate) async fn resolve_oauth_client_id(
    client: &Client,
    config: &GitHubConfig,
    host: &str,
    explicit: Option<&str>,
    env_policy: EnvReadPolicy,
    origin_security: OriginSecurity,
) -> Result<String, GitHubAuthError> {
    let baked_default = GitHubConfig::default();
    resolve_oauth_client_id_with_defaults(
        client,
        config,
        &baked_default,
        host,
        explicit,
        env_policy,
        origin_security,
    )
    .await
}

async fn resolve_oauth_client_id_with_defaults(
    client: &Client,
    config: &GitHubConfig,
    baked_default: &GitHubConfig,
    host: &str,
    explicit: Option<&str>,
    env_policy: EnvReadPolicy,
    origin_security: OriginSecurity,
) -> Result<String, GitHubAuthError> {
    let direct = explicit
        .map(str::trim)
        .filter(|val| !val.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            (env_policy == EnvReadPolicy::Enabled)
                .then(|| non_empty_env("LOOKUP_GITHUB_CLIENT_ID"))
                .flatten()
                .map(|id| id.trim().to_owned())
        });
    if let Some(id) = direct {
        return Ok(id);
    }

    let configured = config.oauth_client_id.trim();
    let default_id = baked_default.oauth_client_id.trim();
    let manifest_url = config.oauth_client_id_url.trim();
    let uses_default_manifest = manifest_url == baked_default.oauth_client_id_url.trim();

    if !configured.is_empty() && configured != default_id {
        Ok(configured.to_owned())
    } else if host != "github.com" {
        if manifest_url.is_empty() || uses_default_manifest {
            Err(GitHubAuthError::MissingClientId)
        } else {
            fetch_client_id_manifest(client, manifest_url, origin_security).await
        }
    } else if manifest_url.is_empty() {
        (!configured.is_empty())
            .then(|| configured.to_owned())
            .ok_or(GitHubAuthError::MissingClientId)
    } else {
        match fetch_client_id_manifest(client, manifest_url, origin_security).await {
            Ok(live_id) => Ok(live_id),
            Err(_) if uses_default_manifest && !configured.is_empty() => Ok(configured.to_owned()),
            Err(err) => Err(err),
        }
    }
}

async fn fetch_client_id_manifest(
    client: &Client,
    manifest_url: &str,
    origin_security: OriginSecurity,
) -> Result<String, GitHubAuthError> {
    let parsed = Url::parse(manifest_url).map_err(|err| GitHubAuthError::InvalidEndpoint {
        url: manifest_url.to_owned(),
        detail: err.to_string(),
    })?;
    (parsed.scheme() == "https" || origin_security != OriginSecurity::HttpsOnly)
        .then_some(())
        .ok_or_else(|| GitHubAuthError::InvalidEndpoint {
            url: manifest_url.to_owned(),
            detail: "manifest URL must use https".to_owned(),
        })?;
    let response = client
        .get(parsed)
        .timeout(MANIFEST_FETCH_TIMEOUT)
        .header(ACCEPT, "application/json")
        .send()
        .await
        .map_err(|err| GitHubAuthError::ManifestFetch {
            url: manifest_url.to_owned(),
            detail: err.to_string(),
        })?;
    let status = response.status();
    status
        .is_success()
        .then_some(())
        .ok_or_else(|| GitHubAuthError::ManifestFetch {
            url: manifest_url.to_owned(),
            detail: format!("HTTP {}", status.as_u16()),
        })?;
    let body = read_small_text(response).await?;
    let manifest: GitHubAppManifest =
        serde_json::from_str(&body).map_err(|err| GitHubAuthError::ManifestFetch {
            url: manifest_url.to_owned(),
            detail: err.to_string(),
        })?;
    let trimmed = manifest.client_id.trim();
    (!trimmed.is_empty())
        .then(|| trimmed.to_owned())
        .ok_or(GitHubAuthError::MissingClientId)
}

/// Runs the full RFC 8628 Device Flow against `oauth_base` (typically
/// `https://github.com`), invoking `on_prompt` once the one-time user code is
/// ready and polling until authorization completes, expires, or is denied.
///
/// # Errors
///
/// Returns [`GitHubAuthError`] on endpoint errors, rejection, denial, or
/// expiry.
pub(crate) async fn run_device_flow<F>(
    client: &Client,
    oauth_base: &str,
    host: &str,
    client_id: &str,
    on_prompt: F,
) -> Result<GitHubOAuthSession, GitHubAuthError>
where
    F: FnOnce(&GitHubDevicePrompt),
{
    let code_url = join_oauth_endpoint(oauth_base, "/login/device/code")?;
    let form_body = Serializer::new(String::new())
        .append_pair("client_id", client_id)
        .finish();
    let code_res = client
        .post(code_url)
        .timeout(Duration::from_secs(15))
        .header(ACCEPT, "application/json")
        .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(form_body)
        .send()
        .await
        .map_err(|source| GitHubAuthError::Http { source })?;
    let status = code_res.status();
    let raw = read_small_text(code_res).await?;
    if !status.is_success() {
        return Err(GitHubAuthError::HttpStatus {
            status: status.as_u16(),
            detail: raw,
        });
    }
    let grant: DeviceCodeGrant =
        serde_json::from_str(&raw).map_err(|err| GitHubAuthError::InvalidResponse {
            detail: err.to_string(),
        })?;
    let mut prompt: GitHubDevicePrompt =
        serde_json::from_str(&raw).map_err(|err| GitHubAuthError::InvalidResponse {
            detail: err.to_string(),
        })?;
    prompt.interval = prompt.interval.max(1);
    on_prompt(&prompt);

    poll_device_token(
        client,
        oauth_base,
        host,
        client_id,
        &grant.device_code,
        prompt.interval,
        prompt.expires_in,
    )
    .await
}

async fn poll_device_token(
    client: &Client,
    oauth_base: &str,
    host: &str,
    client_id: &str,
    device_code: &str,
    initial_interval: u64,
    expires_in: u64,
) -> Result<GitHubOAuthSession, GitHubAuthError> {
    let token_url = join_oauth_endpoint(oauth_base, "/login/oauth/access_token")?;
    let deadline = Instant::now() + Duration::from_secs(expires_in.max(1));
    let mut interval = Duration::from_secs(initial_interval.max(1));

    loop {
        let now = Instant::now();
        let remaining = deadline
            .checked_duration_since(now)
            .filter(|dur| !dur.is_zero())
            .ok_or(GitHubAuthError::DeviceFlowExpired)?;
        time::sleep(interval.min(remaining)).await;

        let form_body = Serializer::new(String::new())
            .append_pair("client_id", client_id)
            .append_pair("device_code", device_code)
            .append_pair("grant_type", DEVICE_CODE_GRANT_TYPE)
            .finish();
        let response = client
            .post(token_url.clone())
            .timeout(Duration::from_secs(15))
            .header(ACCEPT, "application/json")
            .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(form_body)
            .send()
            .await
            .map_err(|source| GitHubAuthError::Http { source })?;
        let status = response.status();
        let raw = read_small_text(response).await?;
        status
            .is_success()
            .then_some(())
            .ok_or_else(|| GitHubAuthError::HttpStatus {
                status: status.as_u16(),
                detail: raw.clone(),
            })?;
        let parsed: TokenExchangeResponse =
            serde_json::from_str(&raw).map_err(|err| GitHubAuthError::InvalidResponse {
                detail: err.to_string(),
            })?;

        match (
            session_from_exchange(host, client_id, &parsed),
            parsed.error.as_deref(),
        ) {
            (Some(session), _) => return Ok(session),
            (None, Some("authorization_pending")) => {}
            (None, Some("slow_down")) => {
                interval = parsed
                    .interval
                    .map_or_else(|| interval + Duration::from_secs(5), Duration::from_secs);
            }
            (None, Some("expired_token")) => return Err(GitHubAuthError::DeviceFlowExpired),
            (None, Some("access_denied")) => return Err(GitHubAuthError::DeviceFlowDenied),
            (None, Some(code)) => {
                return Err(GitHubAuthError::DeviceFlowRejected {
                    code: code.to_owned(),
                    description: parsed.error_description.unwrap_or_default(),
                });
            }
            (None, None) => {
                return Err(GitHubAuthError::InvalidResponse {
                    detail: "token response contained neither access_token nor error".to_owned(),
                });
            }
        }
    }
}

/// Exchanges a rotating GitHub App `refresh_token` for a fresh access and
/// refresh token pair.
///
/// # Errors
///
/// Returns [`GitHubAuthError::RefreshFailed`] or transport errors when the
/// refresh exchange is rejected or malformed.
pub(crate) async fn refresh_oauth_session(
    client: &Client,
    oauth_base: &str,
    current: &GitHubOAuthSession,
) -> Result<GitHubOAuthSession, GitHubAuthError> {
    let refresh_token = current
        .refresh_token
        .as_deref()
        .map(str::trim)
        .filter(|val| !val.is_empty())
        .ok_or_else(|| GitHubAuthError::RefreshFailed {
            detail: "stored session has no refresh_token".to_owned(),
        })?;
    let token_url = join_oauth_endpoint(oauth_base, "/login/oauth/access_token")?;
    let form_body = Serializer::new(String::new())
        .append_pair("client_id", &current.client_id)
        .append_pair("grant_type", "refresh_token")
        .append_pair("refresh_token", refresh_token)
        .finish();
    let response = client
        .post(token_url)
        .timeout(Duration::from_secs(15))
        .header(ACCEPT, "application/json")
        .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(form_body)
        .send()
        .await
        .map_err(|source| GitHubAuthError::Http { source })?;
    let status = response.status();
    let raw = read_small_text(response).await?;
    status
        .is_success()
        .then_some(())
        .ok_or_else(|| GitHubAuthError::RefreshFailed {
            detail: format!("HTTP {}: {raw}", status.as_u16()),
        })?;
    let parsed: TokenExchangeResponse =
        serde_json::from_str(&raw).map_err(|err| GitHubAuthError::InvalidResponse {
            detail: err.to_string(),
        })?;
    session_from_exchange(&current.host, &current.client_id, &parsed).ok_or_else(|| {
        let code = parsed.error.unwrap_or_else(|| "unknown_error".to_owned());
        let desc = parsed.error_description.unwrap_or_default();
        let detail = if desc.is_empty() { code } else { format!("{code}: {desc}") };
        GitHubAuthError::RefreshFailed { detail }
    })
}

fn session_from_exchange(
    host: &str,
    client_id: &str,
    parsed: &TokenExchangeResponse,
) -> Option<GitHubOAuthSession> {
    let access_token = parsed
        .access_token
        .as_deref()
        .map(str::trim)
        .filter(|val| !val.is_empty())?;
    let now = current_unix_epoch();
    let expires_at = parsed
        .expires_in
        .filter(|secs| *secs > 0)
        .map(|secs| now.saturating_add(secs));
    let refresh_token = parsed
        .refresh_token
        .as_deref()
        .map(str::trim)
        .filter(|val| !val.is_empty())
        .map(str::to_owned);
    let refresh_token_expires_at = parsed
        .refresh_token_expires_in
        .filter(|secs| *secs > 0)
        .map(|secs| now.saturating_add(secs));
    Some(GitHubOAuthSession {
        host: normalize_github_host(host),
        client_id: client_id.to_owned(),
        access_token: access_token.to_owned(),
        scheme: parsed.scheme.clone().unwrap_or_else(|| "bearer".to_owned()),
        expires_at,
        refresh_token,
        refresh_token_expires_at,
    })
}

fn join_oauth_endpoint(base: &str, path: &str) -> Result<Url, GitHubAuthError> {
    let trimmed = base.trim().trim_end_matches('/');
    Url::parse(&format!("{trimmed}{path}")).map_err(|err| GitHubAuthError::InvalidEndpoint {
        url: format!("{trimmed}{path}"),
        detail: err.to_string(),
    })
}

async fn read_small_text(response: reqwest::Response) -> Result<String, GitHubAuthError> {
    let deadline = StdInstant::now() + Duration::from_secs(15);
    let (text, truncated) = read_bounded_utf8(response, deadline, MAX_OAUTH_BODY_BYTES)
        .await
        .map_err(|err| GitHubAuthError::InvalidResponse {
            detail: err.to_string(),
        })?;
    if truncated {
        return Err(GitHubAuthError::InvalidResponse {
            detail: "response exceeded 64 KiB cap".to_owned(),
        });
    }
    Ok(text)
}

/// Returns the current Unix timestamp in seconds.
#[must_use]
pub(crate) fn current_unix_epoch() -> i64 {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |dur| dur.as_secs());
    i64::try_from(secs).unwrap_or(i64::MAX)
}

/// Whether a fresh keystore read honors or bypasses the broker's negative
/// cache.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FreshReadMode {
    /// Return `Ok(None)` immediately when the account is negatively cached.
    HonorNegativeCache,
    /// Query the underlying keystore backend unconditionally.
    BypassNegativeCache,
}

#[derive(Clone)]
pub(crate) struct RetainedOAuthSession {
    pub(crate) session: GitHubOAuthSession,
    pub(crate) superseded_refresh_token: Option<String>,
}

pub(crate) async fn load_latest_oauth_session(
    in_memory: &Mutex<HashMap<String, RetainedOAuthSession>>,
    broker: &SecretBroker,
    host_key: &str,
    account: &str,
    mode: FreshReadMode,
) -> Option<GitHubOAuthSession> {
    let retained = in_memory
        .lock()
        .ok()
        .and_then(|guard| guard.get(host_key).cloned());
    let effective_mode = if retained.is_some() { FreshReadMode::BypassNegativeCache } else { mode };
    match broker
        .get_stored_account_fresh(account, effective_mode)
        .await
    {
        Ok(Some(mut raw)) => {
            let parsed = serde_json::from_str::<GitHubOAuthSession>(&raw).ok();
            raw.zeroize();
            match (parsed, retained) {
                (Some(stored), Some(ret))
                    if ret.superseded_refresh_token.is_some()
                        && stored.refresh_token == ret.superseded_refresh_token =>
                {
                    Some(ret.session)
                }
                (Some(stored), Some(_)) => {
                    if let Ok(mut guard) = in_memory.lock() {
                        guard.remove(host_key);
                    }
                    Some(stored)
                }
                (Some(stored), None) => Some(stored),
                (None, ret) => ret.map(|entry| entry.session),
            }
        }
        Ok(None) => {
            if retained.is_some()
                && let Ok(mut guard) = in_memory.lock()
            {
                guard.remove(host_key);
            }
            None
        }
        Err(_) => {
            if let Some(entry) = retained {
                return Some(entry.session);
            }
            let mut raw = broker.get_stored_account(account).await?;
            let parsed = serde_json::from_str::<GitHubOAuthSession>(&raw).ok();
            raw.zeroize();
            parsed
        }
    }
}

pub(crate) async fn persist_or_retain_oauth_session(
    in_memory: &Mutex<HashMap<String, RetainedOAuthSession>>,
    broker: &SecretBroker,
    host_key: &str,
    account: &str,
    updated: &GitHubOAuthSession,
    superseded_refresh_token: Option<String>,
) {
    let persisted = match serde_json::to_string(updated) {
        Ok(mut serialized) => {
            let res = broker.set_stored_account(account, &serialized).await;
            serialized.zeroize();
            res.is_ok()
        }
        Err(_) => false,
    };
    if let Ok(mut guard) = in_memory.lock() {
        if persisted {
            guard.remove(host_key);
        } else {
            let preserved = guard
                .get(host_key)
                .and_then(|entry| entry.superseded_refresh_token.clone())
                .or(superseded_refresh_token);
            guard.insert(
                host_key.to_owned(),
                RetainedOAuthSession {
                    session: updated.clone(),
                    superseded_refresh_token: preserved,
                },
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use reqwest::Client;

    use super::{
        EnvReadPolicy, GitHubAuthError, OriginSecurity, resolve_oauth_client_id_with_defaults,
    };
    use crate::config::GitHubConfig;

    #[tokio::test]
    async fn default_manifest_failure_falls_back_on_github_com_only() {
        let client = Client::new();
        let baked = GitHubConfig::default()
            .with_oauth_client_id("Iv23liBakedTest01")
            .with_oauth_client_id_url("http://127.0.0.1:1/github-app.json");
        let run = |host| {
            resolve_oauth_client_id_with_defaults(
                &client,
                &baked,
                &baked,
                host,
                None,
                EnvReadPolicy::Disabled,
                OriginSecurity::AllowInsecureTest,
            )
        };
        assert_eq!(run("github.com").await.unwrap(), "Iv23liBakedTest01");
        assert!(matches!(
            run("ghe.example.test").await,
            Err(GitHubAuthError::MissingClientId)
        ));
    }
}
