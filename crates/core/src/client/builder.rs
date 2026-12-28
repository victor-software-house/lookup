//! Builder and build-error types for [`LookupClient`].

use std::error::Error;
use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;

use unixd::cache::Error as CacheError;

use super::{ClientEndpoints, ClientSettings, LookupClient, LookupClientInner};
use crate::answer::AnswerEndpoints;
use crate::cache::{open_cache_with_limits, resolve_cache_root};
use crate::code::CodeEndpoints;
use crate::config::Config;
use crate::credentials::SecretBroker;
use crate::credentials::github::{GitHubAuth, GitHubAuthError};
use crate::decisions::DecideEndpoints;
use crate::docs::DocsEndpoints;
use crate::fetch::HostCapabilityCache;
use crate::http::build_fetch_client_with;
use crate::paid_fetch::{PaidEndpoints, PaidKeys};
use crate::pkg::PkgEndpoints;
use crate::search::SearchEndpoints;

/// Error returned while building a [`LookupClient`].
#[derive(Debug)]
pub enum ClientBuildError {
    /// Initializing the anonymous HTTP client failed.
    Http(reqwest::Error),
    /// Opening an explicit cache directory failed.
    Cache(CacheError),
    /// Initializing the GitHub authentication client failed.
    GitHubAuth(GitHubAuthError),
}

impl fmt::Display for ClientBuildError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Http(err) => write!(f, "failed to initialize HTTP client: {err}"),
            Self::Cache(err) => write!(f, "failed to open cache directory: {err}"),
            Self::GitHubAuth(err) => write!(f, "failed to initialize GitHub auth client: {err}"),
        }
    }
}

impl Error for ClientBuildError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Http(err) => Some(err),
            Self::Cache(err) => Some(err),
            Self::GitHubAuth(err) => Some(err),
        }
    }
}

/// Builder for [`LookupClient`].
#[derive(Clone, Debug)]
pub struct LookupClientBuilder {
    settings: ClientSettings,
    secrets: Option<Arc<SecretBroker>>,
    github_auth: Option<Arc<GitHubAuth>>,
    cache_root: Option<PathBuf>,
    use_default_cache: bool,
}

impl Default for LookupClientBuilder {
    fn default() -> Self {
        Self {
            settings: ClientSettings {
                config: Config::default(),
                explicit_keys: None,
                daemon_socket: None,
                endpoints: ClientEndpoints::default(),
            },
            secrets: None,
            github_auth: None,
            cache_root: None,
            use_default_cache: true,
        }
    }
}

impl LookupClientBuilder {
    /// Sets the validated [`Config`].
    #[must_use]
    pub fn config(mut self, config: Config) -> Self {
        self.settings.config = config;
        self
    }

    /// Sets explicit [`PaidKeys`] instead of using [`SecretBroker`].
    #[must_use]
    pub fn keys(mut self, keys: PaidKeys) -> Self {
        self.settings.explicit_keys = Some(keys);
        self
    }

    /// Injects a custom [`SecretBroker`] for layered credential resolution.
    #[must_use]
    pub fn secret_broker(mut self, broker: Arc<SecretBroker>) -> Self {
        self.secrets = Some(broker);
        self
    }

    /// Injects a custom host-scoped [`GitHubAuth`] instance (for tests or
    /// custom OAuth endpoints).
    #[must_use]
    pub fn github_auth(mut self, auth: Arc<GitHubAuth>) -> Self {
        self.github_auth = Some(auth);
        self
    }

    /// Uses an explicit on-disk `unixd-cache` directory.
    #[must_use]
    pub fn cache_root(mut self, root: PathBuf) -> Self {
        self.cache_root = Some(root);
        self.use_default_cache = false;
        self
    }

    /// Disables local on-disk caching for this client instance.
    #[must_use]
    pub fn without_cache(mut self) -> Self {
        self.cache_root = None;
        self.use_default_cache = false;
        self
    }

    /// Routes eligible [`LookupClient::fetch`] calls through the `unixd`
    /// daemon at `socket`, falling back cleanly to in-process caching when no
    /// daemon is listening.
    #[must_use]
    pub fn daemon_socket(mut self, socket: PathBuf) -> Self {
        self.settings.daemon_socket = Some(socket);
        self
    }

    /// Disables routing fetch requests through the `unixd` daemon.
    #[must_use]
    pub fn without_daemon(mut self) -> Self {
        self.settings.daemon_socket = None;
        self
    }

    /// Overrides paid fetch base URLs (for tests).
    #[must_use]
    pub fn paid_endpoints(mut self, endpoints: PaidEndpoints) -> Self {
        self.settings.endpoints.paid = endpoints;
        self
    }

    /// Overrides search provider base URLs (for tests).
    #[must_use]
    pub fn search_endpoints(mut self, endpoints: SearchEndpoints) -> Self {
        self.settings.endpoints.search = endpoints;
        self
    }

    /// Overrides answer provider base URLs (for tests).
    #[must_use]
    pub fn answer_endpoints(mut self, endpoints: AnswerEndpoints) -> Self {
        self.settings.endpoints.answer = endpoints;
        self
    }

    /// Overrides decider provider base URLs (for tests).
    #[must_use]
    pub fn decide_endpoints(mut self, endpoints: DecideEndpoints) -> Self {
        self.settings.endpoints.decide = endpoints;
        self
    }

    /// Overrides code search engine base URLs (for tests).
    #[must_use]
    pub fn code_endpoints(mut self, endpoints: CodeEndpoints) -> Self {
        self.settings.endpoints.code = Some(endpoints);
        self
    }

    /// Overrides package registry base URLs (for tests).
    #[must_use]
    pub fn pkg_endpoints(mut self, endpoints: PkgEndpoints) -> Self {
        self.settings.endpoints.pkg = Some(endpoints);
        self
    }

    /// Overrides documentation index base URLs (for tests).
    #[must_use]
    pub fn docs_endpoints(mut self, endpoints: DocsEndpoints) -> Self {
        self.settings.endpoints.docs = Some(endpoints);
        self
    }

    /// Builds the [`LookupClient`].
    ///
    /// # Errors
    ///
    /// Returns [`ClientBuildError`] if the HTTP client or an explicit cache
    /// directory fails to initialize.
    pub fn build(self) -> Result<LookupClient, ClientBuildError> {
        let free_client =
            build_fetch_client_with(&self.settings.config.http).map_err(ClientBuildError::Http)?;
        let cache = if let Some(root) = self.cache_root {
            Some(
                open_cache_with_limits(&root, self.settings.config.cache.disk)
                    .map_err(ClientBuildError::Cache)?,
            )
        } else if self.use_default_cache {
            resolve_cache_root().and_then(|root| {
                open_cache_with_limits(&root, self.settings.config.cache.disk).ok()
            })
        } else {
            None
        };
        let secrets = self
            .secrets
            .unwrap_or_else(|| Arc::new(SecretBroker::new(&self.settings.config.secrets)));
        let github_auth = match self.github_auth {
            Some(auth) => auth,
            None => Arc::new(
                GitHubAuth::new(self.settings.config.github.clone(), Arc::clone(&secrets))
                    .map_err(ClientBuildError::GitHubAuth)?,
            ),
        };
        let host_cache = Arc::new(HostCapabilityCache::new(
            self.settings.config.http.host_cache_ttl,
        ));
        Ok(LookupClient {
            inner: Arc::new(LookupClientInner {
                settings: self.settings,
                secrets,
                github_auth,
                free_client,
                cache,
                host_cache,
            }),
        })
    }
}
