//! Site discovery (`map`) and bounded BFS crawl (`crawl` /
//! `crawl_with_progress`) methods on [`LookupClient`].

use std::time::Instant;

use tokio::sync::mpsc;

use super::{LookupClient, uncached_cache_status};
use crate::cache::{CacheStatus, CallTelemetry};
use crate::client::{CrawlCallOptions, MapCallOptions};
use crate::fetch::crawl::{
    CrawlError, CrawlOptions, CrawlProgress, CrawlResult, crawl_site_with_progress,
};
use crate::fetch::map::{MapError, MapOptions, MapResult, map_urls_lazy};
use crate::paid_fetch::LazyPaidKeys;
use crate::ssrf::HostPolicy;

impl LookupClient {
    /// Discovers candidate URLs on a seed host using free sources (`llms.txt`,
    /// `sitemap.xml`, 1-hop HTML links) with optional Firecrawl `/v2/map` paid
    /// fallback.
    ///
    /// # Errors
    ///
    /// Returns [`MapError`] on invalid or SSRF-blocked seed URLs.
    pub async fn map(&self, raw_url: &str, options: MapCallOptions) -> Result<MapResult, MapError> {
        let started = Instant::now();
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
        let mut result = map_urls_lazy(
            &self.inner.free_client,
            raw_url,
            &map_opts,
            key_source,
            &self.inner.paid_endpoints,
        )
        .await?;
        CallTelemetry::set_duration(
            &mut result.telemetry,
            started.elapsed(),
            CacheStatus::Bypass,
        );
        Ok(result)
    }

    /// Executes a strictly bounded BFS crawl starting from `raw_url` honoring
    /// `[crawl]` safety bounds and SSRF host policy.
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
        self.crawl_with_progress(raw_url, options, None).await
    }

    /// Executes a strictly bounded BFS crawl starting from `raw_url`,
    /// optionally sending [`CrawlProgress`] updates after each completed wave.
    ///
    /// # Errors
    ///
    /// Returns [`CrawlError`] when the seed URL is invalid/blocked or zero
    /// pages could be fetched.
    pub async fn crawl_with_progress(
        &self,
        raw_url: &str,
        options: CrawlCallOptions,
        progress: Option<&mpsc::UnboundedSender<CrawlProgress>>,
    ) -> Result<CrawlResult, CrawlError> {
        let started = Instant::now();
        let uncached_status =
            uncached_cache_status(options.cache_policy, self.inner.cache.is_some());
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
        let mut result = crawl_site_with_progress(self, raw_url, &crawl_opts, progress).await?;
        CallTelemetry::set_duration(&mut result.telemetry, started.elapsed(), uncached_status);
        Ok(result)
    }
}
