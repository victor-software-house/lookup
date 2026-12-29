//! Host-scoped GitHub token resolution, `gh` CLI discovery, rate-limit
//! tracking, and non-redirecting authenticated REST requests.
//!
//! Token precedence for a normalized host:
//! 1. `LOOKUP_GITHUB_TOKEN` (when `host` matches `[github].host`).
//! 2. `GITHUB_TOKEN` (for `github.com`, or when `GH_HOST` matches `host`).
//! 3. `GH_TOKEN` (for `github.com`, or when `GH_HOST` matches `host`).
//! 4. Stored GitHub App OAuth session in [`SecretBroker`] (`unixd-secrets`),
//!    auto-refreshed under `AsyncSingleFlight` when expiring within 120 s.
//! 5. Stored PAT via [`SecretBroker`] (`ProviderKey::GitHub` -> `GITHUB_TOKEN`,
//!    for `github.com` or `[github].host`).
//! 6. `gh` CLI `hosts.yml` (`oauth_token` under the exact host block).
//! 7. Optional bounded `gh auth token --hostname <host>` subprocess.

use std::collections::{BTreeMap, HashMap};
use std::ffi::OsString;
use std::fmt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use reqwest::Client;
use reqwest::header::{ACCEPT, AUTHORIZATION, HeaderValue};
use serde::{Deserialize, Serialize};
use tokio::{task, time};
use unixd::secrets::Zeroize as _;
use unixd::tokio::AsyncSingleFlight;
use url::Url;

pub use super::gh_cli::parse_gh_hosts_yml;
use super::gh_cli::{read_gh_hosts_token, run_gh_auth_token};
pub use super::github_error::GitHubAuthError;
use super::github_oauth::{
    EnvReadPolicy, GitHubDevicePrompt, GitHubOAuthSession, OriginSecurity, current_unix_epoch,
    oauth_account_name, refresh_oauth_session, resolve_oauth_client_id, run_device_flow,
};
pub use super::github_rate_limit::{
    GitHubRateLimit, GitHubRateLimitTracker, parse_rate_limit_headers,
};
use super::github_rate_limit::{is_rate_limited, parse_retry_after_header};
use super::{ProviderKey, SecretBroker, non_empty_env};
use crate::config::{GitHubConfig, normalize_github_host};
use crate::http::read_bounded_utf8;
use crate::paid_fetch::build_paid_client;

/// GitHub REST API version header attached to every authenticated GitHub call.
pub const GITHUB_API_VERSION: &str = "2022-11-28";

/// Short negative-cache duration when `gh auth token` is missing or fails.
const GH_CLI_NEGATIVE_TTL: Duration = Duration::from_mins(1);

/// Short TTL cache duration for `gh` CLI `hosts.yml` reads (hits and misses).
const GH_HOSTS_CACHE_TTL: Duration = Duration::from_secs(30);

/// Source that supplied a resolved GitHub token.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum GitHubTokenSource {
    /// `LOOKUP_GITHUB_TOKEN` environment variable.
    EnvLookupToken,
    /// `GITHUB_TOKEN` environment variable.
    EnvGitHubToken,
    /// `GH_TOKEN` environment variable.
    EnvGhToken,
    /// Stored GitHub App OAuth session in [`SecretBroker`].
    OAuthKeystore,
    /// Stored PAT resolved through [`SecretBroker`] (`ProviderKey::GitHub`).
    PatBroker,
    /// GitHub CLI `hosts.yml` file (`oauth_token`).
    GhHostsFile,
    /// GitHub CLI `gh auth token --hostname <host>` subprocess.
    GhCli,
}

impl GitHubTokenSource {
    /// Stable human-readable label displayed in `lookup auth status`.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::EnvLookupToken => "env:LOOKUP_GITHUB_TOKEN",
            Self::EnvGitHubToken => "env:GITHUB_TOKEN",
            Self::EnvGhToken => "env:GH_TOKEN",
            Self::OAuthKeystore => "oauth:keystore",
            Self::PatBroker => "pat:broker",
            Self::GhHostsFile => "gh:hosts.yml",
            Self::GhCli => "gh:cli",
        }
    }
}

/// Resolved GitHub credential paired with its target host and provenance.
///
/// `Debug` redacts [`Self::token`] and `Drop` zeroizes it in memory.
#[derive(Clone)]
pub struct ResolvedGitHubToken {
    /// Raw bearer token string.
    pub token: String,
    /// Normalized GitHub host this token is authorized for.
    pub host: String,
    /// Resolution tier that supplied the token.
    pub source: GitHubTokenSource,
}

impl fmt::Debug for ResolvedGitHubToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResolvedGitHubToken")
            .field("host", &self.host)
            .field("source", &self.source)
            .field("token", &"<redacted>")
            .finish()
    }
}

impl Drop for ResolvedGitHubToken {
    fn drop(&mut self) {
        self.token.zeroize();
    }
}

/// Non-sensitive GitHub authentication status reported by `lookup auth status`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitHubAuthStatus {
    /// Normalized GitHub hostname.
    pub host: String,
    /// Effective REST API base URL for [`Self::host`].
    pub api_base: String,
    /// Whether any credential source is currently available.
    pub configured: bool,
    /// Active credential source label (`env:GITHUB_TOKEN`, `oauth:keystore`,
    /// `gh:hosts.yml`, `missing`, ...).
    pub source: String,
    /// Unix epoch expiry when an OAuth session is stored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth_expires_at: Option<i64>,
    /// Recorded rate-limit buckets observed in this process.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub rate_limits: BTreeMap<String, GitHubRateLimit>,
}

/// Parameters for one authenticated GitHub REST `GET` request.
#[derive(Clone, Copy, Debug)]
pub struct GitHubGetRequest<'a> {
    /// `Accept` header value (for example `application/vnd.github+json`).
    pub accept: &'a str,
    /// Overall request deadline.
    pub deadline: Instant,
    /// Header time-to-first-byte timeout.
    pub ttfb_timeout: Duration,
    /// Maximum response body bytes read.
    pub max_body_bytes: usize,
}

#[derive(Clone)]
struct RetainedOAuthSession {
    session: GitHubOAuthSession,
    superseded_refresh_token: Option<String>,
}

/// Host-scoped GitHub credential resolver, Device Flow OAuth manager, and
/// non-redirecting authenticated REST client.
pub struct GitHubAuth {
    config: GitHubConfig,
    broker: Arc<SecretBroker>,
    client: Client,
    oauth_base_override: Option<String>,
    gh_hosts_path_override: Option<PathBuf>,
    gh_program_override: Option<OsString>,
    allow_insecure_origin: bool,
    rate_limits: Arc<GitHubRateLimitTracker>,
    refresh_flights: Arc<AsyncSingleFlight<String, GitHubOAuthSession, String>>,
    in_memory_oauth: Arc<Mutex<HashMap<String, RetainedOAuthSession>>>,
    gh_hosts_cache: Mutex<HashMap<String, (Instant, Option<String>)>>,
    gh_cli_negative: Mutex<HashMap<String, Instant>>,
}

impl fmt::Debug for GitHubAuth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GitHubAuth")
            .field("host", &self.config.host)
            .field("gh_cli_fallback", &self.config.gh_cli_fallback)
            .finish_non_exhaustive()
    }
}

impl GitHubAuth {
    /// Creates a [`GitHubAuth`] backed by `config` and `broker`, using a
    /// dedicated `RedirectPolicy::none()` HTTP client.
    ///
    /// # Errors
    ///
    /// Returns [`GitHubAuthError::Http`] if the TLS client fails to initialize.
    pub fn new(config: GitHubConfig, broker: Arc<SecretBroker>) -> Result<Self, GitHubAuthError> {
        let client = build_paid_client(Duration::from_secs(60))
            .map_err(|source| GitHubAuthError::Http { source })?;
        Ok(Self {
            config,
            broker,
            client,
            oauth_base_override: None,
            gh_hosts_path_override: None,
            gh_program_override: None,
            allow_insecure_origin: false,
            rate_limits: Arc::new(GitHubRateLimitTracker::default()),
            refresh_flights: Arc::new(AsyncSingleFlight::new()),
            in_memory_oauth: Arc::new(Mutex::new(HashMap::new())),
            gh_hosts_cache: Mutex::new(HashMap::new()),
            gh_cli_negative: Mutex::new(HashMap::new()),
        })
    }

    /// Overrides the OAuth base URL (defaults to `https://{host}`) for tests.
    #[must_use]
    pub fn with_oauth_base(mut self, base: impl Into<String>) -> Self {
        self.oauth_base_override = Some(base.into());
        self
    }

    /// Overrides the `gh` CLI `hosts.yml` path for deterministic tests.
    #[must_use]
    pub fn with_gh_hosts_path(mut self, path: PathBuf) -> Self {
        self.gh_hosts_path_override = Some(path);
        self
    }

    /// Overrides the `gh` executable path for deterministic tests.
    #[must_use]
    pub fn with_gh_program(mut self, program: impl Into<OsString>) -> Self {
        self.gh_program_override = Some(program.into());
        self
    }

    /// Permits non-HTTPS `api_base` / `oauth_client_id_url` origin matching
    /// against local test servers (never enabled by default in production).
    #[must_use]
    pub const fn with_insecure_test_origin(mut self) -> Self {
        self.allow_insecure_origin = true;
        self
    }

    /// Returns the shared [`GitHubRateLimitTracker`].
    #[must_use]
    pub fn rate_limits(&self) -> &GitHubRateLimitTracker {
        &self.rate_limits
    }

    /// Returns the active [`GitHubConfig`].
    #[must_use]
    pub const fn config(&self) -> &GitHubConfig {
        &self.config
    }

    /// Checks whether `url` matches the authorized GitHub API origin for
    /// `host` (`https://` required unless [`Self::with_insecure_test_origin`]
    /// was explicitly enabled for tests).
    #[must_use]
    pub fn is_trusted_api_url(&self, host: &str, url: &Url) -> bool {
        if url.scheme() != "https" && !self.allow_insecure_origin {
            return false;
        }
        let expected_base = self.config.effective_api_base(host);
        let Ok(expected) = Url::parse(&expected_base) else {
            return false;
        };
        url.origin() == expected.origin()
    }

    /// Resolves a GitHub token for `host` through the host-scoped precedence
    /// ladder, refreshing an expiring OAuth session via single-flight if
    /// needed.
    pub async fn resolve_token(&self, host: &str) -> Option<ResolvedGitHubToken> {
        let normalized = normalize_github_host(host);

        if let Some(env_token) = self.resolve_env_token(&normalized) {
            return Some(env_token);
        }

        if let Some(oauth_token) = self.resolve_oauth_token(&normalized).await {
            return Some(oauth_token);
        }

        if (normalized == "github.com" || normalized == self.config.normalized_host())
            && let Some(pat) = self.broker.resolve_non_env_key(ProviderKey::GitHub).await
        {
            return Some(ResolvedGitHubToken {
                token: pat,
                host: normalized,
                source: GitHubTokenSource::PatBroker,
            });
        }

        if let Some(token) = self.read_gh_hosts_token_cached(&normalized).await {
            return Some(ResolvedGitHubToken {
                token,
                host: normalized,
                source: GitHubTokenSource::GhHostsFile,
            });
        }

        if self.config.gh_cli_fallback
            && let Some(token) = self.resolve_gh_cli_token(&normalized).await
        {
            return Some(ResolvedGitHubToken {
                token,
                host: normalized,
                source: GitHubTokenSource::GhCli,
            });
        }

        None
    }

    /// Runs an authenticated GitHub REST `GET` over `RedirectPolicy::none()`
    /// when `url` matches the trusted API origin for `host` and a token is
    /// available. Returns `Ok(None)` when unauthenticated or untrusted so
    /// callers can fall back to anonymous fetches, or
    /// `Err(GitHubAuthError::RateLimited)` on rate-limit exhaustion.
    ///
    /// # Errors
    ///
    /// Returns [`GitHubAuthError`] on rate-limit exhaustion or transport
    /// failure.
    pub async fn get_authenticated_text(
        &self,
        host: &str,
        url: &Url,
        request: &GitHubGetRequest<'_>,
    ) -> Result<Option<(String, bool)>, GitHubAuthError> {
        let normalized = normalize_github_host(host);
        if !self.is_trusted_api_url(&normalized, url) {
            return Ok(None);
        }
        let Some(resolved) = self.resolve_token(&normalized).await else {
            return Ok(None);
        };
        let Some(left) = request.deadline.checked_duration_since(Instant::now()) else {
            return Ok(None);
        };
        let header_budget = if request.ttfb_timeout.is_zero() {
            left
        } else {
            left.min(request.ttfb_timeout)
        };
        let Ok(auth_header) = HeaderValue::from_str(&format!("Bearer {}", resolved.token.trim()))
        else {
            return Ok(None);
        };
        let response = time::timeout(
            header_budget,
            self.client
                .get(url.clone())
                .timeout(left)
                .header(ACCEPT, request.accept)
                .header(AUTHORIZATION, auth_header)
                .header("x-github-api-version", GITHUB_API_VERSION)
                .send(),
        )
        .await
        .ok()
        .transpose()
        .map_err(|source| GitHubAuthError::Http { source })?;
        let Some(response) = response else {
            return Ok(None);
        };
        let status = response.status();
        let recorded = self
            .rate_limits
            .record_headers(&normalized, response.headers());
        if is_rate_limited(status, recorded.as_ref()) {
            return Err(GitHubAuthError::RateLimited {
                host: normalized,
                resource: recorded
                    .as_ref()
                    .map_or_else(|| "core".to_owned(), |b| b.resource.clone()),
                reset_epoch: recorded.as_ref().map(|b| b.reset_epoch),
                retry_after_secs: recorded
                    .as_ref()
                    .and_then(|b| b.retry_after_secs)
                    .or_else(|| parse_retry_after_header(response.headers())),
                authenticated: true,
            });
        }
        if !status.is_success() {
            return Ok(None);
        }
        let body = read_bounded_utf8(response, request.deadline, request.max_body_bytes)
            .await
            .ok();
        Ok(body)
    }

    /// Executes GitHub App Device Flow login and stores the resulting session
    /// in [`SecretBroker`].
    ///
    /// # Errors
    ///
    /// Returns [`GitHubAuthError`] on missing client ID, rejected or expired
    /// device flow, or OS keystore failure.
    pub async fn login_device_flow<F>(
        &self,
        host: Option<&str>,
        explicit_client_id: Option<&str>,
        on_prompt: F,
    ) -> Result<GitHubOAuthSession, GitHubAuthError>
    where
        F: FnOnce(&GitHubDevicePrompt),
    {
        let normalized = host.map_or_else(|| self.config.normalized_host(), normalize_github_host);
        let env_policy = if self.broker.reads_process_env() {
            EnvReadPolicy::Enabled
        } else {
            EnvReadPolicy::Disabled
        };
        let origin_security = if self.allow_insecure_origin {
            OriginSecurity::AllowInsecureTest
        } else {
            OriginSecurity::HttpsOnly
        };
        let client_id = resolve_oauth_client_id(
            &self.client,
            &self.config,
            explicit_client_id,
            env_policy,
            origin_security,
        )
        .await?;
        let oauth_base = self.oauth_base_for(&normalized);
        let session = run_device_flow(
            &self.client,
            &oauth_base,
            &normalized,
            &client_id,
            on_prompt,
        )
        .await?;
        let mut serialized =
            serde_json::to_string(&session).map_err(|err| GitHubAuthError::InvalidResponse {
                detail: err.to_string(),
            })?;
        let account = oauth_account_name(&normalized);
        let store_res = self.broker.set_stored_account(&account, &serialized).await;
        serialized.zeroize();
        store_res?;
        if let Ok(mut guard) = self.in_memory_oauth.lock() {
            guard.remove(&normalized);
        }
        Ok(session)
    }

    /// Deletes the stored GitHub OAuth session for `host` (defaulting to
    /// `[github].host`).
    ///
    /// # Errors
    ///
    /// Returns [`GitHubAuthError::Credential`] on keystore delete failure.
    pub async fn logout(&self, host: Option<&str>) -> Result<bool, GitHubAuthError> {
        let normalized = host.map_or_else(|| self.config.normalized_host(), normalize_github_host);
        if let Ok(mut guard) = self.in_memory_oauth.lock() {
            guard.remove(&normalized);
        }
        let account = oauth_account_name(&normalized);
        Ok(self.broker.delete_stored_account(&account).await?)
    }

    /// Reports non-sensitive GitHub auth status for `host` without revealing
    /// token material or spawning interactive prompts.
    pub async fn status(&self, host: Option<&str>) -> GitHubAuthStatus {
        let normalized = host.map_or_else(|| self.config.normalized_host(), normalize_github_host);
        let api_base = self.config.effective_api_base(&normalized);
        let rate_limits = self.rate_limits.snapshot(&normalized);
        let oauth_expires_at = self
            .load_stored_oauth_session(&normalized)
            .await
            .and_then(|session| session.expires_at);

        let (configured, source) = self.inspect_status_source(&normalized).await;
        GitHubAuthStatus {
            host: normalized,
            api_base,
            configured,
            source,
            oauth_expires_at,
            rate_limits,
        }
    }

    async fn inspect_status_source(&self, normalized_host: &str) -> (bool, String) {
        if let Some(env_token) = self.resolve_env_token(normalized_host) {
            return (true, env_token.source.label().to_owned());
        }
        let oauth_account = oauth_account_name(normalized_host);
        if self
            .broker
            .inspect_stored_account(&oauth_account)
            .await
            .is_some()
        {
            return (true, GitHubTokenSource::OAuthKeystore.label().to_owned());
        }
        if (normalized_host == "github.com" || normalized_host == self.config.normalized_host())
            && self
                .broker
                .inspect_non_env_source(ProviderKey::GitHub.env_var())
                .await
                .is_some()
        {
            return (true, GitHubTokenSource::PatBroker.label().to_owned());
        }
        if self
            .read_gh_hosts_token_cached(normalized_host)
            .await
            .is_some()
        {
            return (true, GitHubTokenSource::GhHostsFile.label().to_owned());
        }
        if self.config.gh_cli_fallback && self.resolve_gh_cli_token(normalized_host).await.is_some()
        {
            return (true, GitHubTokenSource::GhCli.label().to_owned());
        }
        (false, "missing".to_owned())
    }

    fn resolve_env_token(&self, normalized_host: &str) -> Option<ResolvedGitHubToken> {
        if !self.broker.reads_process_env() {
            return None;
        }
        if normalized_host == self.config.normalized_host()
            && let Some(token) = non_empty_env("LOOKUP_GITHUB_TOKEN")
        {
            return Some(ResolvedGitHubToken {
                token: token.trim().to_owned(),
                host: normalized_host.to_owned(),
                source: GitHubTokenSource::EnvLookupToken,
            });
        }
        let env_host_matches = normalized_host == "github.com"
            || non_empty_env("GH_HOST")
                .is_some_and(|gh_host| normalize_github_host(&gh_host) == normalized_host);
        if !env_host_matches {
            return None;
        }
        if let Some(token) = non_empty_env("GITHUB_TOKEN") {
            return Some(ResolvedGitHubToken {
                token: token.trim().to_owned(),
                host: normalized_host.to_owned(),
                source: GitHubTokenSource::EnvGitHubToken,
            });
        }
        non_empty_env("GH_TOKEN").map(|token| ResolvedGitHubToken {
            token: token.trim().to_owned(),
            host: normalized_host.to_owned(),
            source: GitHubTokenSource::EnvGhToken,
        })
    }

    async fn load_stored_oauth_session(&self, normalized_host: &str) -> Option<GitHubOAuthSession> {
        let account = oauth_account_name(normalized_host);
        load_latest_oauth_session(
            &self.in_memory_oauth,
            &self.broker,
            normalized_host,
            &account,
        )
        .await
    }

    async fn resolve_oauth_token(&self, normalized_host: &str) -> Option<ResolvedGitHubToken> {
        let session = self.load_stored_oauth_session(normalized_host).await?;
        let now = current_unix_epoch();
        if !session.needs_refresh(now) {
            if session.is_expired(now) {
                return None;
            }
            return Some(ResolvedGitHubToken {
                token: session.access_token.clone(),
                host: normalized_host.to_owned(),
                source: GitHubTokenSource::OAuthKeystore,
            });
        }

        let oauth_base = self.oauth_base_for(normalized_host);
        let client = self.client.clone();
        let broker = Arc::clone(&self.broker);
        let in_memory_oauth = Arc::clone(&self.in_memory_oauth);
        let account = oauth_account_name(normalized_host);
        let flight_key = normalized_host.to_owned();
        let host_key = normalized_host.to_owned();
        let session_for_refresh = session.clone();
        let refreshed = self
            .refresh_flights
            .run(flight_key, move || async move {
                // Re-read inside the single-flight closure so a concurrent
                // rotation does not exchange an already-invalidated refresh
                // token a second time, while still refreshing a rotated
                // session that has since expired.
                let mut base_session = session_for_refresh;
                if let Some(latest) =
                    load_latest_oauth_session(&in_memory_oauth, &broker, &host_key, &account).await
                {
                    let check_now = current_unix_epoch();
                    if !latest.needs_refresh(check_now) && !latest.is_expired(check_now) {
                        return Ok(latest);
                    }
                    if latest.refresh_token != base_session.refresh_token {
                        base_session = latest;
                    }
                }
                let updated = refresh_oauth_session(&client, &oauth_base, &base_session)
                    .await
                    .map_err(|err| err.to_string())?;
                persist_or_retain_oauth_session(
                    &in_memory_oauth,
                    &broker,
                    &host_key,
                    &account,
                    &updated,
                    base_session.refresh_token.clone(),
                )
                .await;
                Ok(updated)
            })
            .await;

        match refreshed {
            Ok(updated) => Some(ResolvedGitHubToken {
                token: updated.access_token.clone(),
                host: normalized_host.to_owned(),
                source: GitHubTokenSource::OAuthKeystore,
            }),
            Err(_) if !session.is_expired(now) => Some(ResolvedGitHubToken {
                token: session.access_token.clone(),
                host: normalized_host.to_owned(),
                source: GitHubTokenSource::OAuthKeystore,
            }),
            Err(_) => None,
        }
    }

    fn oauth_base_for(&self, normalized_host: &str) -> String {
        self.oauth_base_override
            .clone()
            .unwrap_or_else(|| format!("https://{normalized_host}"))
    }

    async fn read_gh_hosts_token_cached(&self, normalized_host: &str) -> Option<String> {
        if let Ok(mut guard) = self.gh_hosts_cache.lock() {
            match guard.get(normalized_host) {
                Some((until, cached)) if Instant::now() < *until => return cached.clone(),
                Some(_) => {
                    guard.remove(normalized_host);
                }
                None => {}
            }
        }
        let override_path = self.gh_hosts_path_override.clone();
        let host_owned = normalized_host.to_owned();
        let token = task::spawn_blocking(move || {
            read_gh_hosts_token(override_path.as_deref(), &host_owned)
        })
        .await
        .ok()
        .flatten();
        if let Ok(mut guard) = self.gh_hosts_cache.lock() {
            guard.insert(
                normalized_host.to_owned(),
                (Instant::now() + GH_HOSTS_CACHE_TTL, token.clone()),
            );
        }
        token
    }

    async fn resolve_gh_cli_token(&self, normalized_host: &str) -> Option<String> {
        if self.is_gh_cli_negatively_cached(normalized_host) {
            return None;
        }
        let program = self
            .gh_program_override
            .clone()
            .unwrap_or_else(|| OsString::from("gh"));
        let result = run_gh_auth_token(&program, normalized_host, self.config.gh_cli_timeout).await;
        if result.is_none()
            && let Ok(mut guard) = self.gh_cli_negative.lock()
        {
            guard.insert(
                normalized_host.to_owned(),
                Instant::now() + GH_CLI_NEGATIVE_TTL,
            );
        }
        result
    }

    fn is_gh_cli_negatively_cached(&self, normalized_host: &str) -> bool {
        let Ok(mut guard) = self.gh_cli_negative.lock() else {
            return false;
        };
        match guard.get(normalized_host).copied() {
            Some(until) if Instant::now() < until => true,
            Some(_) => {
                guard.remove(normalized_host);
                false
            }
            None => false,
        }
    }
}

async fn load_latest_oauth_session(
    in_memory: &Mutex<HashMap<String, RetainedOAuthSession>>,
    broker: &SecretBroker,
    host_key: &str,
    account: &str,
) -> Option<GitHubOAuthSession> {
    let retained = in_memory
        .lock()
        .ok()
        .and_then(|guard| guard.get(host_key).cloned());
    match broker.get_stored_account_fresh(account).await {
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
        Err(_) => retained.map(|entry| entry.session),
    }
}

async fn persist_or_retain_oauth_session(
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
            guard.insert(
                host_key.to_owned(),
                RetainedOAuthSession {
                    session: updated.clone(),
                    superseded_refresh_token,
                },
            );
        }
    }
}
