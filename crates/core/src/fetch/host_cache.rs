//! Bounded per-origin negative/capability cache (`quick_cache`) so repeated
//! fetches against the same origin skip doomed `.md` and `llms*.txt` probes for
//! `http.host_cache_ttl`.

use std::fmt;
use std::time::{Duration, Instant};

use quick_cache::sync::{Cache as QuickCache, DefaultLifecycle};
use quick_cache::{DefaultHashBuilder, OptionsBuilder, UnitWeighter};
use url::Url;

/// Maximum distinct origins tracked in the per-host capability cache.
const MAX_TRACKED_ORIGINS: usize = 1_024;

#[derive(Clone, Copy, Debug, Default)]
struct HostEntry {
    no_md_probe_until: Option<Instant>,
    no_llms_txt_until: Option<Instant>,
}

/// Bounded per-origin cache recording recent negative probe outcomes so
/// subsequent fetches to the same host skip futile `.md` and `llms*.txt`
/// requests.
pub struct HostCapabilityCache {
    ttl: Duration,
    entries: Option<QuickCache<String, HostEntry>>,
}

impl fmt::Debug for HostCapabilityCache {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HostCapabilityCache")
            .field("ttl", &self.ttl)
            .field("enabled", &self.entries.is_some())
            .finish()
    }
}

impl HostCapabilityCache {
    /// Creates a new per-origin cache whose entries expire after `ttl`.
    /// Passing `Duration::ZERO` disables caching completely.
    #[must_use]
    pub fn new(ttl: Duration) -> Self {
        if ttl.is_zero() {
            return Self { ttl, entries: None };
        }
        let entries = OptionsBuilder::new()
            .shards(1)
            .estimated_items_capacity(MAX_TRACKED_ORIGINS)
            .weight_capacity(u64::try_from(MAX_TRACKED_ORIGINS).unwrap_or(1_024))
            .build()
            .ok()
            .map(|opts| {
                QuickCache::with_options(
                    opts,
                    UnitWeighter,
                    DefaultHashBuilder::default(),
                    DefaultLifecycle::default(),
                )
            });
        Self { ttl, entries }
    }

    /// Returns `true` when `.md` probes recently failed on `url`'s origin.
    #[must_use]
    pub fn skip_md_probe(&self, url: &Url) -> bool {
        let Some(cache) = &self.entries else {
            return false;
        };
        let key = origin_key(url);
        cache
            .get(&key)
            .and_then(|entry| entry.no_md_probe_until)
            .is_some_and(|until| Instant::now() < until)
    }

    /// Records that `.md` probes did not yield usable Markdown on `url`'s
    /// origin for `ttl`.
    pub fn record_no_md_probe(&self, url: &Url) {
        let Some(cache) = &self.entries else {
            return;
        };
        let key = origin_key(url);
        let mut entry = cache.get(&key).unwrap_or_default();
        entry.no_md_probe_until = Some(Instant::now() + self.ttl);
        cache.insert(key, entry);
    }

    /// Returns `true` when `llms*.txt` probes recently failed on `url`'s
    /// origin.
    #[must_use]
    pub fn skip_llms_txt(&self, url: &Url) -> bool {
        let Some(cache) = &self.entries else {
            return false;
        };
        let key = origin_key(url);
        cache
            .get(&key)
            .and_then(|entry| entry.no_llms_txt_until)
            .is_some_and(|until| Instant::now() < until)
    }

    /// Records that `llms*.txt` discovery failed on `url`'s origin for `ttl`.
    pub fn record_no_llms_txt(&self, url: &Url) {
        let Some(cache) = &self.entries else {
            return;
        };
        let key = origin_key(url);
        let mut entry = cache.get(&key).unwrap_or_default();
        entry.no_llms_txt_until = Some(Instant::now() + self.ttl);
        cache.insert(key, entry);
    }
}

fn origin_key(url: &Url) -> String {
    url.origin().ascii_serialization()
}
