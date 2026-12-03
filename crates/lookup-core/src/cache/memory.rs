//! Bounded byte- and entry-weighted in-memory hot cache for `lookup daemon`
//! built on `quick_cache` (`[cache.memory]`).

use std::fmt;
use std::time::{Duration, Instant};

use quick_cache::sync::{Cache as QuickCache, DefaultLifecycle};
use quick_cache::{DefaultHashBuilder, OptionsBuilder, Weighter};

use crate::config::MemoryCacheConfig;
use crate::fetch::FetchResult;

#[derive(Clone, Debug)]
struct MemoryEntry {
    result: FetchResult,
    expires_at: Instant,
    weight_bytes: u64,
}

#[derive(Clone, Copy, Debug)]
struct EntryWeighter {
    min_weight: u64,
}

impl Weighter<String, MemoryEntry> for EntryWeighter {
    fn weight(&self, _key: &String, val: &MemoryEntry) -> u64 {
        val.weight_bytes.max(self.min_weight)
    }
}

/// Bounded in-memory hot tier serving fresh [`FetchResult`] hits directly from
/// RAM inside `lookup daemon`.
pub struct MemoryHotCache {
    max_bytes: u64,
    cache: Option<QuickCache<String, MemoryEntry, EntryWeighter>>,
}

impl fmt::Debug for MemoryHotCache {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MemoryHotCache")
            .field("max_bytes", &self.max_bytes)
            .field("enabled", &self.cache.is_some())
            .finish()
    }
}

impl MemoryHotCache {
    /// Builds a bounded hot cache from [`MemoryCacheConfig`]. Setting either
    /// `max_bytes` or `max_entries` to zero disables the in-memory tier.
    #[must_use]
    pub fn new(config: MemoryCacheConfig) -> Self {
        if config.max_bytes == 0 || config.max_entries == 0 {
            return Self {
                max_bytes: 0,
                cache: None,
            };
        }
        let min_weight = (config.max_bytes / config.max_entries).max(1);
        let estimated_items = usize::try_from(config.max_entries).unwrap_or(usize::MAX);
        let cache = OptionsBuilder::new()
            .shards(1)
            .estimated_items_capacity(estimated_items.min(16_384))
            .weight_capacity(config.max_bytes)
            .build()
            .ok()
            .map(|opts| {
                QuickCache::with_options(
                    opts,
                    EntryWeighter { min_weight },
                    DefaultHashBuilder::default(),
                    DefaultLifecycle::default(),
                )
            });
        Self {
            max_bytes: config.max_bytes,
            cache,
        }
    }

    /// Returns a fresh cached [`FetchResult`] when present and unexpired.
    #[must_use]
    pub fn get_fresh(&self, key: &str) -> Option<FetchResult> {
        let cache = self.cache.as_ref()?;
        let entry = cache.get(key)?;
        if Instant::now() < entry.expires_at {
            return Some(entry.result);
        }
        cache.remove(key);
        None
    }

    /// Stores `result` in RAM for `fresh_ttl` unless its size exceeds
    /// `max_bytes` or `fresh_ttl` is zero.
    pub fn insert(&self, key: String, result: FetchResult, fresh_ttl: Duration) {
        let Some(cache) = &self.cache else {
            return;
        };
        if fresh_ttl.is_zero() {
            return;
        }
        let bytes = estimate_bytes(&key, &result);
        if bytes > self.max_bytes {
            return;
        }
        let entry = MemoryEntry {
            result,
            expires_at: Instant::now() + fresh_ttl,
            weight_bytes: bytes.max(1),
        };
        cache.insert(key, entry);
    }

    /// Returns the current number of entries held in RAM.
    #[must_use]
    pub fn len(&self) -> usize {
        self.cache.as_ref().map_or(0, QuickCache::len)
    }

    /// Returns `true` when no entries are cached in RAM.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

fn estimate_bytes(key: &str, result: &FetchResult) -> u64 {
    let notes_bytes: usize = result.notes.iter().map(String::len).sum();
    let validator_bytes = result.etag.as_ref().map_or(0, String::len)
        + result.last_modified.as_ref().map_or(0, String::len);
    let total = key.len()
        + result.url.len()
        + result.final_url.len()
        + result.content_type.len()
        + result.method.len()
        + result.body.len()
        + notes_bytes
        + validator_bytes;
    u64::try_from(total).unwrap_or(u64::MAX)
}
