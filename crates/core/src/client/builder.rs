//! Builder and build-error types for [`LookupClient`].

use std::path::PathBuf;
use std::sync::Arc;
use std::{error, fmt};

use unixd::cache::Error as CacheError;

use super::{LookupClient, LookupClientInner};
use crate::answer::AnswerEndpoints;
use crate::cache::{open_cache_with_limits, resolve_cache_root};
use crate::config::Config;
use crate::credentials::SecretBroker;
use crate::decisions::DecideEndpoints;
use crate::fetch::HostCapabilityCache;
use crate::http::build_fetch_client_with;
use crate::paid_fetch::{PaidEndpoints, PaidKeys};
use crate::search::SearchEndpoints;

/// Error returned while building a [`LookupClient`].
#[derive(Debug)]
pub enum ClientBuildError {
    /// Initializing the anonymous HTTP client failed.
    Http(reqwest::Error),
    /// Opening an explicit cache directory failed.
    Cache(CacheError),
}

impl fmt::Display for ClientBuildError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Http(err) => write!(f, "failed to initialize HTTP client: {err}"),
            Self::Cache(err) => write!(f, "failed to open cache directory: {err}"),
        }
    }
}

impl error::Error for ClientBuildError {
    fn source(&self) -> Option<&(dyn error::Error + 'static)> {
        match self {
            Self::Http(err) => Some(err),
            Self::Cache(err) => Some(err),
        }
    }
}

/// Builder for [`LookupClient`].
#[derive(Clone, Debug)]
pub struct LookupClientBuilder {
    config: Config,
    keys: Option<PaidKeys>,
    secrets: Option<Arc<SecretBroker>>,
    cache_root: Option<PathBuf>,
    use_default_cache: bool,
    daemon_socket: Option<PathBuf>,
    paid_endpoints: PaidEndpoints,
    search_endpoints: SearchEndpoints,
    answer_endpoints: AnswerEndpoints,
    decide_endpoints: DecideEndpoints,
}

impl Default for LookupClientBuilder {
    fn default() -> Self {
        Self {
            config: Config::default(),
            keys: None,
            secrets: None,
            cache_root: None,
            use_default_cache: true,
            daemon_socket: None,
            paid_endpoints: PaidEndpoints::default(),
            search_endpoints: SearchEndpoints::default(),
            answer_endpoints: AnswerEndpoints::default(),
            decide_endpoints: DecideEndpoints::default(),
        }
    }
}

impl LookupClientBuilder {
    /// Sets the validated [`Config`].
    #[must_use]
    pub fn config(mut self, config: Config) -> Self {
        self.config = config;
        self
    }

    /// Sets explicit [`PaidKeys`] instead of using [`SecretBroker`].
    #[must_use]
    pub fn keys(mut self, keys: PaidKeys) -> Self {
        self.keys = Some(keys);
        self
    }

    /// Injects a custom [`SecretBroker`] for layered credential resolution.
    #[must_use]
    pub fn secret_broker(mut self, broker: Arc<SecretBroker>) -> Self {
        self.secrets = Some(broker);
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
        self.daemon_socket = Some(socket);
        self
    }

    /// Disables routing fetch requests through the `unixd` daemon.
    #[must_use]
    pub fn without_daemon(mut self) -> Self {
        self.daemon_socket = None;
        self
    }

    /// Overrides paid fetch base URLs (for tests).
    #[must_use]
    pub fn paid_endpoints(mut self, endpoints: PaidEndpoints) -> Self {
        self.paid_endpoints = endpoints;
        self
    }

    /// Overrides search provider base URLs (for tests).
    #[must_use]
    pub fn search_endpoints(mut self, endpoints: SearchEndpoints) -> Self {
        self.search_endpoints = endpoints;
        self
    }

    /// Overrides answer provider base URLs (for tests).
    #[must_use]
    pub fn answer_endpoints(mut self, endpoints: AnswerEndpoints) -> Self {
        self.answer_endpoints = endpoints;
        self
    }

    /// Overrides decider provider base URLs (for tests).
    #[must_use]
    pub fn decide_endpoints(mut self, endpoints: DecideEndpoints) -> Self {
        self.decide_endpoints = endpoints;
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
            build_fetch_client_with(&self.config.http).map_err(ClientBuildError::Http)?;
        let cache = if let Some(root) = self.cache_root {
            Some(
                open_cache_with_limits(&root, self.config.cache.disk)
                    .map_err(ClientBuildError::Cache)?,
            )
        } else if self.use_default_cache {
            resolve_cache_root()
                .and_then(|root| open_cache_with_limits(&root, self.config.cache.disk).ok())
        } else {
            None
        };
        let secrets = self
            .secrets
            .unwrap_or_else(|| Arc::new(SecretBroker::new(&self.config.secrets)));
        let host_cache = Arc::new(HostCapabilityCache::new(self.config.http.host_cache_ttl));
        Ok(LookupClient {
            inner: Arc::new(LookupClientInner {
                config: self.config,
                explicit_keys: self.keys,
                secrets,
                free_client,
                cache,
                daemon_socket: self.daemon_socket,
                host_cache,
                paid_endpoints: self.paid_endpoints,
                search_endpoints: self.search_endpoints,
                answer_endpoints: self.answer_endpoints,
                decide_endpoints: self.decide_endpoints,
            }),
        })
    }
}
