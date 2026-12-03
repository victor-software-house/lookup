//! Bounded on-disk response cache built on `unixd-cache`.

use std::env;
use std::path::{Path, PathBuf};
use std::time::Duration;

use reqwest::Client;
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::task;
use unixd::cache::{
    Cache, Error as CacheError, Failure as CacheFailure, Key, Limits as CacheLimits, Lookup,
    Policy, default_root,
};
use url::Url;

use crate::config::{HttpConfig, PaidFetchProvider, default_fetch_paid_order};
use crate::fetch::{FetchError, FetchOptions, FetchResult, fetch_free_with_client, normalize_url};
use crate::http::{HttpError, build_fetch_client_with};
use crate::paid_fetch::{PaidFetchOptions, fetch_with_paid};
use crate::ssrf::{HostPolicy, check_public_url};

/// Schema version for serialized [`FetchResult`] cache entries.
pub const CACHE_SCHEMA_VERSION: u32 = 1;

/// Freshness horizon for `lookup fetch` responses (1 day).
pub const FETCH_FRESH: Duration = Duration::from_hours(24);

/// Stale-if-error horizon for `lookup fetch` responses (7 days).
pub const FETCH_STALE: Duration = Duration::from_hours(7 * 24);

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
    /// Skip reading cached entries, fetch fresh from upstream, and store the
    /// new result (falling back to stale on transient upstream failure).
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
    Ok(Key::builder("fetch")
        .part("url", normalized_url.as_str())?
        .part("mode", mode)?
        .build())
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
/// 5xx). Returns `None` for non-transient errors such as 404 or invalid URL.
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
        | FetchError::Http(HttpError::UnsupportedContentType { content_type: _ })
        | FetchError::NoUsableContent
        | FetchError::PaidFailed(_) => None,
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

/// Cached command output that can record a stale-fallback diagnostic note.
pub(crate) trait CacheableResult:
    Clone + Serialize + DeserializeOwned + Send + 'static
{
    fn push_note(&mut self, note: String);
}

impl CacheableResult for FetchResult {
    fn push_note(&mut self, note: String) {
        self.notes.push(note);
    }
}

/// Cache store, policy, TTL, and stale-fallback note for one cached call.
pub(crate) struct CacheSpec<'a> {
    pub cache: &'a Cache,
    pub policy: CachePolicy,
    pub ttl: Policy,
    pub stale_note: &'static str,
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
    if spec.policy == CachePolicy::Bypass {
        return produce().await;
    }

    let Ok(key) = key else {
        return produce().await;
    };

    if spec.policy == CachePolicy::Normal {
        let lookup_cache = spec.cache.clone();
        let lookup_key = key.clone();
        if let Ok(Ok(Lookup::Fresh(cached))) =
            task::spawn_blocking(move || lookup_cache.lookup::<T>(&lookup_key)).await
        {
            return Ok(cached.value);
        }
    }

    let lock_cache = spec.cache.clone();
    let lock_key = key.clone();
    let Ok(Ok(lock)) = task::spawn_blocking(move || lock_cache.lock(&lock_key)).await else {
        return produce().await;
    };

    let Ok((lock, under_lock)) = task::spawn_blocking(move || {
        let state = lock.lookup::<T>();
        (lock, state)
    })
    .await
    else {
        return produce().await;
    };

    let stale_candidate = match under_lock {
        Ok(Lookup::Fresh(cached)) if spec.policy == CachePolicy::Normal => return Ok(cached.value),
        Ok(Lookup::Fresh(cached) | Lookup::Stale(cached)) => Some(cached.value),
        Ok(Lookup::Miss) | Err(_) => None,
    };

    match produce().await {
        Ok(result) => {
            let to_store = result.clone();
            let _ = task::spawn_blocking(move || {
                let _ = lock.store(&to_store, spec.ttl);
            })
            .await;
            Ok(result)
        }
        Err(error) => {
            if serves_stale(&error)
                && let Some(mut stale) = stale_candidate
            {
                stale.push_note(spec.stale_note.to_owned());
                return Ok(stale);
            }
            Err(error)
        }
    }
}

/// Fetches `raw_url` through `cache` using a caller-supplied [`Client`].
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
    check_public_url(&url, options.host_policy)
        .await
        .map_err(|err| FetchError::InvalidUrl(err.to_string()))?;
    cached_request(
        CacheSpec {
            cache,
            policy,
            ttl: Policy::new(FETCH_FRESH, FETCH_STALE),
            stale_note: "served stale cache entry after transient upstream failure",
        },
        fetch_cache_key(&url, paid),
        |error| classify_failure(error).is_some_and(CacheFailure::serves_stale),
        || fetch_free_with_client(client, url.as_str(), options),
    )
    .await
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

/// Fetches `raw_url` through `cache` with paid fallback support and explicit
/// cache freshness/stale `ttl`.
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
    let url = normalize_url(raw_url)?;
    check_public_url(&url, options.host_policy)
        .await
        .map_err(|err| FetchError::InvalidUrl(err.to_string()))?;
    cached_request(
        CacheSpec {
            cache,
            policy,
            ttl,
            stale_note: "served stale cache entry after transient upstream failure",
        },
        fetch_cache_key_for_order(&url, paid_opts.paid, paid_opts.only, paid_opts.order),
        |error| classify_failure(error).is_some_and(CacheFailure::serves_stale),
        || fetch_with_paid(client, url.as_str(), options, paid_opts),
    )
    .await
}
