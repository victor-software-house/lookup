//! High-level Rust SDK client (`LookupClient`) over `lookup-core` (`LKP-011`).
//!
//! `LookupClient` owns a shared [`Config`], [`PaidKeys`], redirect-following
//! anonymous HTTP client, optional `unixd-cache` handle, and injectable
//! provider endpoints so Rust applications, `lookup`, `lookup-mcp`, and
//! future language bindings share one cohesive entry point.

mod builder;
mod options;
pub mod render;
mod site;

use std::collections::BTreeMap;
use std::env;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use reqwest::{Client, StatusCode};
use unixd::cache::{Cache, Policy};
use unixd::tokio::AsyncRpcError;
use url::Url;

pub use self::builder::{ClientBuildError, LookupClientBuilder};
pub use self::options::{
    AnswerCallOptions, CrawlCallOptions, DecideCallOptions, FetchCallOptions, MapCallOptions,
    SearchCallOptions, SynthesizeCallOptions,
};
use crate::answer::{
    AnswerEndpoints, AnswerError, AnswerQuery, AnswerResult, AnswerRetryPolicy, answer_cache_key,
    run_answer,
};
use crate::cache::{
    CachePolicy, CacheSpec, CacheStatus, CallTelemetry, PaidMode, cached_request,
    fetch_cached_with_ttl_lazy,
};
use crate::config::{Config, ExaSearchMode, SearchProvider, load_config};
use crate::credentials::SecretBroker;
use crate::daemon::{DaemonRequest, default_socket_path, try_daemon_fetch};
use crate::decisions::{
    DecideEndpoints, DecideError, DecideQuery, DecideResult, DecisionCalibration, DecisionQuestion,
    decide_cache_key, parse_decision_specs, parse_decision_specs_with_prefix, run_decide,
};
use crate::fetch::{
    FetchError, FetchOptions, FetchResult, FreeFetchOutcome, HostCapabilityCache, normalize_url,
};
use crate::http::HttpError;
use crate::paid_fetch::{
    LazyPaidFetchOptions, LazyPaidKeys, PaidEndpoints, PaidKeys, fetch_with_paid_lazy,
};
use crate::render::format_search_evidence;
use crate::search::{
    SearchEndpoints, SearchError, SearchQuery, SearchResult, resolved_exa_search_mode, run_search,
    search_cache_key,
};
use crate::ssrf::{HostPolicy, check_url_syntax};

/// Default HTTP timeout applied when a search runs on Exa `type=deep` (via
/// `synthesize`, explicit `--type deep`, config, `additionalQueries`, or
/// multi-claim inline decisions) and the caller did not specify `--timeout`.
const EXA_DEEP_DEFAULT_TIMEOUT: Duration = Duration::from_secs(45);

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
    decide_endpoints: DecideEndpoints,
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
        let started = Instant::now();
        let uncached_status = self.uncached_cache_status(options.cache_policy);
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
        fetch_opts
            .highlights_query
            .clone_from(&options.highlights_query);
        fetch_opts.highlights_max_tokens = options.highlights_max_tokens;
        fetch_opts.parallel_max_age_seconds = self.inner.config.parallel.max_age_seconds;
        let post_decide = if options.decide.is_empty() {
            None
        } else {
            Some(parse_decision_specs(&options.decide).map_err(FetchError::Decision)?)
        };
        let mut result = if let Some(daemon_hit) = self
            .fetch_via_daemon(&url, &options, fetch_opts.timeout)
            .await?
        {
            daemon_hit
        } else {
            self.fetch_direct_or_cached(&url, &fetch_opts, &options, uncached_status)
                .await?
        };
        if let Some(questions) = post_decide {
            let decision_res = self
                .decide(DecideCallOptions {
                    state: result.body.clone(),
                    questions,
                    provider: options.decide_provider,
                    model: None,
                    timeout: options.timeout,
                    paid: options.paid,
                    cache_policy: options.cache_policy,
                })
                .await
                .map_err(|err| FetchError::Decision(err.to_string()))?;
            decision_res.append_notes_into(&mut result.notes);
            result.decisions = decision_res.answers;
        }
        CallTelemetry::set_duration(&mut result.telemetry, started.elapsed(), uncached_status);
        Ok(result)
    }

    async fn fetch_direct_or_cached(
        &self,
        url: &Url,
        fetch_opts: &FetchOptions,
        options: &FetchCallOptions,
        uncached_status: CacheStatus,
    ) -> Result<FetchResult, FetchError> {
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
                fetch_opts,
                options.cache_policy,
                ttl,
                &paid_opts,
            )
            .await
            .map(|outcome| outcome.payload);
        }

        match fetch_with_paid_lazy(
            &self.inner.free_client,
            url.as_str(),
            fetch_opts,
            &paid_opts,
            None,
        )
        .await?
        {
            FreeFetchOutcome::Fetched(mut fetched) => {
                CallTelemetry::apply_cache_outcome(&mut fetched.telemetry, uncached_status);
                Ok(fetched)
            }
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
        let started = Instant::now();
        let uncached_status = self.uncached_cache_status(options.cache_policy);
        let post_decide = resolve_post_decide_questions(&options.decisions, &options.decide)?;
        let mut query = SearchQuery {
            query: options.query,
            limit: options.limit,
            include_domains: options.include_domains,
            exclude_domains: options.exclude_domains,
            since: options.since,
            exa_mode: options.search_mode.unwrap_or(self.inner.config.exa.search),
            explicit_exa_mode: options.search_mode,
            additional_queries: options.additional_queries,
            perplexity_mode: self.inner.config.perplexity.search,
            parallel_mode: self.inner.config.parallel.search,
            parallel_max_age_seconds: self.inner.config.parallel.max_age_seconds,
            decisions: options.decisions,
            calibration: DecisionCalibration::from_config(&self.inner.config.decide),
            exa_dilution_limit: self.inner.config.decide.exa_dilution_limit,
            synthesize: options.synthesize,
            timeout: options.timeout.unwrap_or(self.inner.config.http.timeout),
        };
        query.timeout = effective_search_timeout(
            options.timeout,
            self.inner.config.http.timeout,
            options.provider,
            &query,
        );
        let ttl = Policy::new(
            self.inner.config.cache.ttl.search.fresh,
            self.inner.config.cache.ttl.search.stale,
        );
        let mut result = if options.cache_policy != CachePolicy::Bypass
            && let Some(cache) = &self.inner.cache
        {
            let key = search_cache_key(
                &query,
                &self.inner.config.search.order,
                options.paid,
                options.provider,
            );
            cached_request(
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
            .await?
        } else {
            let keys = self.resolve_paid_keys(options.paid).await;
            let mut live = run_search(
                &query,
                &self.inner.config.search.order,
                options.provider,
                options.paid,
                &keys,
                &self.inner.search_endpoints,
            )
            .await?;
            CallTelemetry::apply_cache_outcome(&mut live.telemetry, uncached_status);
            live
        };
        if let Some(questions) = post_decide {
            let state = format_search_evidence(&result);
            let decision_res = self
                .decide(DecideCallOptions {
                    state,
                    questions,
                    provider: options.decide_provider,
                    model: None,
                    timeout: options.timeout,
                    paid: options.paid,
                    cache_policy: options.cache_policy,
                })
                .await
                .map_err(|err| SearchError::Failed(format!("post-search decide failed: {err}")))?;
            decision_res.append_notes_into(&mut result.notes);
            for (name, answer) in decision_res.answers {
                result.decisions.insert(name, answer);
            }
        }
        CallTelemetry::set_duration(&mut result.telemetry, started.elapsed(), uncached_status);
        Ok(result)
    }

    /// Runs Exa deep synthesis (`outputSchema: { type: "text" }`) returning
    /// both synthesized prose with field-level grounding and supporting hits.
    ///
    /// # Errors
    ///
    /// Returns [`SearchError`] when the query is blank, `--type lite` is
    /// selected, or Exa fails.
    pub async fn synthesize(
        &self,
        options: SynthesizeCallOptions,
    ) -> Result<SearchResult, SearchError> {
        self.search(SearchCallOptions {
            query: options.query,
            limit: options.limit,
            include_domains: options.include_domains,
            exclude_domains: options.exclude_domains,
            since: options.since,
            search_mode: Some(options.search_mode),
            additional_queries: options.additional_queries,
            decisions: options.decisions,
            decide: Vec::new(),
            decide_provider: None,
            synthesize: true,
            provider: Some(SearchProvider::Exa),
            timeout: Some(options.timeout.unwrap_or(EXA_DEEP_DEFAULT_TIMEOUT)),
            paid: options.paid,
            cache_policy: options.cache_policy,
        })
        .await
    }

    /// Evaluates typed System-1 decision questions (`noul`, `choice`, `score`)
    /// in one batched request with short-vs-long context routing and
    /// configured TTL caching (`LKP-017`).
    ///
    /// # Errors
    ///
    /// Returns [`DecideError`] on empty state, invalid questions, `--no-paid`,
    /// or provider failure.
    pub async fn decide(&self, options: DecideCallOptions) -> Result<DecideResult, DecideError> {
        let started = Instant::now();
        let uncached_status = self.uncached_cache_status(options.cache_policy);
        if options.model.is_some() && options.provider.is_none() {
            return Err(DecideError::InvalidInput(
                "`--model` requires an explicit `--provider` (`typesafe` or `perplexity`)"
                    .to_owned(),
            ));
        }
        let query = DecideQuery {
            state: options.state,
            questions: options.questions,
            model: options.model,
            timeout: options.timeout.unwrap_or(Duration::from_secs(30)),
        };
        let ttl = Policy::new(
            self.inner.config.cache.ttl.decide.fresh,
            self.inner.config.cache.ttl.decide.stale,
        );
        let mut result = if options.cache_policy != CachePolicy::Bypass
            && let Some(cache) = &self.inner.cache
        {
            let key = decide_cache_key(
                &query,
                &self.inner.config.decide,
                options.provider,
                options.paid,
            );
            cached_request(
                CacheSpec {
                    cache,
                    policy: options.cache_policy,
                    ttl,
                    stale_note: "served stale cached decision after provider failure",
                },
                key,
                |err| matches!(err, DecideError::Failed(_)),
                || async {
                    let keys = self.resolve_paid_keys(options.paid).await;
                    run_decide(
                        &query,
                        &self.inner.config.decide,
                        options.provider,
                        options.paid,
                        &keys,
                        &self.inner.decide_endpoints,
                    )
                    .await
                },
            )
            .await?
        } else {
            let keys = self.resolve_paid_keys(options.paid).await;
            let mut live = run_decide(
                &query,
                &self.inner.config.decide,
                options.provider,
                options.paid,
                &keys,
                &self.inner.decide_endpoints,
            )
            .await?;
            CallTelemetry::apply_cache_outcome(&mut live.telemetry, uncached_status);
            live
        };
        CallTelemetry::set_duration(&mut result.telemetry, started.elapsed(), uncached_status);
        Ok(result)
    }

    /// Synthesizes a cited web answer walking `config.answer.order` (or
    /// `options.provider` alone) with configured TTL caching.
    ///
    /// # Errors
    ///
    /// Returns [`AnswerError`] when the question is blank or every provider
    /// fails.
    pub async fn answer(&self, options: AnswerCallOptions) -> Result<AnswerResult, AnswerError> {
        let started = Instant::now();
        let uncached_status = self.uncached_cache_status(options.cache_policy);
        let query = AnswerQuery {
            question: options.question,
            perplexity_target: self.inner.config.perplexity.target.clone(),
            timeout: options.timeout.unwrap_or(Duration::from_secs(30)),
            retry_429: AnswerRetryPolicy {
                max_retries: self.inner.config.answer.retry_429_max_retries,
                max_wait: self.inner.config.answer.retry_429_max_wait,
            },
        };
        let ttl = Policy::new(
            self.inner.config.cache.ttl.answer.fresh,
            self.inner.config.cache.ttl.answer.stale,
        );
        let mut result = if options.cache_policy != CachePolicy::Bypass
            && let Some(cache) = &self.inner.cache
        {
            let key = answer_cache_key(
                &query,
                &self.inner.config.answer.order,
                options.paid,
                options.provider,
            );
            cached_request(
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
            .await?
        } else {
            let keys = self.resolve_paid_keys(options.paid).await;
            let mut live = run_answer(
                &query,
                &self.inner.config.answer.order,
                options.provider,
                options.paid,
                &keys,
                &self.inner.answer_endpoints,
            )
            .await?;
            CallTelemetry::apply_cache_outcome(&mut live.telemetry, uncached_status);
            live
        };
        CallTelemetry::set_duration(&mut result.telemetry, started.elapsed(), uncached_status);
        Ok(result)
    }

    async fn fetch_via_daemon(
        &self,
        url: &Url,
        options: &FetchCallOptions,
        timeout: Duration,
    ) -> Result<Option<FetchResult>, FetchError> {
        if options.cache_policy == CachePolicy::Bypass
            || options.highlights_query.is_some()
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
    pub(super) fn uncached_cache_status(&self, policy: CachePolicy) -> CacheStatus {
        if policy == CachePolicy::Bypass || self.inner.cache.is_none() {
            CacheStatus::Bypass
        } else {
            CacheStatus::Miss
        }
    }
}

fn effective_search_timeout(
    explicit: Option<Duration>,
    default_timeout: Duration,
    provider: Option<SearchProvider>,
    query: &SearchQuery,
) -> Duration {
    explicit.unwrap_or_else(|| {
        let may_use_exa = match provider {
            None | Some(SearchProvider::Exa) => true,
            Some(
                SearchProvider::Perplexity | SearchProvider::Parallel | SearchProvider::DuckDuckGo,
            ) => false,
        };
        if may_use_exa && resolved_exa_search_mode(query).0 == ExaSearchMode::Deep {
            default_timeout.max(EXA_DEEP_DEFAULT_TIMEOUT)
        } else {
            default_timeout
        }
    })
}

fn resolve_post_decide_questions(
    decisions: &[String],
    decide: &[String],
) -> Result<Option<BTreeMap<String, DecisionQuestion>>, SearchError> {
    if decide.is_empty() {
        return Ok(None);
    }
    if decisions.is_empty() {
        return parse_decision_specs(decide)
            .map(Some)
            .map_err(SearchError::UnsupportedFlag);
    }
    let inline = parse_decision_specs(decisions).map_err(SearchError::UnsupportedFlag)?;
    let post = parse_decision_specs_with_prefix(decide, "decide_q")
        .map_err(SearchError::UnsupportedFlag)?;
    for name in post.keys() {
        if inline.contains_key(name) {
            return Err(SearchError::UnsupportedFlag(format!(
                "duplicate decision name `{name}` across inline search decisions and post-search decide; give them distinct `NAME=` keys"
            )));
        }
    }
    Ok(Some(post))
}
