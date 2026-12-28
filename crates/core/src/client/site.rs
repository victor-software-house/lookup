//! Site discovery (`map`) and bounded BFS crawl (`crawl` /
//! `crawl_with_progress`) methods on [`LookupClient`].

use std::time::Instant;

use tokio::sync::mpsc;

use super::LookupClient;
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
        let http = &self.inner.settings.config.http;
        let mut map_opts = MapOptions::default()
            .maybe_search(options.search)
            .with_include_paths(options.include_paths)
            .with_exclude_paths(options.exclude_paths)
            .with_limit(options.limit)
            .with_timeout(options.timeout.unwrap_or(http.timeout))
            .with_ttfb_timeout(http.ttfb_timeout)
            .with_max_body_bytes(http.max_body_bytes)
            .with_host_policy(HostPolicy::from_http(http))
            .with_paid(options.paid);
        map_opts.include_subdomains = options.include_subdomains;
        map_opts.ignore_query_params = options.ignore_query_params;
        let key_source = self.inner.settings.explicit_keys.as_ref().map_or_else(
            || LazyPaidKeys::Broker(&self.inner.secrets),
            LazyPaidKeys::Explicit,
        );
        let mut result = map_urls_lazy(
            &self.inner.free_client,
            raw_url,
            &map_opts,
            key_source,
            &self.inner.settings.endpoints.paid,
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
        progress: Option<&mpsc::Sender<CrawlProgress>>,
    ) -> Result<CrawlResult, CrawlError> {
        let started = Instant::now();
        let uncached_status = self.uncached_cache_status(options.cache_policy);
        let defaults = self.inner.settings.config.crawl;
        let mut bounds = defaults
            .with_max_pages(options.max_pages.unwrap_or(defaults.max_pages))
            .with_max_depth(options.max_depth.unwrap_or(defaults.max_depth))
            .with_concurrency(options.concurrency.unwrap_or(defaults.concurrency));
        bounds.child_prefix_only = options
            .child_prefix_only
            .unwrap_or(defaults.child_prefix_only);
        bounds.ignore_query_params = options
            .ignore_query_params
            .unwrap_or(defaults.ignore_query_params);
        let mut crawl_opts = CrawlOptions::from_config(&bounds)
            .maybe_provider(options.provider)
            .maybe_timeout(options.timeout)
            .with_paid(options.paid)
            .with_cache_policy(options.cache_policy);
        crawl_opts.include_subdomains = options.include_subdomains;
        let mut result = crawl_site_with_progress(self, raw_url, &crawl_opts, progress).await?;
        CallTelemetry::set_duration(&mut result.telemetry, started.elapsed(), uncached_status);
        Ok(result)
    }
}
