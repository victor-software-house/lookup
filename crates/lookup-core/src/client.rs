//! High-level Rust SDK client (`LookupClient`) over `lookup-core` (`LKP-011`).
//!
//! `LookupClient` owns a shared [`Config`], [`PaidKeys`], redirect-following
//! anonymous HTTP client, optional `unixd-cache` handle, and injectable
//! provider endpoints so Rust applications, `lookup-cli`, `lookup-mcp`, and
//! future language bindings share one cohesive entry point.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use std::{env, error, fmt};

use reqwest::{Client, StatusCode};
use unixd::cache::{Cache, Error as CacheError, Policy};
use unixd::tokio::AsyncRpcError;
use url::Url;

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
use crate::daemon::{DaemonRequest, default_socket_path, try_daemon_fetch};
use crate::fetch::crawl::{CrawlError, CrawlOptions, CrawlResult, crawl_site};
use crate::fetch::map::{DEFAULT_MAP_LIMIT, MapError, MapOptions, MapResult, map_urls_lazy};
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

/// Per-call options for [`LookupClient::map`].
#[derive(Clone, Debug)]
pub struct MapCallOptions {
    /// Optional relevance query filtering discovered URLs.
    pub search: Option<String>,
    /// Keep only URLs matching one of these path prefixes.
    pub include_paths: Vec<String>,
    /// Exclude URLs matching any of these path prefixes.
    pub exclude_paths: Vec<String>,
    /// Include subdomains of the seed host.
    pub include_subdomains: bool,
    /// Strip query parameters when deduplicating URLs.
    pub ignore_query_params: bool,
    /// Maximum URLs returned (default 100).
    pub limit: usize,
    /// Optional timeout override (defaults to `[http].timeout`).
    pub timeout: Option<Duration>,
    /// Paid fallback policy (`Allowed` or `Disabled`).
    pub paid: PaidMode,
}

impl Default for MapCallOptions {
    fn default() -> Self {
        Self {
            search: None,
            include_paths: Vec::new(),
            exclude_paths: Vec::new(),
            include_subdomains: false,
            ignore_query_params: true,
            limit: DEFAULT_MAP_LIMIT,
            timeout: None,
            paid: PaidMode::Allowed,
        }
    }
}

/// Per-call options for [`LookupClient::crawl`]. Unset fields fall back to
/// `[crawl]` configuration defaults.
#[derive(Clone, Debug, Default)]
pub struct CrawlCallOptions {
    /// Override maximum pages fetched (defaults to `[crawl].max_pages`).
    pub max_pages: Option<usize>,
    /// Override maximum BFS depth (defaults to `[crawl].max_depth`).
    pub max_depth: Option<usize>,
    /// Override concurrent fetch count (defaults to `[crawl].concurrency`).
    pub concurrency: Option<usize>,
    /// Override child-prefix restriction (defaults to
    /// `[crawl].child_prefix_only`).
    pub child_prefix_only: Option<bool>,
    /// Override query-param dedup (defaults to `[crawl].ignore_query_params`).
    pub ignore_query_params: Option<bool>,
    /// Include subdomains of the seed host (default `false`).
    pub include_subdomains: bool,
    /// Optional explicit paid fetch provider override forwarded to each page.
    pub provider: Option<PaidFetchProvider>,
    /// Optional per-page timeout override.
    pub timeout: Option<Duration>,
    /// Paid step policy.
    pub paid: PaidMode,
    /// Cache policy.
    pub cache_policy: CachePolicy,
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
    daemon_socket: Option<PathBuf>,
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
    /// (falling back to defaults when absent), environment keys, and the
    /// default `unixd` daemon socket path.
    ///
    /// # Errors
    ///
    /// Returns [`ClientBuildError`] if HTTP client initialization fails.
    pub fn from_env() -> Result<Self, ClientBuildError> {
        let config = load_config(None).unwrap_or_default();
        let mut builder = Self::builder().config(config);
        if env::var_os("LOOKUP_CONFIG").is_none_or(|val| val.is_empty()) {
            builder = builder.daemon_socket(default_socket_path());
        }
        builder.build()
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
        if let Some(daemon_hit) = self
            .fetch_via_daemon(&url, &options, fetch_opts.timeout)
            .await?
        {
            return Ok(daemon_hit);
        }
        let key_source = self.inner.explicit_keys.as_ref().map_or_else(
            || LazyPaidKeys::Broker(&self.inner.secrets),
            LazyPaidKeys::Explicit,
        );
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

    /// Discovers candidate URLs on a seed host using free sources (`llms.txt`,
    /// `sitemap.xml`, 1-hop HTML links) with optional Firecrawl `/v2/map` paid
    /// fallback (`LKP-014`).
    ///
    /// # Errors
    ///
    /// Returns [`MapError`] on invalid or SSRF-blocked seed URLs.
    pub async fn map(&self, raw_url: &str, options: MapCallOptions) -> Result<MapResult, MapError> {
        let map_opts = MapOptions {
            search: options.search,
            include_paths: options.include_paths,
            exclude_paths: options.exclude_paths,
            include_subdomains: options.include_subdomains,
            ignore_query_params: options.ignore_query_params,
            limit: options.limit,
            timeout: options.timeout.unwrap_or(self.inner.config.http.timeout),
            ttfb_timeout: self.inner.config.http.ttfb_timeout,
            max_body_bytes: self.inner.config.http.max_body_bytes,
            host_policy: HostPolicy::from_http(&self.inner.config.http),
            paid: options.paid,
        };
        let key_source = self.inner.explicit_keys.as_ref().map_or_else(
            || LazyPaidKeys::Broker(&self.inner.secrets),
            LazyPaidKeys::Explicit,
        );
        map_urls_lazy(
            &self.inner.free_client,
            raw_url,
            &map_opts,
            key_source,
            &self.inner.paid_endpoints,
        )
        .await
    }

    /// Executes a strictly bounded BFS crawl starting from `raw_url` honoring
    /// `[crawl]` safety bounds and SSRF host policy (`LKP-014`).
    ///
    /// # Errors
    ///
    /// Returns [`CrawlError`] when the seed URL is invalid/blocked or zero
    /// pages could be fetched.
    pub async fn crawl(
        &self,
        raw_url: &str,
        options: CrawlCallOptions,
    ) -> Result<CrawlResult, CrawlError> {
        let defaults = &self.inner.config.crawl;
        let crawl_opts = CrawlOptions {
            max_pages: options.max_pages.unwrap_or(defaults.max_pages),
            max_depth: options.max_depth.unwrap_or(defaults.max_depth),
            concurrency: options.concurrency.unwrap_or(defaults.concurrency),
            child_prefix_only: options
                .child_prefix_only
                .unwrap_or(defaults.child_prefix_only),
            ignore_query_params: options
                .ignore_query_params
                .unwrap_or(defaults.ignore_query_params),
            include_subdomains: options.include_subdomains,
            provider: options.provider,
            timeout: options.timeout,
            paid: options.paid,
            cache_policy: options.cache_policy,
        };
        crawl_site(self, raw_url, &crawl_opts).await
    }

    async fn fetch_via_daemon(
        &self,
        url: &Url,
        options: &FetchCallOptions,
        timeout: Duration,
    ) -> Result<Option<FetchResult>, FetchError> {
        if options.cache_policy == CachePolicy::Bypass
            || self.inner.explicit_keys.is_some()
            || self.inner.cache.is_none()
            || self.inner.paid_endpoints != PaidEndpoints::default()
        {
            return Ok(None);
        }
        let Some(socket) = &self.inner.daemon_socket else {
            return Ok(None);
        };
        let req = DaemonRequest {
            url: url.to_string(),
            timeout_ms: u64::try_from(timeout.max(Duration::from_millis(1)).as_millis())
                .unwrap_or(u64::MAX),
            no_paid: options.paid == PaidMode::Disabled,
            refresh: options.cache_policy == CachePolicy::Refresh,
            provider: options.provider.map(|p| p.as_str().to_owned()),
            paid_order: self.inner.config.fetch.paid.clone(),
        };
        match try_daemon_fetch(socket, &req).await {
            Ok(hit) => Ok(hit),
            Err(AsyncRpcError::Remote(fault)) => Err(FetchError::Daemon {
                code: fault.code,
                message: fault.message,
            }),
            Err(other) => Err(FetchError::Daemon {
                code: "daemon_transport".to_owned(),
                message: other.to_string(),
            }),
        }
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
