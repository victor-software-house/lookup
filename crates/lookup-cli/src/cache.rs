//! Bounded on-disk response cache built on `unixd-cache`.

use std::env;
use std::path::{Path, PathBuf};
use std::time::Duration;

use reqwest::Client;
use tokio::task;
use unixd::cache::{
    Cache, Error as CacheError, Failure as CacheFailure, Key, Limits as CacheLimits, Lookup,
    Policy, default_root,
};
use url::Url;

use crate::config::{PaidFetchProvider, default_fetch_paid_order};
use crate::fetch::{FetchError, FetchOptions, FetchResult, fetch_free_with_client, normalize_url};
use crate::http::{HttpError, build_fetch_client};
use crate::paid_fetch::{PaidFetchOptions, fetch_with_paid};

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

/// Opens the `lookup` disk cache at `root` with the design's bounds (256 MiB,
/// 10,000 entries, 8 MiB per entry).
///
/// # Errors
///
/// Returns [`CacheError`] if `root` is not a private user-owned directory.
pub fn open_cache(root: &Path) -> Result<Cache, CacheError> {
    Cache::open(root, CACHE_SCHEMA_VERSION, CacheLimits::default())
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
    let client = build_fetch_client().map_err(FetchError::ClientInit)?;
    fetch_cached_with_client(&client, cache, raw_url, options, policy, paid).await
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
    if policy == CachePolicy::Bypass {
        return fetch_free_with_client(client, url.as_str(), options).await;
    }

    let Ok(key) = fetch_cache_key(&url, paid) else {
        return fetch_free_with_client(client, url.as_str(), options).await;
    };

    // Fast unlocked read for normal policy.
    if policy == CachePolicy::Normal {
        let lookup_cache = cache.clone();
        let lookup_key = key.clone();
        if let Ok(Ok(Lookup::Fresh(cached))) =
            task::spawn_blocking(move || lookup_cache.lookup::<FetchResult>(&lookup_key)).await
        {
            return Ok(cached.value);
        }
    }

    // Acquire per-key cross-process lock off the async executor.
    let lock_cache = cache.clone();
    let lock_key = key.clone();
    let Ok(Ok(lock)) = task::spawn_blocking(move || lock_cache.lock(&lock_key)).await else {
        return fetch_free_with_client(client, url.as_str(), options).await;
    };

    // Re-check under the lock and keep any stale entry for transient failures.
    let Ok((lock, under_lock)) = task::spawn_blocking(move || {
        let state = lock.lookup::<FetchResult>();
        (lock, state)
    })
    .await
    else {
        return fetch_free_with_client(client, url.as_str(), options).await;
    };

    let stale_candidate = match under_lock {
        Ok(Lookup::Fresh(cached)) if policy == CachePolicy::Normal => return Ok(cached.value),
        Ok(Lookup::Fresh(cached) | Lookup::Stale(cached)) => Some(cached.value),
        Ok(Lookup::Miss) | Err(_) => None,
    };

    match fetch_free_with_client(client, url.as_str(), options).await {
        Ok(result) => {
            let to_store = result.clone();
            let _ = task::spawn_blocking(move || {
                let _ = lock.store(&to_store, Policy::new(FETCH_FRESH, FETCH_STALE));
            })
            .await;
            Ok(result)
        }
        Err(error) => {
            if let Some(failure) = classify_failure(&error)
                && failure.serves_stale()
                && let Some(mut stale) = stale_candidate
            {
                stale
                    .notes
                    .push("served stale cache entry after transient upstream failure".to_owned());
                return Ok(stale);
            }
            Err(error)
        }
    }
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
    let url = normalize_url(raw_url)?;
    if policy == CachePolicy::Bypass {
        return fetch_with_paid(client, url.as_str(), options, paid_opts).await;
    }

    let Ok(key) = fetch_cache_key_for_order(&url, paid_opts.paid, paid_opts.only, paid_opts.order)
    else {
        return fetch_with_paid(client, url.as_str(), options, paid_opts).await;
    };

    if policy == CachePolicy::Normal {
        let lookup_cache = cache.clone();
        let lookup_key = key.clone();
        if let Ok(Ok(Lookup::Fresh(cached))) =
            task::spawn_blocking(move || lookup_cache.lookup::<FetchResult>(&lookup_key)).await
        {
            return Ok(cached.value);
        }
    }

    let lock_cache = cache.clone();
    let lock_key = key.clone();
    let Ok(Ok(lock)) = task::spawn_blocking(move || lock_cache.lock(&lock_key)).await else {
        return fetch_with_paid(client, url.as_str(), options, paid_opts).await;
    };

    let Ok((lock, under_lock)) = task::spawn_blocking(move || {
        let state = lock.lookup::<FetchResult>();
        (lock, state)
    })
    .await
    else {
        return fetch_with_paid(client, url.as_str(), options, paid_opts).await;
    };

    let stale_candidate = match under_lock {
        Ok(Lookup::Fresh(cached)) if policy == CachePolicy::Normal => return Ok(cached.value),
        Ok(Lookup::Fresh(cached) | Lookup::Stale(cached)) => Some(cached.value),
        Ok(Lookup::Miss) | Err(_) => None,
    };

    match fetch_with_paid(client, url.as_str(), options, paid_opts).await {
        Ok(result) => {
            let to_store = result.clone();
            let _ = task::spawn_blocking(move || {
                let _ = lock.store(&to_store, Policy::new(FETCH_FRESH, FETCH_STALE));
            })
            .await;
            Ok(result)
        }
        Err(error) => {
            if let Some(failure) = classify_failure(&error)
                && failure.serves_stale()
                && let Some(mut stale) = stale_candidate
            {
                stale
                    .notes
                    .push("served stale cache entry after transient upstream failure".to_owned());
                return Ok(stale);
            }
            Err(error)
        }
    }
}
