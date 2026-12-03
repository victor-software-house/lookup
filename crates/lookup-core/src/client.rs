//! High-level Rust SDK client (`LookupClient`) over `lookup-core` (`LKP-011`).
//!
//! `LookupClient` owns a shared [`Config`], [`PaidKeys`], redirect-following
//! anonymous HTTP client, optional `unixd-cache` handle, and injectable
//! provider endpoints so Rust applications, `lookup-cli`, `lookup-mcp`, and
//! future language bindings share one cohesive entry point.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use std::{error, fmt};

use reqwest::{Client, StatusCode};
use unixd::cache::{Cache, Error as CacheError, Policy};

use crate::answer::{
    AnswerEndpoints, AnswerError, AnswerQuery, AnswerResult, answer_cache_key, run_answer,
};
use crate::cache::{
    CachePolicy, CacheSpec, PaidMode, cached_request, fetch_cached_with_ttl_lazy,
    open_cache_with_limits, resolve_cache_root,
};
use crate::config::{
    AnswerProvider, Config, ExaSearchMode, PaidFetchProvider, SearchProvider, load_config,
};
use crate::credentials::SecretBroker;
use crate::fetch::{
    FetchError, FetchOptions, FetchResult, FreeFetchOutcome, HostCapabilityCache, normalize_url,
};
use crate::http::{HttpError, build_fetch_client_with};
use crate::paid_fetch::{
    LazyPaidFetchOptions, LazyPaidKeys, PaidEndpoints, PaidKeys, fetch_with_paid_lazy,
};
use crate::search::{
    SearchEndpoints, SearchError, SearchQuery, SearchResult, run_search, search_cache_key,
};
use crate::ssrf::{HostPolicy, check_url_syntax};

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

/// Per-call options for [`LookupClient::fetch`].
#[derive(Clone, Debug, Default)]
pub struct FetchCallOptions {
    /// Override overall request timeout (defaults to `config.http.timeout`).
    pub timeout: Option<Duration>,
    /// Explicit paid provider override (skips free steps and fallback).
    pub provider: Option<PaidFetchProvider>,
    /// Paid step policy (`Allowed` or `Disabled`).
    pub paid: PaidMode,
    /// Local disk cache policy (`Normal`, `Refresh`, or `Bypass`).
    pub cache_policy: CachePolicy,
}

/// Per-call options for [`LookupClient::search`].
#[derive(Clone, Debug)]
pub struct SearchCallOptions {
    /// Search query string.
    pub query: String,
    /// Maximum hits to return (1 to 20; default 10).
    pub limit: u64,
    /// Restrict hits to these domains.
    pub include_domains: Vec<String>,
    /// Exclude hits from these domains.
    pub exclude_domains: Vec<String>,
    /// Inclusive publication date floor (`YYYY-MM-DD`).
    pub since: Option<String>,
    /// Explicit Exa search mode override (`lite`, `auto`, `deep`).
    pub search_type: Option<ExaSearchMode>,
    /// Optional Exa Decisions questions (`QUESTION` or `NAME=QUESTION`).
    pub decisions: Vec<String>,
    /// Explicit provider override (no fallback).
    pub provider: Option<SearchProvider>,
    /// Override timeout (defaults to `config.http.timeout`).
    pub timeout: Option<Duration>,
    /// Paid provider policy.
    pub paid: PaidMode,
    /// Cache policy.
    pub cache_policy: CachePolicy,
}

impl SearchCallOptions {
    /// Creates default search options for `query`.
    #[must_use]
    pub fn new(query: impl Into<String>) -> Self {
        Self {
            query: query.into(),
            limit: 10,
            include_domains: Vec::new(),
            exclude_domains: Vec::new(),
            since: None,
            search_type: None,
            decisions: Vec::new(),
            provider: None,
            timeout: None,
            paid: PaidMode::Allowed,
            cache_policy: CachePolicy::Normal,
        }
    }
}

/// Per-call options for [`LookupClient::answer`].
#[derive(Clone, Debug)]
pub struct AnswerCallOptions {
    /// Question to answer with citations.
    pub question: String,
    /// Explicit answer provider override (no fallback).
    pub provider: Option<AnswerProvider>,
    /// Override timeout (defaults to `30s`).
    pub timeout: Option<Duration>,
    /// Paid provider policy.
    pub paid: PaidMode,
    /// Cache policy.
    pub cache_policy: CachePolicy,
}

impl AnswerCallOptions {
    /// Creates default answer options for `question`.
    #[must_use]
    pub fn new(question: impl Into<String>) -> Self {
        Self {
            question: question.into(),
            provider: None,
            timeout: None,
            paid: PaidMode::Allowed,
            cache_policy: CachePolicy::Normal,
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
    paid_endpoints: PaidEndpoints,
    search_endpoints: SearchEndpoints,
    answer_endpoints: AnswerEndpoints,
}

impl Default for LookupClientBuilder {
    fn default() -> Self {
        Self {
            config: Config::default(),
            keys: None,
            secrets: None,
            cache_root: None,
            use_default_cache: true,
            paid_endpoints: PaidEndpoints::default(),
            search_endpoints: SearchEndpoints::default(),
            answer_endpoints: AnswerEndpoints::default(),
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
                host_cache,
                paid_endpoints: self.paid_endpoints,
                search_endpoints: self.search_endpoints,
                answer_endpoints: self.answer_endpoints,
            }),
        })
    }
}

#[derive(Debug)]
struct LookupClientInner {
    config: Config,
    explicit_keys: Option<PaidKeys>,
    secrets: Arc<SecretBroker>,
    free_client: Client,
    cache: Option<Cache>,
    host_cache: Arc<HostCapabilityCache>,
    paid_endpoints: PaidEndpoints,
    search_endpoints: SearchEndpoints,
    answer_endpoints: AnswerEndpoints,
}

/// Reusable, cheaply cloneable Rust SDK client for `lookup`.
#[derive(Clone, Debug)]
pub struct LookupClient {
    inner: Arc<LookupClientInner>,
}

impl LookupClient {
    /// Creates a [`LookupClientBuilder`] initialized with compiled defaults.
    #[must_use]
    pub fn builder() -> LookupClientBuilder {
        LookupClientBuilder::default()
    }

    /// Creates a [`LookupClient`] loading `$XDG_CONFIG_HOME/lookup/config.toml`
    /// (falling back to defaults when absent) and environment keys.
    ///
    /// # Errors
    ///
    /// Returns [`ClientBuildError`] if HTTP client initialization fails.
    pub fn from_env() -> Result<Self, ClientBuildError> {
        let config = load_config(None).unwrap_or_default();
        Self::builder().config(config).build()
    }

    /// Returns the active [`Config`].
    #[must_use]
    pub fn config(&self) -> &Config {
        &self.inner.config
    }

    /// Fetches `raw_url` enforcing SSRF host policy
    /// (`http.allow_private_hosts`), free-first fetch steps, paid fallbacks,
    /// and configured `unixd-cache` TTL.
    ///
    /// # Errors
    ///
    /// Returns [`FetchError`] on invalid URL, blocked private host, or when
    /// every enabled fetch step fails.
    pub async fn fetch(
        &self,
        raw_url: &str,
        options: FetchCallOptions,
    ) -> Result<FetchResult, FetchError> {
        let url = normalize_url(raw_url)?;
        let host_policy = HostPolicy::from_http(&self.inner.config.http);
        check_url_syntax(&url, host_policy)
            .map_err(|err| FetchError::InvalidUrl(err.to_string()))?;

        let mut fetch_opts = FetchOptions::from_http_config(
            &self.inner.config.http,
            Some(Arc::clone(&self.inner.host_cache)),
        );
        if let Some(timeout) = options.timeout {
            fetch_opts.timeout = timeout;
        }
        let key_source = match &self.inner.explicit_keys {
            Some(explicit) => LazyPaidKeys::Explicit(explicit),
            None => LazyPaidKeys::Broker(&self.inner.secrets),
        };
        let paid_opts = LazyPaidFetchOptions {
            order: &self.inner.config.fetch.paid,
            only: options.provider,
            paid: options.paid,
            keys: key_source,
            endpoints: &self.inner.paid_endpoints,
        };
        let ttl = Policy::new(
            self.inner.config.cache.ttl.fetch.fresh,
            self.inner.config.cache.ttl.fetch.stale,
        );

        if options.cache_policy != CachePolicy::Bypass
            && let Some(cache) = &self.inner.cache
        {
            return fetch_cached_with_ttl_lazy(
                &self.inner.free_client,
                cache,
                url.as_str(),
                &fetch_opts,
                options.cache_policy,
                ttl,
                &paid_opts,
            )
            .await
            .map(|outcome| outcome.value);
        }
        match fetch_with_paid_lazy(
            &self.inner.free_client,
            url.as_str(),
            &fetch_opts,
            &paid_opts,
            None,
        )
        .await?
        {
            FreeFetchOutcome::Fetched(result) => Ok(result),
            FreeFetchOutcome::NotModified {
                final_url,
                validators: _,
            } => Err(FetchError::Http(HttpError::Status {
                status: StatusCode::NOT_MODIFIED,
                url: final_url,
            })),
        }
    }

    /// Executes a web search walking `config.search.order` (or
    /// `options.provider` alone) with configured TTL caching.
    ///
    /// # Errors
    ///
    /// Returns [`SearchError`] on invalid/unsupported flags or provider
    /// failure.
    pub async fn search(&self, options: SearchCallOptions) -> Result<SearchResult, SearchError> {
        let query = SearchQuery {
            query: options.query,
            limit: options.limit,
            include_domains: options.include_domains,
            exclude_domains: options.exclude_domains,
            since: options.since,
            exa_mode: options.search_type.unwrap_or(self.inner.config.exa.search),
            explicit_exa_type: options.search_type,
            perplexity_type: self.inner.config.perplexity.search,
            decisions: options.decisions,
            timeout: options.timeout.unwrap_or(self.inner.config.http.timeout),
        };
        let ttl = Policy::new(
            self.inner.config.cache.ttl.search.fresh,
            self.inner.config.cache.ttl.search.stale,
        );
        if options.cache_policy != CachePolicy::Bypass
            && let Some(cache) = &self.inner.cache
        {
            let key = search_cache_key(
                &query,
                &self.inner.config.search.order,
                options.paid,
                options.provider,
            );
            return cached_request(
                CacheSpec {
                    cache,
                    policy: options.cache_policy,
                    ttl,
                    stale_note: "served stale cached search results after provider failure",
                },
                key,
                |err| matches!(err, SearchError::Failed(_)),
                || async {
                    let keys = self.resolve_paid_keys(options.paid).await;
                    run_search(
                        &query,
                        &self.inner.config.search.order,
                        options.provider,
                        options.paid,
                        &keys,
                        &self.inner.search_endpoints,
                    )
                    .await
                },
            )
            .await;
        }
        let keys = self.resolve_paid_keys(options.paid).await;
        run_search(
            &query,
            &self.inner.config.search.order,
            options.provider,
            options.paid,
            &keys,
            &self.inner.search_endpoints,
        )
        .await
    }

    /// Synthesizes a cited web answer walking `config.answer.order` (or
    /// `options.provider` alone) with configured TTL caching.
    ///
    /// # Errors
    ///
    /// Returns [`AnswerError`] when the question is blank or every provider
    /// fails.
    pub async fn answer(&self, options: AnswerCallOptions) -> Result<AnswerResult, AnswerError> {
        let query = AnswerQuery {
            question: options.question,
            perplexity_target: self.inner.config.perplexity.target.clone(),
            timeout: options.timeout.unwrap_or(Duration::from_secs(30)),
        };
        let ttl = Policy::new(
            self.inner.config.cache.ttl.answer.fresh,
            self.inner.config.cache.ttl.answer.stale,
        );
        if options.cache_policy != CachePolicy::Bypass
            && let Some(cache) = &self.inner.cache
        {
            let key = answer_cache_key(
                &query,
                &self.inner.config.answer.order,
                options.paid,
                options.provider,
            );
            return cached_request(
                CacheSpec {
                    cache,
                    policy: options.cache_policy,
                    ttl,
                    stale_note: "served stale cached answer after provider failure",
                },
                key,
                |_| true,
                || async {
                    let keys = self.resolve_paid_keys(options.paid).await;
                    run_answer(
                        &query,
                        &self.inner.config.answer.order,
                        options.provider,
                        options.paid,
                        &keys,
                        &self.inner.answer_endpoints,
                    )
                    .await
                },
            )
            .await;
        }
        let keys = self.resolve_paid_keys(options.paid).await;
        run_answer(
            &query,
            &self.inner.config.answer.order,
            options.provider,
            options.paid,
            &keys,
            &self.inner.answer_endpoints,
        )
        .await
    }

    async fn resolve_paid_keys(&self, paid: PaidMode) -> PaidKeys {
        if paid == PaidMode::Disabled {
            return PaidKeys::default();
        }
        if let Some(explicit) = &self.inner.explicit_keys {
            return explicit.clone();
        }
        self.inner.secrets.resolve_paid_keys().await
    }
}
