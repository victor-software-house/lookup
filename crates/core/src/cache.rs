//! Bounded on-disk response cache built on `unixd-cache` with conditional
//! `ETag` / `Last-Modified` 304 revalidation and bounded in-memory hot tier
//! (`memory`).

pub mod memory;
mod telemetry;

use std::env;
use std::path::{Path, PathBuf};
use std::time::Duration;

use reqwest::{Client, StatusCode};
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::task;
use unixd::cache::{
    Cache, Error as CacheError, Failure as CacheFailure, Key, Limits as CacheLimits, Lookup,
    Policy, default_root,
};
use url::Url;

pub use self::memory::MemoryHotCache;
pub use self::telemetry::{CacheStatus, CallTelemetry};
use crate::config::{HttpConfig, PaidFetchProvider, default_fetch_paid_order};
use crate::fetch::{
    FetchError, FetchOptions, FetchResult, FreeFetchOutcome, fetch_free_conditional, normalize_url,
};
use crate::http::{HttpError, build_fetch_client_with};
use crate::paid_fetch::{PaidFetchOptions, PaidKeySource, fetch_with_paid_lazy};
use crate::ssrf::{HostPolicy, check_url_syntax};

/// Schema version for serialized cache entries.
pub const CACHE_SCHEMA_VERSION: u32 = 2;

/// Freshness horizon for `lookup fetch` responses (1 day).
pub const FETCH_FRESH: Duration = Duration::from_hours(24);

/// Stale-if-error horizon for `lookup fetch` responses (7 days).
pub const FETCH_STALE: Duration = Duration::from_hours(7 * 24);

const STALE_FETCH_NOTE: &str = "served stale cache entry after transient upstream failure";

/// Paid-step policy included in cache keys (`default` vs `free`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PaidMode {
    /// Paid steps are permitted when configured.
    #[default]
    Allowed,
    /// `--no-paid`: free steps only.
    Disabled,
}

/// Cache behaviour for one fetch call.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CachePolicy {
    /// Read fresh entries, store new entries, and serve stale on transient
    /// upstream failures.
    #[default]
    Normal,
    /// Skip reading cached entries, fetch fresh from upstream (revalidating
    /// via `If-None-Match` / `If-Modified-Since` when validators exist), and
    /// store the new result (falling back to stale on transient upstream
    /// failure).
    Refresh,
    /// Skip both reading and writing the cache.
    Bypass,
}

/// Resolves the cache root directory: `LOOKUP_CACHE_DIR` when set and
/// non-empty, otherwise `unixd::cache::default_root("lookup")`.
#[must_use]
pub fn resolve_cache_root() -> Option<PathBuf> {
    if let Some(override_dir) = env::var_os("LOOKUP_CACHE_DIR")
        && !override_dir.is_empty()
    {
        return Some(PathBuf::from(override_dir));
    }
    default_root("lookup")
}

/// Opens the `lookup` disk cache at `root` with the compiled default bounds
/// (256 MiB, 10,000 entries, 8 MiB per entry).
///
/// # Errors
///
/// Returns [`CacheError`] if `root` is not a private user-owned directory.
pub fn open_cache(root: &Path) -> Result<Cache, CacheError> {
    open_cache_with_limits(root, CacheLimits::default())
}

/// Opens the `lookup` disk cache at `root` with explicit [`CacheLimits`] from
/// configuration.
///
/// # Errors
///
/// Returns [`CacheError`] if `root` is not a private user-owned directory.
pub fn open_cache_with_limits(root: &Path, limits: CacheLimits) -> Result<Cache, CacheError> {
    Cache::open(root, CACHE_SCHEMA_VERSION, limits)
}

/// Builds the deterministic cache key for a `fetch` request.
///
/// Keys include only the command, normalized URL, and paid-step policy. API
/// keys and output formats are never included.
///
/// # Errors
///
/// Returns [`CacheError`] only if a duplicate part name were ever added.
pub fn fetch_cache_key(normalized_url: &Url, paid: PaidMode) -> Result<Key, CacheError> {
    fetch_cache_key_for(normalized_url, paid, None)
}

/// Builds the deterministic cache key for a `fetch` request including an
/// optional explicit `--provider` override and configured paid order.
///
/// Keys never include API keys or output formats.
///
/// # Errors
///
/// Returns [`CacheError`] only if a duplicate part name were ever added.
pub fn fetch_cache_key_for_order(
    normalized_url: &Url,
    paid: PaidMode,
    provider: Option<PaidFetchProvider>,
    order: &[PaidFetchProvider],
) -> Result<Key, CacheError> {
    fetch_cache_key_with_highlights(normalized_url, paid, provider, order, None, None)
}

/// Builds the deterministic cache key for a `fetch` request including an
/// explicit paid-fallback provider order and optional query-focused highlight
/// extraction parameters.
///
/// Omits Parallel Extract `max_age_seconds`; use
/// [`fetch_cache_key_for_options`] when full [`FetchOptions`] are available.
///
/// # Errors
///
/// Returns [`CacheError`] if a key part fails validation.
pub fn fetch_cache_key_with_highlights(
    normalized_url: &Url,
    paid: PaidMode,
    provider: Option<PaidFetchProvider>,
    order: &[PaidFetchProvider],
    highlights_query: Option<&str>,
    highlights_max_tokens: Option<u64>,
) -> Result<Key, CacheError> {
    let options = FetchOptions::default()
        .maybe_highlights_query(highlights_query.map(ToOwned::to_owned))
        .maybe_highlights_max_tokens(highlights_max_tokens);
    build_fetch_cache_key(normalized_url, paid, provider, order, &options)
}

/// Builds the deterministic cache key for a `fetch` request from the full
/// [`FetchOptions`], isolating highlights settings and Parallel Extract
/// freshness routing (`parallel_max_age_seconds`) whenever Parallel can run.
///
/// # Errors
///
/// Returns [`CacheError`] if a key part fails validation.
pub fn fetch_cache_key_for_options(
    normalized_url: &Url,
    paid: PaidMode,
    provider: Option<PaidFetchProvider>,
    order: &[PaidFetchProvider],
    options: &FetchOptions,
) -> Result<Key, CacheError> {
    build_fetch_cache_key(normalized_url, paid, provider, order, options)
}

fn build_fetch_cache_key(
    normalized_url: &Url,
    paid: PaidMode,
    provider: Option<PaidFetchProvider>,
    order: &[PaidFetchProvider],
    options: &FetchOptions,
) -> Result<Key, CacheError> {
    let default_order = default_fetch_paid_order();
    let mode = match (paid, provider) {
        (PaidMode::Disabled, _) => "free".to_owned(),
        (PaidMode::Allowed, Some(p)) => p.as_str().to_owned(),
        (PaidMode::Allowed, None) if order.is_empty() || order == default_order.as_slice() => {
            "default".to_owned()
        }
        (PaidMode::Allowed, None) => {
            let names: Vec<&str> = order
                .iter()
                .copied()
                .map(PaidFetchProvider::as_str)
                .collect();
            format!("order:{}", names.join(","))
        }
    };
    let mut builder = Key::builder("fetch")
        .part("url", normalized_url.as_str())?
        .part("mode", mode)?;
    if let Some(query) = options
        .highlights_query
        .as_deref()
        .map(str::trim)
        .filter(|q| !q.is_empty())
    {
        builder = builder.part("highlights_query", query)?;
        if let Some(tokens) = options.highlights_max_tokens {
            builder = builder.part("highlights_max_tokens", tokens.to_string())?;
        }
    }
    if !options.context_criteria.is_empty() {
        builder = builder.part("context_criteria", options.context_criteria.join("\u{1f}"))?;
    }
    let paid_enabled = match paid {
        PaidMode::Disabled => false,
        PaidMode::Allowed => true,
    };
    let perplexity_participates = paid_enabled
        && provider.map_or_else(
            || {
                let effective = if order.is_empty() { default_order.as_slice() } else { order };
                effective.contains(&PaidFetchProvider::Perplexity)
            },
            |p| p == PaidFetchProvider::Perplexity,
        );
    if perplexity_participates && let Some(max_age) = options.perplexity_max_age_seconds {
        builder = builder.part("perplexity_max_age", max_age.to_string())?;
    }
    let parallel_participates = paid_enabled
        && provider.map_or_else(
            || {
                let effective = if order.is_empty() { default_order.as_slice() } else { order };
                effective.contains(&PaidFetchProvider::Parallel)
            },
            |p| p == PaidFetchProvider::Parallel,
        );
    if parallel_participates && let Some(max_age) = options.parallel_max_age_seconds {
        builder = builder.part("parallel_max_age", max_age.to_string())?;
    }
    Ok(builder.build())
}

/// Builds the deterministic cache key for a `fetch` request including an
/// optional explicit `--provider` override.
///
/// Keys never include API keys or output formats.
///
/// # Errors
///
/// Returns [`CacheError`] only if a duplicate part name were ever added.
pub fn fetch_cache_key_for(
    normalized_url: &Url,
    paid: PaidMode,
    provider: Option<PaidFetchProvider>,
) -> Result<Key, CacheError> {
    fetch_cache_key_for_order(normalized_url, paid, provider, &[])
}

/// Maps a [`FetchError`] to a [`CacheFailure`] when the upstream failure is
/// eligible to serve a stale cached entry (timeout, network error, 429, or
/// 5xx). Returns `None` for non-transient errors such as 404, anti-bot barrier,
/// or invalid URL.
#[must_use]
pub fn classify_failure(error: &FetchError) -> Option<CacheFailure> {
    match error {
        FetchError::Http(HttpError::Timeout) => Some(CacheFailure::Timeout),
        FetchError::Http(HttpError::Transport(_)) => Some(CacheFailure::Network),
        FetchError::Http(HttpError::Status { status, url: _ }) => {
            let failure = CacheFailure::Status(status.as_u16());
            failure.serves_stale().then_some(failure)
        }
        FetchError::InvalidUrl(_)
        | FetchError::ClientInit(_)
        | FetchError::Http(HttpError::UnsupportedMedia { mime: _ })
        | FetchError::Barrier(_)
        | FetchError::NoUsableContent
        | FetchError::PaidFailed(_)
        | FetchError::Decision(_)
        | FetchError::Daemon {
            code: _,
            message: _,
        } => None,
    }
}

/// Fetches `raw_url` through `cache` according to `policy` using a fresh
/// anonymous HTTP client.
///
/// # Errors
///
/// Returns [`FetchError`] when URL normalization or upstream fetching fails
/// with no usable stale entry.
pub async fn fetch_cached(
    cache: &Cache,
    raw_url: &str,
    options: &FetchOptions,
    policy: CachePolicy,
    paid: PaidMode,
) -> Result<FetchResult, FetchError> {
    let http = HttpConfig {
        allow_private_hosts: options.host_policy == HostPolicy::AllowPrivate,
        ..HttpConfig::default()
    };
    let client = build_fetch_client_with(&http).map_err(FetchError::ClientInit)?;
    fetch_cached_with_client(&client, cache, raw_url, options, policy, paid).await
}

/// Cached command output that can record a stale-fallback diagnostic note and
/// resolved cache status.
pub(crate) trait CacheableResult:
    Clone + Serialize + DeserializeOwned + Send + 'static
{
    fn push_note(&mut self, note: String);
    fn apply_cache_outcome(&mut self, status: CacheStatus);
    fn is_partial(&self) -> bool {
        false
    }
    fn covers_partial(&self, _partial: &Self) -> bool {
        true
    }
}

impl CacheableResult for FetchResult {
    fn push_note(&mut self, note: String) {
        self.notes.push(note);
    }

    fn apply_cache_outcome(&mut self, status: CacheStatus) {
        let effective = if status == CacheStatus::Miss
            && self
                .telemetry
                .as_ref()
                .is_some_and(|t| t.cache_status == CacheStatus::Revalidated)
        {
            CacheStatus::Revalidated
        } else {
            status
        };
        CallTelemetry::apply_cache_outcome(&mut self.telemetry, effective);
    }
}

/// Cache store, policy, TTL, and stale-fallback note for one cached call.
pub(crate) struct CacheSpec<'a> {
    pub cache: &'a Cache,
    pub policy: CachePolicy,
    pub ttl: Policy,
    pub stale_note: &'static str,
}

/// Value returned by the cache layer together with its remaining freshness
/// window (`None` when served from a stale fallback or bypassed cache).
pub(crate) struct CachedOutcome<T> {
    pub payload: T,
    pub remaining_fresh: Option<Duration>,
}

/// Executes `produce` behind `spec.cache` with cross-process per-key locking,
/// double-checked fresh reads, and optional stale-if-error fallback.
pub(crate) async fn cached_request<T, E, F, Fut>(
    spec: CacheSpec<'_>,
    key: Result<Key, CacheError>,
    serves_stale: impl Fn(&E) -> bool,
    produce: F,
) -> Result<T, E>
where
    T: CacheableResult,
    F: FnOnce() -> Fut,
    Fut: Future<Output = Result<T, E>>,
{
    cached_request_with_candidate(spec, key, serves_stale, |_candidate| produce())
        .await
        .map(|outcome| outcome.payload)
}

fn uncached_outcome<T: CacheableResult>(mut payload: T, status: CacheStatus) -> CachedOutcome<T> {
    payload.apply_cache_outcome(status);
    CachedOutcome {
        payload,
        remaining_fresh: None,
    }
}

fn fresh_hit_outcome<T: CacheableResult>(
    mut payload: T,
    age_ms: u64,
    fresh_ttl: Duration,
) -> CachedOutcome<T> {
    let remaining_fresh = fresh_ttl.saturating_sub(Duration::from_millis(age_ms));
    payload.apply_cache_outcome(CacheStatus::Hit);
    CachedOutcome {
        payload,
        remaining_fresh: (!remaining_fresh.is_zero()).then_some(remaining_fresh),
    }
}

/// Like [`cached_request`], passing any existing stale or refreshable entry
/// into `produce` so callers can perform conditional HTTP 304 revalidation and
/// returning the exact remaining freshness duration.
pub(crate) async fn cached_request_with_candidate<T, E, F, Fut>(
    spec: CacheSpec<'_>,
    key: Result<Key, CacheError>,
    serves_stale: impl Fn(&E) -> bool,
    produce: F,
) -> Result<CachedOutcome<T>, E>
where
    T: CacheableResult,
    F: FnOnce(Option<T>) -> Fut,
    Fut: Future<Output = Result<T, E>>,
{
    if spec.policy == CachePolicy::Bypass {
        return produce(None)
            .await
            .map(|value| uncached_outcome(value, CacheStatus::Bypass));
    }

    let Ok(key) = key else {
        return produce(None)
            .await
            .map(|value| uncached_outcome(value, CacheStatus::Miss));
    };

    if spec.policy == CachePolicy::Normal {
        let lookup_cache = spec.cache.clone();
        let lookup_key = key.clone();
        if let Ok(Ok(Lookup::Fresh(cached))) =
            task::spawn_blocking(move || lookup_cache.lookup::<T>(&lookup_key)).await
        {
            return Ok(fresh_hit_outcome(
                cached.value,
                cached.age_ms,
                spec.ttl.fresh,
            ));
        }
    }

    let lock_cache = spec.cache.clone();
    let lock_key = key.clone();
    let Ok(Ok(lock)) = task::spawn_blocking(move || lock_cache.lock(&lock_key)).await else {
        return produce(None)
            .await
            .map(|value| uncached_outcome(value, CacheStatus::Miss));
    };

    let Ok((lock, under_lock)) = task::spawn_blocking(move || {
        let state = lock.lookup::<T>();
        (lock, state)
    })
    .await
    else {
        return produce(None)
            .await
            .map(|value| uncached_outcome(value, CacheStatus::Miss));
    };

    let stale_candidate = match under_lock {
        Ok(Lookup::Fresh(cached)) if spec.policy == CachePolicy::Normal => {
            return Ok(fresh_hit_outcome(
                cached.value,
                cached.age_ms,
                spec.ttl.fresh,
            ));
        }
        Ok(Lookup::Fresh(cached) | Lookup::Stale(cached)) => Some(cached.value),
        Ok(Lookup::Miss) | Err(_) => None,
    };

    match produce(stale_candidate.clone()).await {
        Ok(mut result) => {
            if result.is_partial() {
                if let Some(mut stale) =
                    stale_candidate.filter(|stale| stale.covers_partial(&result))
                {
                    stale.push_note(spec.stale_note.to_owned());
                    stale.apply_cache_outcome(CacheStatus::Stale);
                    return Ok(CachedOutcome {
                        payload: stale,
                        remaining_fresh: None,
                    });
                }
                result.apply_cache_outcome(CacheStatus::Miss);
                return Ok(CachedOutcome {
                    payload: result,
                    remaining_fresh: None,
                });
            }
            let to_store = result.clone();
            let _ = task::spawn_blocking(move || {
                let _ = lock.store(&to_store, spec.ttl);
            })
            .await;
            result.apply_cache_outcome(CacheStatus::Miss);
            Ok(CachedOutcome {
                payload: result,
                remaining_fresh: (!spec.ttl.fresh.is_zero()).then_some(spec.ttl.fresh),
            })
        }
        Err(error) => {
            if serves_stale(&error)
                && let Some(mut stale) = stale_candidate
            {
                stale.push_note(spec.stale_note.to_owned());
                stale.apply_cache_outcome(CacheStatus::Stale);
                return Ok(CachedOutcome {
                    payload: stale,
                    remaining_fresh: None,
                });
            }
            Err(error)
        }
    }
}

/// Fetches `raw_url` through `cache` using a caller-supplied [`Client`],
/// revalidating stale or refreshed entries with `If-None-Match` /
/// `If-Modified-Since` when validators exist.
///
/// # Errors
///
/// Returns [`FetchError`] when URL normalization or upstream fetching fails
/// with no usable stale entry.
pub async fn fetch_cached_with_client(
    client: &Client,
    cache: &Cache,
    raw_url: &str,
    options: &FetchOptions,
    policy: CachePolicy,
    paid: PaidMode,
) -> Result<FetchResult, FetchError> {
    let url = normalize_url(raw_url)?;
    check_url_syntax(&url, options.host_policy)
        .map_err(|err| FetchError::InvalidUrl(err.to_string()))?;
    cached_request_with_candidate(
        CacheSpec {
            cache,
            policy,
            ttl: Policy::new(FETCH_FRESH, FETCH_STALE),
            stale_note: STALE_FETCH_NOTE,
        },
        fetch_cache_key(&url, paid),
        |error| classify_failure(error).is_some_and(CacheFailure::serves_stale),
        |candidate| async move {
            let cond = candidate.as_ref().and_then(FetchResult::validators);
            let outcome =
                fetch_free_conditional(client, url.as_str(), options, cond.as_ref()).await?;
            resolve_conditional_outcome(outcome, candidate)
        },
    )
    .await
    .map(|outcome| outcome.payload)
}

/// Fetches `raw_url` through `cache` with paid fallback support (`LKP-004`).
///
/// # Errors
///
/// Returns [`FetchError`] when URL normalization, free fetch, or paid steps
/// fail with no usable stale entry.
pub async fn fetch_cached_with_paid(
    client: &Client,
    cache: &Cache,
    raw_url: &str,
    options: &FetchOptions,
    policy: CachePolicy,
    paid_opts: &PaidFetchOptions<'_>,
) -> Result<FetchResult, FetchError> {
    fetch_cached_with_ttl(
        client,
        cache,
        raw_url,
        options,
        policy,
        Policy::new(FETCH_FRESH, FETCH_STALE),
        paid_opts,
    )
    .await
}

/// Fetches `raw_url` through `cache` with paid fallback support, conditional
/// 304 revalidation, and explicit cache freshness/stale `ttl`.
///
/// # Errors
///
/// Returns [`FetchError`] when URL normalization, free fetch, or paid steps
/// fail with no usable stale entry.
pub async fn fetch_cached_with_ttl(
    client: &Client,
    cache: &Cache,
    raw_url: &str,
    options: &FetchOptions,
    policy: CachePolicy,
    ttl: Policy,
    paid_opts: &PaidFetchOptions<'_>,
) -> Result<FetchResult, FetchError> {
    fetch_cached_with_ttl_meta(client, cache, raw_url, options, policy, ttl, paid_opts)
        .await
        .map(|outcome| outcome.payload)
}

pub(crate) async fn fetch_cached_with_ttl_meta(
    client: &Client,
    cache: &Cache,
    raw_url: &str,
    options: &FetchOptions,
    policy: CachePolicy,
    ttl: Policy,
    paid_opts: &PaidFetchOptions<'_>,
) -> Result<CachedOutcome<FetchResult>, FetchError> {
    fetch_cached_with_ttl_lazy(client, cache, raw_url, options, policy, ttl, paid_opts).await
}

pub(crate) async fn fetch_cached_with_ttl_lazy<'a, K: PaidKeySource<'a>>(
    client: &Client,
    cache: &Cache,
    raw_url: &str,
    options: &FetchOptions,
    policy: CachePolicy,
    ttl: Policy,
    paid_opts: &PaidFetchOptions<'a, K>,
) -> Result<CachedOutcome<FetchResult>, FetchError> {
    let url = normalize_url(raw_url)?;
    check_url_syntax(&url, options.host_policy)
        .map_err(|err| FetchError::InvalidUrl(err.to_string()))?;
    cached_request_with_candidate(
        CacheSpec {
            cache,
            policy,
            ttl,
            stale_note: STALE_FETCH_NOTE,
        },
        fetch_cache_key_for_options(
            &url,
            paid_opts.paid,
            paid_opts.only,
            paid_opts.order,
            options,
        ),
        |error| classify_failure(error).is_some_and(CacheFailure::serves_stale),
        |candidate| async move {
            let cond = paid_opts
                .only
                .is_none()
                .then(|| candidate.as_ref().and_then(FetchResult::validators))
                .flatten();
            let outcome =
                fetch_with_paid_lazy(client, url.as_str(), options, paid_opts, cond.as_ref())
                    .await?;
            resolve_conditional_outcome(outcome, candidate)
        },
    )
    .await
}

fn resolve_conditional_outcome(
    outcome: FreeFetchOutcome,
    candidate: Option<FetchResult>,
) -> Result<FetchResult, FetchError> {
    match outcome {
        FreeFetchOutcome::Fetched(result) => Ok(result),
        FreeFetchOutcome::NotModified {
            final_url,
            validators,
        } => candidate.map_or_else(
            || {
                Err(FetchError::Http(HttpError::Status {
                    status: StatusCode::NOT_MODIFIED,
                    url: final_url.clone(),
                }))
            },
            |mut cached| {
                cached.final_url = final_url.to_string();
                if let Some(etag) = validators.etag {
                    cached.etag = Some(etag);
                }
                if let Some(last_modified) = validators.last_modified {
                    cached.last_modified = Some(last_modified);
                }
                cached.notes.retain(|note| note != STALE_FETCH_NOTE);
                CallTelemetry::apply_cache_outcome(&mut cached.telemetry, CacheStatus::Revalidated);
                Ok(cached)
            },
        ),
    }
}
