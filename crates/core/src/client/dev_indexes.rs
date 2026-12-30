//! SDK methods for developer package/security (`LookupClient::pkg`) and
//! library documentation (`LookupClient::docs`) indexes.

use std::time::Instant;

use unixd::cache::Policy;

use super::{
    LookupClient,
    options::{DocsCallOptions, PkgCallOptions},
};
use crate::{
    cache::{CachePolicy, CacheSpec, CallTelemetry, PaidMode, cached_request},
    docs::{
        DocsCredentials, DocsEndpoints, DocsError, DocsResult, DocsRunContext, docs_cache_key,
        run_docs_search,
    },
    http::effective_user_agent,
    pkg::{PkgEndpoints, PkgError, PkgResult, PkgRunContext, pkg_cache_key, run_pkg_search},
};

impl LookupClient {
    /// Searches free package registries (`crates-io`, `npm`, `pkg-go-dev`,
    /// `deps-dev`, `osv`) with `unixd-cache` caching and `[http].user_agent`
    /// propagation.
    ///
    /// # Errors
    ///
    /// Returns [`PkgError`] on invalid query/limit or when every candidate
    /// provider fails.
    pub async fn pkg(&self, mut options: PkgCallOptions) -> Result<PkgResult, PkgError> {
        let started = Instant::now();
        let uncached_status = self.uncached_cache_status(options.cache_policy);
        let settings = &self.inner.settings;
        if options.query.timeout.is_zero() {
            options.query.timeout = settings.config.http.timeout;
        }
        let user_agent = effective_user_agent(&settings.config.http);
        let endpoints = settings
            .endpoints
            .pkg
            .clone()
            .unwrap_or_else(|| PkgEndpoints::from_config(&settings.config.pkg));
        let order = &settings.config.pkg.order;
        let ttl = Policy::new(
            settings.config.cache.ttl.pkg.fresh,
            settings.config.cache.ttl.pkg.stale,
        );
        let ctx = PkgRunContext {
            order,
            only: options.provider,
            user_agent: &user_agent,
            endpoints: &endpoints,
        };
        let mut result = if options.cache_policy != CachePolicy::Bypass
            && let Some(cache) = &self.inner.cache
        {
            let key = pkg_cache_key(&options.query, order, options.provider, &endpoints);
            cached_request(
                CacheSpec {
                    cache,
                    policy: options.cache_policy,
                    ttl,
                    stale_note: "served stale cache entry after package lookup failure",
                },
                key,
                PkgError::is_failed,
                || run_pkg_search(&options.query, &ctx),
            )
            .await?
        } else {
            let mut fresh = run_pkg_search(&options.query, &ctx).await?;
            CallTelemetry::apply_cache_outcome(&mut fresh.telemetry, uncached_status);
            fresh
        };
        CallTelemetry::set_duration(&mut result.telemetry, started.elapsed(), uncached_status);
        Ok(result)
    }

    /// Searches developer library documentation (`context7`, `docs-rs`,
    /// `deepwiki`, and paid Firecrawl `alexandria`) with `unixd-cache` caching
    /// and `[http].user_agent` propagation.
    ///
    /// # Errors
    ///
    /// Returns [`DocsError`] on invalid query/limit or when every candidate
    /// provider fails.
    pub async fn docs(&self, mut options: DocsCallOptions) -> Result<DocsResult, DocsError> {
        let started = Instant::now();
        let uncached_status = self.uncached_cache_status(options.cache_policy);
        let settings = &self.inner.settings;
        if options.query.timeout.is_zero() {
            options.query.timeout = settings.config.http.timeout;
        }
        let user_agent = effective_user_agent(&settings.config.http);
        let endpoints = settings
            .endpoints
            .docs
            .clone()
            .unwrap_or_else(|| DocsEndpoints::from_config(&settings.config.docs));
        let order = &settings.config.docs.order;
        let ttl = Policy::new(
            settings.config.cache.ttl.docs.fresh,
            settings.config.cache.ttl.docs.stale,
        );
        let run_fresh = || async {
            let mut credentials = DocsCredentials::resolve(&self.inner.secrets, options.paid).await;
            if let Some(explicit) = &settings.explicit_keys
                && options.paid == PaidMode::Allowed
                && explicit.firecrawl.is_some()
            {
                credentials.firecrawl_key.clone_from(&explicit.firecrawl);
            }
            let ctx = DocsRunContext {
                order,
                only: options.provider,
                paid: options.paid,
                user_agent: &user_agent,
                credentials: &credentials,
                endpoints: &endpoints,
            };
            run_docs_search(&options.query, &ctx).await
        };
        let mut result = if options.cache_policy != CachePolicy::Bypass
            && let Some(cache) = &self.inner.cache
        {
            let key = docs_cache_key(
                &options.query,
                order,
                options.paid,
                options.provider,
                &endpoints,
            );
            cached_request(
                CacheSpec {
                    cache,
                    policy: options.cache_policy,
                    ttl,
                    stale_note: "served stale cache entry after docs lookup failure",
                },
                key,
                DocsError::is_failed,
                run_fresh,
            )
            .await?
        } else {
            let mut fresh = run_fresh().await?;
            CallTelemetry::apply_cache_outcome(&mut fresh.telemetry, uncached_status);
            fresh
        };
        CallTelemetry::set_duration(&mut result.telemetry, started.elapsed(), uncached_status);
        Ok(result)
    }
}
