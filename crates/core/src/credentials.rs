//! Layered provider credential resolution, single-flighted `secrets.command`
//! broker, zeroized `unixd-secrets` in-memory store, and isolated native OS
//! keystore trait (`LKP-013`).
//!
//! Resolution order for each provider API key:
//! 1. Process environment variable (`EXA_API_KEY`, `PERPLEXITY_API_KEY`,
//!    `FIRECRAWL_API_KEY`, `TYPESAFE_API_KEY`).
//! 2. In-memory zeroized [`SecretStore`] (`unixd-secrets`, bounded by
//!    `[secrets].idle`, `max_age`, and `sweep_every`) and short-TTL negative
//!    cache for unconfigured providers.
//! 3. Single-flighted `[secrets].command` invocation (bounded by
//!    `command_timeout` and 8 KiB streaming stdout cap).
//! 4. `$CREDENTIALS_DIRECTORY/<ENV_VAR>` regular file (for `systemd`
//!    `LoadCredential`).
//! 5. Native OS keystore via [`KeystoreBackend`] (macOS Data Protection / Login
//!    Keychain; Linux pure-Rust Secret Service / `keyutils`).

mod gh_cli;
pub mod github;
mod github_error;
pub mod github_oauth;
mod github_rate_limit;
pub mod native;

use std::collections::HashMap;
use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Stdio;
use std::str::FromStr;
use std::string::FromUtf8Error;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use std::{env, fmt, fs, io};

use bok::EnumStr;
use serde::{Deserialize, Serialize};
use thiserror::Error as ThisError;
use tokio::io::AsyncReadExt as _;
use tokio::process::Command;
use tokio::time;
use unixd::secrets::{Epoch, SecretBox, SecretLimits, SecretStore, Zeroize as _};
use unixd::tokio::AsyncSingleFlight;

pub use self::github_oauth::FreshReadMode;
pub use self::native::NativeKeystore;
use crate::config::SecretsConfig;
use crate::paid_fetch::PaidKeys;

/// Service identifier under which `lookup` stores provider keys in OS
/// keystores.
pub const SERVICE_NAME: &str = "lookup";

/// Maximum secret byte length accepted from `secrets.command` or
/// `$CREDENTIALS_DIRECTORY` files (8 KiB).
const MAX_SECRET_BYTES: usize = 8 * 1024;
const MAX_SECRET_BYTES_U64: u64 = 8 * 1024;

/// Default short negative-cache TTL so unconfigured providers do not re-spawn
/// `secrets.command` or re-query D-Bus/Keychain on every request.
const DEFAULT_NEGATIVE_TTL: Duration = Duration::from_mins(1);

/// Paid provider whose API key is managed by `lookup auth` and resolved by
/// [`SecretBroker`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, EnumStr)]
#[bok(rename_all = "lowercase", copy, trim, case_insensitive, no_from_str)]
#[serde(rename_all = "lowercase")]
pub enum ProviderKey {
    /// Exa (`EXA_API_KEY`).
    Exa,
    /// Perplexity (`PERPLEXITY_API_KEY`).
    Perplexity,
    /// Firecrawl (`FIRECRAWL_API_KEY`).
    Firecrawl,
    /// `TypeSafe` System One (`TYPESAFE_API_KEY`).
    Typesafe,
    /// Parallel Search and Extract (`PARALLEL_API_KEY`).
    Parallel,
    /// GitHub personal access token (`GITHUB_TOKEN`).
    GitHub,
    /// Sourcegraph access token (`SRC_ACCESS_TOKEN`).
    Sourcegraph,
    /// GitLab personal access token (`GITLAB_TOKEN`).
    GitLab,
    /// Context7 documentation API key (`CONTEXT7_API_KEY`).
    Context7,
}

impl ProviderKey {
    /// All supported providers in canonical display order.
    pub const ALL: [Self; 9] = [
        Self::Exa,
        Self::Perplexity,
        Self::Firecrawl,
        Self::Typesafe,
        Self::Parallel,
        Self::GitHub,
        Self::Sourcegraph,
        Self::GitLab,
        Self::Context7,
    ];

    /// Environment variable and keystore account name for this provider.
    #[must_use]
    pub const fn env_var(self) -> &'static str {
        match self {
            Self::Exa => "EXA_API_KEY",
            Self::Perplexity => "PERPLEXITY_API_KEY",
            Self::Firecrawl => "FIRECRAWL_API_KEY",
            Self::Typesafe => "TYPESAFE_API_KEY",
            Self::Parallel => "PARALLEL_API_KEY",
            Self::GitHub => "GITHUB_TOKEN",
            Self::Sourcegraph => "SRC_ACCESS_TOKEN",
            Self::GitLab => "GITLAB_TOKEN",
            Self::Context7 => "CONTEXT7_API_KEY",
        }
    }
}

impl FromStr for ProviderKey {
    type Err = String;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        Self::parse_str(raw).ok_or_else(|| {
            let other = raw.trim().to_ascii_lowercase();
            format!(
                "unknown provider `{other}` (expected one of: exa, perplexity, firecrawl, typesafe, parallel, github, sourcegraph, gitlab, context7)"
            )
        })
    }
}

/// Non-sensitive configuration status for one provider reported by
/// `lookup auth status`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderStatus {
    /// Provider name (`exa`, `perplexity`, `firecrawl`, `typesafe`).
    pub provider: ProviderKey,
    /// Environment variable / keystore account name.
    pub env_var: String,
    /// Whether a credential source is configured or stored.
    pub configured: bool,
    /// Active source (`env`, `command`, `credentials-dir`, OS backend label, or
    /// `missing`). Never contains secret bytes.
    pub source: String,
}

/// Secret value read from a [`KeystoreBackend`] together with the concrete
/// backend label that supplied it.
#[derive(Clone)]
pub struct KeystoreRead {
    /// Secret string value (redacted in `Debug`).
    pub secret: String,
    /// Backend label (`macos-data-protection`, `macos-keychain`,
    /// `linux-secret-service`, `linux-keyutils`, ...).
    pub backend: &'static str,
}

impl fmt::Debug for KeystoreRead {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KeystoreRead")
            .field("backend", &self.backend)
            .field("secret", &"<redacted>")
            .finish()
    }
}

/// Error returned while storing, deleting, or accessing credentials.
///
/// Error messages never include secret material.
#[derive(Debug, ThisError)]
pub enum CredentialError {
    /// Supplied secret was empty or whitespace-only.
    #[error("API key must not be empty")]
    EmptySecret,
    /// OS keystore is not available in the current environment.
    #[error("{0}")]
    Unavailable(String),
    /// A named OS keystore backend could not be opened.
    #[error("{backend} unavailable: {detail}")]
    KeystoreUnavailable {
        /// Human-readable backend name.
        backend: &'static str,
        /// Underlying backend error description.
        detail: String,
    },
    /// Backend read/write/delete failed.
    #[error("{0}")]
    Backend(String),
    /// A named operation against an OS keystore backend failed.
    #[error("{backend} {operation} error: {detail}")]
    KeystoreOp {
        /// Human-readable backend name.
        backend: &'static str,
        /// Operation that failed (`entry`, `search`, `read`, `write`,
        /// `delete`).
        operation: &'static str,
        /// Underlying backend error description.
        detail: String,
    },
    /// The blocking keystore worker task panicked or was cancelled.
    #[error("keystore worker failed: {detail}")]
    WorkerFailed {
        /// Join error detail.
        detail: String,
    },
    /// A stored keystore entry did not contain valid UTF-8 text.
    #[error("non-UTF-8 secret in keystore: {source}")]
    InvalidUtf8 {
        /// UTF-8 decoding error.
        #[source]
        source: FromUtf8Error,
    },
    /// Underlying filesystem I/O error.
    #[error("credential I/O error: {0}")]
    Io(#[from] io::Error),
}

/// Isolated async OS keystore contract ready for extraction as a shared
/// cross-repository crate.
pub trait KeystoreBackend: fmt::Debug + Send + Sync {
    /// Short identifier for this backend implementation.
    fn label(&self) -> &'static str;

    /// Reads the stored secret for `(service, account)`, returning `Ok(None)`
    /// when absent.
    fn get<'a>(
        &'a self,
        service: &'a str,
        account: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<Option<KeystoreRead>, CredentialError>> + Send + 'a>>;

    /// Stores or replaces `secret` for `(service, account)` and returns the
    /// concrete backend label that persisted it.
    fn set<'a>(
        &'a self,
        service: &'a str,
        account: &'a str,
        secret: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<&'static str, CredentialError>> + Send + 'a>>;

    /// Deletes the stored secret for `(service, account)`, returning `Ok(true)`
    /// when an entry was removed or `Ok(false)` when none existed.
    fn delete<'a>(
        &'a self,
        service: &'a str,
        account: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<bool, CredentialError>> + Send + 'a>>;
}

/// Layered secret resolver combining process env, zeroized `unixd-secrets`
/// memory caching, short-TTL negative caching, single-flighted
/// `secrets.command`, `$CREDENTIALS_DIRECTORY`, and a pluggable
/// [`KeystoreBackend`].
pub struct SecretBroker {
    config: SecretsConfig,
    store: Option<Arc<SecretStore<String>>>,
    negative_cache: Mutex<HashMap<String, Instant>>,
    negative_ttl: Duration,
    command_flights: Arc<AsyncSingleFlight<String, Option<String>, String>>,
    backend: Arc<dyn KeystoreBackend>,
    credentials_dir_override: Option<PathBuf>,
    read_process_env: bool,
}

impl fmt::Debug for SecretBroker {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SecretBroker")
            .field("backend", &self.backend.label())
            .field("has_command", &self.config.command.is_some())
            .field("read_process_env", &self.read_process_env)
            .finish_non_exhaustive()
    }
}

impl SecretBroker {
    /// Builds a [`SecretBroker`] using [`NativeKeystore`] and a zeroized
    /// `unixd-secrets` [`SecretStore`] configured from `config`.
    #[must_use]
    pub fn new(config: &SecretsConfig) -> Self {
        Self::with_backend(config, Arc::new(NativeKeystore))
    }

    /// Builds a [`SecretBroker`] backed by a custom [`KeystoreBackend`] (for
    /// tests or embedded host integrations).
    #[must_use]
    pub fn with_backend(config: &SecretsConfig, backend: Arc<dyn KeystoreBackend>) -> Self {
        let store = open_secret_store(config.limits()).map(Arc::new);
        let negative_ttl = if config.limits.idle.is_zero() {
            DEFAULT_NEGATIVE_TTL
        } else {
            config.limits.idle.min(DEFAULT_NEGATIVE_TTL)
        };
        Self {
            config: config.clone(),
            store,
            negative_cache: Mutex::new(HashMap::new()),
            negative_ttl,
            command_flights: Arc::new(AsyncSingleFlight::new()),
            backend,
            credentials_dir_override: None,
            read_process_env: true,
        }
    }

    /// Overrides `$CREDENTIALS_DIRECTORY` with an explicit directory (for
    /// deterministic tests).
    #[must_use]
    pub fn with_credentials_dir(mut self, dir: PathBuf) -> Self {
        self.credentials_dir_override = Some(dir);
        self
    }

    /// Disables reading process environment variables (for deterministic
    /// tests).
    #[must_use]
    pub const fn without_process_env(mut self) -> Self {
        self.read_process_env = false;
        self
    }

    /// Resolves one provider API key through the layered credential chain and
    /// caches brokered secrets in the zeroized `unixd-secrets` store.
    pub async fn resolve_key(&self, provider: ProviderKey) -> Option<String> {
        let account = provider.env_var();

        // 1. Interactive shell / process env always wins when present.
        if self.read_process_env
            && let Some(val) = non_empty_env(account)
        {
            return Some(val);
        }

        self.resolve_non_env_key(provider).await
    }

    /// Resolves all configured provider keys into [`PaidKeys`].
    pub async fn resolve_paid_keys(&self) -> PaidKeys {
        let (exa, perplexity, firecrawl, typesafe, parallel) = tokio::join!(
            self.resolve_key(ProviderKey::Exa),
            self.resolve_key(ProviderKey::Perplexity),
            self.resolve_key(ProviderKey::Firecrawl),
            self.resolve_key(ProviderKey::Typesafe),
            self.resolve_key(ProviderKey::Parallel),
        );
        PaidKeys {
            exa,
            perplexity,
            firecrawl,
            typesafe,
            parallel,
        }
    }

    /// Stores `secret` for `provider` in the configured [`KeystoreBackend`] and
    /// updates the in-memory `unixd-secrets` store.
    ///
    /// # Errors
    ///
    /// Returns [`CredentialError::EmptySecret`] for blank input or a backend
    /// error if the OS keystore refuses the write.
    pub async fn set_secret(
        &self,
        provider: ProviderKey,
        secret: &str,
    ) -> Result<&'static str, CredentialError> {
        let trimmed = secret.trim();
        if trimmed.is_empty() {
            return Err(CredentialError::EmptySecret);
        }
        let account = provider.env_var();
        let backend_label = self.backend.set(SERVICE_NAME, account, trimmed).await?;
        self.clear_negative(account);
        let epoch = self.store.as_ref().map(|store| store.epoch());
        self.cache_secret(account, trimmed, epoch);
        Ok(backend_label)
    }

    /// Reads one secret line from `reader`, stores it in the configured
    /// [`KeystoreBackend`], updates `unixd-secrets`, and zeroizes the temporary
    /// input buffer before returning.
    ///
    /// # Errors
    ///
    /// Returns [`CredentialError`] on blank/oversized input, read failure, or
    /// keystore write error.
    pub async fn set_secret_from_reader(
        &self,
        provider: ProviderKey,
        reader: impl BufRead,
    ) -> Result<&'static str, CredentialError> {
        let mut secret = read_secret_line(reader)?;
        let result = self.set_secret(provider, &secret).await;
        secret.zeroize();
        result
    }

    /// Removes `provider`'s key from the OS keystore and invalidates any cached
    /// copy in the in-memory `unixd-secrets` store.
    ///
    /// # Errors
    ///
    /// Returns [`CredentialError`] if the OS keystore delete operation fails.
    pub async fn delete_secret(&self, provider: ProviderKey) -> Result<bool, CredentialError> {
        self.delete_stored_account(provider.env_var()).await
    }

    /// Reads an arbitrary named secret account (such as a GitHub OAuth session)
    /// from the zeroized `unixd-secrets` memory cache or configured
    /// [`KeystoreBackend`] without consulting process environment variables.
    pub async fn get_stored_account(&self, account: &str) -> Option<String> {
        if let Some(store) = &self.store
            && let Some(cached) = store.get(account, Clone::clone)
        {
            return Some(cached);
        }
        if self.is_negatively_cached(account) {
            return None;
        }
        let epoch = self.store.as_ref().map(|store| store.epoch());
        if let Ok(Some(mut read)) = self.backend.get(SERVICE_NAME, account).await {
            let trimmed = read.secret.trim().to_owned();
            read.secret.zeroize();
            if !trimmed.is_empty() {
                self.cache_secret(account, &trimmed, epoch);
                return Some(trimmed);
            }
        }
        self.record_negative(account);
        None
    }

    /// Reads a stored account from [`KeystoreBackend`] using `mode`.
    ///
    /// # Errors
    ///
    /// Returns [`CredentialError`] when the OS keystore backend fails.
    pub async fn get_stored_account_fresh(
        &self,
        account: &str,
        mode: FreshReadMode,
    ) -> Result<Option<String>, CredentialError> {
        if mode == FreshReadMode::HonorNegativeCache && self.is_negatively_cached(account) {
            return Ok(None);
        }
        let epoch = self.store.as_ref().map(|store| store.epoch());
        let read_opt = match self.backend.get(SERVICE_NAME, account).await {
            Ok(opt) => opt,
            Err(err) => {
                let has_cached = self
                    .store
                    .as_ref()
                    .is_some_and(|s| s.get(account, |_| ()).is_some());
                if !has_cached {
                    self.record_negative(account);
                }
                return Err(err);
            }
        };
        if let Some(mut read) = read_opt {
            let trimmed = read.secret.trim().to_owned();
            read.secret.zeroize();
            if !trimmed.is_empty() {
                self.clear_negative(account);
                self.cache_secret(account, &trimmed, epoch);
                return Ok(Some(trimmed));
            }
        }
        if let Some(store) = &self.store {
            let _ = store.remove(account);
        }
        self.record_negative(account);
        Ok(None)
    }

    /// Stores a named secret in [`KeystoreBackend`] and updates memory cache.
    ///
    /// # Errors
    ///
    /// Returns [`CredentialError::EmptySecret`] or a keystore write error.
    pub async fn set_stored_account(
        &self,
        account: &str,
        secret: &str,
    ) -> Result<&'static str, CredentialError> {
        let trimmed = secret.trim();
        if trimmed.is_empty() {
            return Err(CredentialError::EmptySecret);
        }
        let backend_label = self.backend.set(SERVICE_NAME, account, trimmed).await?;
        self.clear_negative(account);
        let epoch = self.store.as_ref().map(|store| store.epoch());
        self.cache_secret(account, trimmed, epoch);
        Ok(backend_label)
    }

    /// Removes an arbitrary named secret account from the configured
    /// [`KeystoreBackend`] and invalidates any cached copy in `unixd-secrets`.
    ///
    /// # Errors
    ///
    /// Returns [`CredentialError`] if the OS keystore delete operation fails.
    pub async fn delete_stored_account(&self, account: &str) -> Result<bool, CredentialError> {
        self.clear_negative(account);
        if let Some(store) = &self.store {
            let _ = store.remove(account);
        }
        self.backend.delete(SERVICE_NAME, account).await
    }

    /// Resolves a provider secret from `[secrets].command`,
    /// `$CREDENTIALS_DIRECTORY`, or the OS keystore without reading process
    /// environment variables (useful when callers apply custom env precedence).
    pub async fn resolve_non_env_key(&self, provider: ProviderKey) -> Option<String> {
        let account = provider.env_var();
        if let Some(store) = &self.store
            && let Some(cached) = store.get(account, Clone::clone)
        {
            return Some(cached);
        }
        if self.is_negatively_cached(account) {
            return None;
        }
        let epoch = self.store.as_ref().map(|store| store.epoch());
        if let Some(val) = self.resolve_via_command(account).await {
            self.cache_secret(account, &val, epoch);
            return Some(val);
        }
        if let Some(val) = self.read_credentials_dir(account) {
            self.cache_secret(account, &val, epoch);
            return Some(val);
        }
        if let Ok(Some(mut read)) = self.backend.get(SERVICE_NAME, account).await {
            let trimmed = read.secret.trim().to_owned();
            read.secret.zeroize();
            if !trimmed.is_empty() {
                self.cache_secret(account, &trimmed, epoch);
                return Some(trimmed);
            }
        }
        self.record_negative(account);
        None
    }

    /// Reports whether process environment variables are enabled on this
    /// broker.
    #[must_use]
    pub const fn reads_process_env(&self) -> bool {
        self.read_process_env
    }

    /// Inspects non-env source availability (`command`, `credentials-dir`, or
    /// keystore backend label) for `account`.
    pub async fn inspect_non_env_source(&self, account: &str) -> Option<String> {
        if self
            .config
            .command
            .as_ref()
            .is_some_and(|argv| !argv.is_empty())
        {
            return Some("command".to_owned());
        }
        if self.read_credentials_dir(account).is_some() {
            return Some("credentials-dir".to_owned());
        }
        if let Ok(Some(mut read)) = self.backend.get(SERVICE_NAME, account).await {
            let non_empty = !read.secret.trim().is_empty();
            read.secret.zeroize();
            if non_empty {
                return Some(read.backend.to_owned());
            }
        }
        None
    }

    /// Inspects whether a stored keystore account (such as an OAuth session)
    /// exists and returns its backend label without returning secret bytes.
    pub async fn inspect_stored_account(&self, account: &str) -> Option<String> {
        if let Ok(Some(mut read)) = self.backend.get(SERVICE_NAME, account).await {
            let non_empty = !read.secret.trim().is_empty();
            read.secret.zeroize();
            if non_empty {
                return Some(read.backend.to_owned());
            }
        }
        None
    }

    /// Reports non-sensitive credential availability and active source for
    /// every paid provider in the same precedence order used by
    /// [`Self::resolve_key`], without exposing secret bytes or invoking
    /// interactive `secrets.command` prompts.
    pub async fn status(&self) -> Vec<ProviderStatus> {
        let mut rows = Vec::with_capacity(ProviderKey::ALL.len());
        for provider in ProviderKey::ALL {
            let account = provider.env_var();
            let (configured, source) = self.inspect_source(account).await;
            rows.push(ProviderStatus {
                provider,
                env_var: account.to_owned(),
                configured,
                source,
            });
        }
        rows
    }

    fn cache_secret(&self, account: &str, value: &str, epoch: Option<Epoch>) {
        self.clear_negative(account);
        if let Some(store) = &self.store
            && let Some(epoch) = epoch
        {
            let _ =
                store.put_if_current(account, SecretBox::new(Box::new(value.to_owned())), epoch);
        }
    }

    fn is_negatively_cached(&self, account: &str) -> bool {
        let Ok(mut guard) = self.negative_cache.lock() else {
            return false;
        };
        match guard.get(account).copied() {
            Some(until) if Instant::now() < until => true,
            Some(_) => {
                guard.remove(account);
                false
            }
            None => false,
        }
    }

    fn record_negative(&self, account: &str) {
        if let Ok(mut guard) = self.negative_cache.lock() {
            guard.insert(account.to_owned(), Instant::now() + self.negative_ttl);
        }
    }

    fn clear_negative(&self, account: &str) {
        if let Ok(mut guard) = self.negative_cache.lock() {
            guard.remove(account);
        }
    }

    async fn inspect_source(&self, account: &str) -> (bool, String) {
        if self.read_process_env && non_empty_env(account).is_some() {
            return (true, "env".to_owned());
        }
        self.inspect_non_env_source(account)
            .await
            .map_or_else(|| (false, "missing".to_owned()), |source| (true, source))
    }

    async fn resolve_via_command(&self, account: &str) -> Option<String> {
        let argv = self.config.command.as_ref()?;
        if argv.is_empty() {
            return None;
        }
        let argv = argv.clone();
        let timeout = self.config.command_timeout;
        let key_name = account.to_owned();
        let outcome = self
            .command_flights
            .run(key_name.clone(), move || async move {
                run_secret_command(&argv, &key_name, timeout).await
            })
            .await;
        outcome.ok().flatten()
    }

    fn read_credentials_dir(&self, account: &str) -> Option<String> {
        let dir = self.credentials_dir_override.clone().or_else(|| {
            env::var_os("CREDENTIALS_DIRECTORY")
                .filter(|val| !val.is_empty())
                .map(PathBuf::from)
        })?;
        read_secret_file(&dir.join(account))
    }
}

fn open_secret_store(limits: SecretLimits) -> Option<SecretStore<String>> {
    SecretStore::new(limits).ok().or_else(|| {
        SecretStore::new(SecretLimits {
            sweep_every: Duration::ZERO,
            ..limits
        })
        .ok()
    })
}

async fn run_secret_command(
    argv: &[String],
    account: &str,
    timeout: Duration,
) -> Result<Option<String>, String> {
    let Some((program, rest)) = argv.split_first() else {
        return Ok(None);
    };
    let mut cmd = Command::new(program);
    cmd.args(rest)
        .arg(account)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let mut child = cmd
        .spawn()
        .map_err(|err| format!("failed to spawn secrets.command: {err}"))?;
    let Some(stdout) = child.stdout.take() else {
        return Err("secrets.command stdout pipe unavailable".to_owned());
    };

    let read_and_wait = async move {
        let mut buf = Vec::with_capacity(MAX_SECRET_BYTES + 1);
        let mut limited = stdout.take(MAX_SECRET_BYTES_U64 + 1);
        if let Err(err) = limited.read_to_end(&mut buf).await {
            buf.zeroize();
            return Err(format!("secrets.command I/O error: {err}"));
        }
        if buf.len() > MAX_SECRET_BYTES {
            buf.zeroize();
            let _ = child.kill().await;
            return Err("secrets.command output exceeded 8 KiB limit".to_owned());
        }
        let status = match child.wait().await {
            Ok(status) => status,
            Err(err) => {
                buf.zeroize();
                return Err(format!("secrets.command wait error: {err}"));
            }
        };
        if !status.success() {
            buf.zeroize();
            return Err(format!("secrets.command exited with status {status}"));
        }
        let mut text = match String::from_utf8(buf) {
            Ok(text) => text,
            Err(err) => {
                err.into_bytes().zeroize();
                return Err("secrets.command produced non-UTF-8 output".to_owned());
            }
        };
        let trimmed = text.trim().to_owned();
        text.zeroize();
        Ok((!trimmed.is_empty()).then_some(trimmed))
    };

    if timeout.is_zero() {
        read_and_wait.await
    } else {
        time::timeout(timeout, read_and_wait)
            .await
            .map_err(|_elapsed| "secrets.command timed out".to_owned())?
    }
}

/// Reads a single trimmed, non-empty secret line from `reader` (for example
/// stdin during `lookup auth set`), zeroizing the raw line buffer before
/// returning.
///
/// # Errors
///
/// Returns [`CredentialError::Io`] on read failure,
/// [`CredentialError::EmptySecret`] when blank, or [`CredentialError::Backend`]
/// if the input exceeds 8 KiB.
pub fn read_secret_line(mut reader: impl BufRead) -> Result<String, CredentialError> {
    let mut raw = String::new();
    let read_res = reader.read_line(&mut raw);
    if let Err(err) = read_res {
        raw.zeroize();
        return Err(CredentialError::Io(err));
    }
    if raw.len() > MAX_SECRET_BYTES {
        raw.zeroize();
        return Err(CredentialError::Backend(
            "API key input exceeded 8 KiB limit".to_owned(),
        ));
    }
    let trimmed = raw.trim().to_owned();
    raw.zeroize();
    if trimmed.is_empty() {
        return Err(CredentialError::EmptySecret);
    }
    Ok(trimmed)
}

fn read_secret_file(path: &Path) -> Option<String> {
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_SECRET_BYTES_U64 {
        return None;
    }
    let mut raw = fs::read_to_string(path).ok()?;
    let trimmed = raw.trim().to_owned();
    raw.zeroize();
    (!trimmed.is_empty()).then_some(trimmed)
}

pub(crate) fn non_empty_env(name: &str) -> Option<String> {
    env::var(name).ok().filter(|val| !val.trim().is_empty())
}
