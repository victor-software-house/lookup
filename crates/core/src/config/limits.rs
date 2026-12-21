//! Resource, cache, HTTP, crawl, daemon, secret, and MCP configuration tables
//! loaded from `config.toml` (`LKP-010`).

use std::time::Duration;

use serde::Deserialize;
use unixd::cache::Limits as DiskCacheLimits;
use unixd::os::duration::deserialize as deserialize_duration;
use unixd::protocol::{Lifecycle as DaemonLifecycle, Limits as DaemonLimits};
use unixd::secrets::SecretLimits;

use crate::providers::DecideProvider;

/// Default decision-provider order for states at or under
/// [`DecideConfig::long_context_bytes`] (96 KiB).
#[must_use]
pub fn default_decide_short_order() -> Vec<DecideProvider> {
    vec![DecideProvider::Typesafe, DecideProvider::Perplexity]
}

/// Default decision-provider order for states exceeding
/// [`DecideConfig::long_context_bytes`] (96 KiB).
#[must_use]
pub fn default_decide_long_order() -> Vec<DecideProvider> {
    vec![DecideProvider::Perplexity, DecideProvider::Typesafe]
}

/// Decision routing, model, and calibration settings (`[decide]`).
#[derive(Clone, Debug, PartialEq)]
pub struct DecideConfig {
    /// Ordered providers tried for states `<= long_context_bytes`.
    pub short_order: Vec<DecideProvider>,
    /// Ordered providers tried for states `> long_context_bytes`.
    pub long_order: Vec<DecideProvider>,
    /// Byte threshold separating short-context and long-context routing
    /// (default `98_304` bytes / 96 KiB).
    pub long_context_bytes: usize,
    /// `TypeSafe` System One model name or alias (default `jev-latest`).
    pub typesafe_model: String,
    /// Perplexity Decisions model used on short states (default
    /// `pplx-decider-flash-latest`).
    pub perplexity_short_model: String,
    /// Perplexity Decisions model used on long states (default
    /// `pplx-decider-latest`).
    pub perplexity_long_model: String,
    /// Allow sending `TypeSafe-Danger-Zone-Long-Context: true` when `TypeSafe`
    /// serves a long-context or `400 max_tokens_exceeded` retry (default
    /// `true`).
    pub allow_typesafe_long_context: bool,
    /// Lower bound of the `noul` unsettled probability band (default `0.15`).
    pub noul_unsettled_low: f64,
    /// Upper bound of the `noul` unsettled probability band (default `0.85`).
    pub noul_unsettled_high: f64,
    /// Minimum confidence for settled `choice` and `score` answers (default
    /// `0.75`).
    pub min_confidence: f64,
    /// Exa search `limit` above which inline Decisions emits a dilution
    /// warning (default `5`).
    pub exa_dilution_limit: u64,
}

impl Default for DecideConfig {
    fn default() -> Self {
        Self {
            short_order: default_decide_short_order(),
            long_order: default_decide_long_order(),
            long_context_bytes: 98_304,
            typesafe_model: "jev-latest".to_owned(),
            perplexity_short_model: "pplx-decider-flash-latest".to_owned(),
            perplexity_long_model: "pplx-decider-latest".to_owned(),
            allow_typesafe_long_context: true,
            noul_unsettled_low: 0.15,
            noul_unsettled_high: 0.85,
            min_confidence: 0.75,
            exa_dilution_limit: 5,
        }
    }
}

/// Raw deserializable `[decide]` section validated into [`DecideConfig`].
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawDecideConfig {
    pub short_order: Option<Vec<String>>,
    pub long_order: Option<Vec<String>>,
    pub long_context_bytes: Option<usize>,
    pub typesafe_model: Option<String>,
    pub perplexity_short_model: Option<String>,
    pub perplexity_long_model: Option<String>,
    pub allow_typesafe_long_context: Option<bool>,
    pub noul_unsettled_low: Option<f64>,
    pub noul_unsettled_high: Option<f64>,
    pub min_confidence: Option<f64>,
    pub exa_dilution_limit: Option<u64>,
}

impl RawDecideConfig {
    pub(super) fn resolve(self) -> Result<DecideConfig, super::ConfigError> {
        let defaults = DecideConfig::default();
        let short_order = match self.short_order {
            Some(list) => super::parse_provider_list::<DecideProvider>(
                "decide.short_order",
                &list,
                super::EmptyPolicy::Reject,
            )?,
            None => defaults.short_order,
        };
        let long_order = match self.long_order {
            Some(list) => super::parse_provider_list::<DecideProvider>(
                "decide.long_order",
                &list,
                super::EmptyPolicy::Reject,
            )?,
            None => defaults.long_order,
        };
        let long_context_bytes = self
            .long_context_bytes
            .unwrap_or(defaults.long_context_bytes);
        if long_context_bytes == 0 {
            return Err(super::ConfigError::Invalid {
                key: "decide.long_context_bytes",
                message: "must be at least 1 byte".to_owned(),
            });
        }
        let typesafe_model = non_empty_model(
            "decide.typesafe_model",
            self.typesafe_model,
            defaults.typesafe_model,
        )?;
        let perplexity_short_model = non_empty_model(
            "decide.perplexity_short_model",
            self.perplexity_short_model,
            defaults.perplexity_short_model,
        )?;
        let perplexity_long_model = non_empty_model(
            "decide.perplexity_long_model",
            self.perplexity_long_model,
            defaults.perplexity_long_model,
        )?;
        let noul_unsettled_low = self
            .noul_unsettled_low
            .unwrap_or(defaults.noul_unsettled_low);
        let noul_unsettled_high = self
            .noul_unsettled_high
            .unwrap_or(defaults.noul_unsettled_high);
        if !noul_unsettled_low.is_finite()
            || !noul_unsettled_high.is_finite()
            || !(0.0..=1.0).contains(&noul_unsettled_low)
            || !(0.0..=1.0).contains(&noul_unsettled_high)
            || noul_unsettled_low >= noul_unsettled_high
        {
            return Err(super::ConfigError::Invalid {
                key: "decide.noul_unsettled_low",
                message: "must satisfy 0.0 <= noul_unsettled_low < noul_unsettled_high <= 1.0"
                    .to_owned(),
            });
        }
        let min_confidence = self.min_confidence.unwrap_or(defaults.min_confidence);
        if !min_confidence.is_finite() || !(0.0..=1.0).contains(&min_confidence) {
            return Err(super::ConfigError::Invalid {
                key: "decide.min_confidence",
                message: "must be a finite number between 0.0 and 1.0".to_owned(),
            });
        }
        let exa_dilution_limit = self
            .exa_dilution_limit
            .unwrap_or(defaults.exa_dilution_limit);
        if exa_dilution_limit == 0 {
            return Err(super::ConfigError::Invalid {
                key: "decide.exa_dilution_limit",
                message: "must be at least 1".to_owned(),
            });
        }
        Ok(DecideConfig {
            short_order,
            long_order,
            long_context_bytes,
            typesafe_model,
            perplexity_short_model,
            perplexity_long_model,
            allow_typesafe_long_context: self
                .allow_typesafe_long_context
                .unwrap_or(defaults.allow_typesafe_long_context),
            noul_unsettled_low,
            noul_unsettled_high,
            min_confidence,
            exa_dilution_limit,
        })
    }
}

fn non_empty_model(
    key: &'static str,
    raw: Option<String>,
    default: String,
) -> Result<String, super::ConfigError> {
    let Some(candidate) = raw else {
        return Ok(default);
    };
    let trimmed = candidate.trim();
    if trimmed.is_empty() {
        return Err(super::ConfigError::Invalid {
            key,
            message: "model name must not be empty".to_owned(),
        });
    }
    Ok(trimmed.to_owned())
}

/// HTTP transport, fast-fallback timeout, and host-cache bounds (`[http]`).
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct HttpConfig {
    /// TCP/TLS connect timeout (default `3s`).
    #[serde(deserialize_with = "deserialize_duration")]
    pub connect_timeout: Duration,
    /// Time-to-first-byte timeout before failing over (default `5s`).
    #[serde(deserialize_with = "deserialize_duration")]
    pub ttfb_timeout: Duration,
    /// Budget for racing alternate/`.md` probes (default `1500ms`).
    #[serde(deserialize_with = "deserialize_duration")]
    pub probe_timeout: Duration,
    /// Overall request deadline (default `20s`).
    #[serde(deserialize_with = "deserialize_duration")]
    pub timeout: Duration,
    /// Maximum body bytes read per HTTP response (default 50 MiB).
    pub max_body_bytes: usize,
    /// Maximum HTTP redirects followed on free requests (default 10).
    pub max_redirects: usize,
    /// Max HTTP 429 `Retry-After` sleep before failing over to paid (default
    /// `2s`).
    #[serde(deserialize_with = "deserialize_duration")]
    pub retry_429_max_wait: Duration,
    /// Per-host capability/negative cache TTL in the daemon (`0s` disables;
    /// default `15m`).
    #[serde(deserialize_with = "deserialize_duration")]
    pub host_cache_ttl: Duration,
    /// Allow requests to loopback, private, link-local, or metadata hosts
    /// (default `false`).
    pub allow_private_hosts: bool,
    /// Optional custom HTTP `User-Agent` string.
    pub user_agent: Option<String>,
}

impl Default for HttpConfig {
    fn default() -> Self {
        Self {
            connect_timeout: Duration::from_secs(3),
            ttfb_timeout: Duration::from_secs(5),
            probe_timeout: Duration::from_millis(1_500),
            timeout: Duration::from_secs(20),
            max_body_bytes: 50 * 1024 * 1024,
            max_redirects: 10,
            retry_429_max_wait: Duration::from_secs(2),
            host_cache_ttl: Duration::from_mins(15),
            allow_private_hosts: false,
            user_agent: None,
        }
    }
}

/// Freshness and stale-if-error window for one command (`[cache.ttl.*]`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TtlWindow {
    /// Fresh horizon served without contacting upstream.
    #[serde(deserialize_with = "deserialize_duration")]
    pub fresh: Duration,
    /// Stale-if-error horizon served on transient upstream failure.
    #[serde(deserialize_with = "deserialize_duration")]
    pub stale: Duration,
}

/// Per-command cache TTL windows (`[cache.ttl]`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CacheTtls {
    /// `lookup fetch` TTL (default `24h` fresh, `168h` stale).
    pub fetch: TtlWindow,
    /// `lookup search` TTL (default `1h` fresh, `24h` stale).
    pub search: TtlWindow,
    /// `lookup answer` TTL (default `24h` fresh, `168h` stale).
    pub answer: TtlWindow,
    /// `lookup decide` TTL (default `24h` fresh, `168h` stale).
    pub decide: TtlWindow,
}

impl Default for CacheTtls {
    fn default() -> Self {
        Self {
            fetch: TtlWindow {
                fresh: Duration::from_hours(24),
                stale: Duration::from_hours(168),
            },
            search: TtlWindow {
                fresh: Duration::from_hours(1),
                stale: Duration::from_hours(24),
            },
            answer: TtlWindow {
                fresh: Duration::from_hours(24),
                stale: Duration::from_hours(168),
            },
            decide: TtlWindow {
                fresh: Duration::from_hours(24),
                stale: Duration::from_hours(168),
            },
        }
    }
}

/// Bounded in-memory hot cache inside `lookup daemon` (`[cache.memory]`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MemoryCacheConfig {
    /// Maximum cached bytes in RAM (`0` disables; default 64 MiB).
    pub max_bytes: u64,
    /// Maximum cached entries in RAM (`0` disables; default 1,000).
    pub max_entries: u64,
}

impl Default for MemoryCacheConfig {
    fn default() -> Self {
        Self {
            max_bytes: 64 * 1024 * 1024,
            max_entries: 1_000,
        }
    }
}

/// Disk, in-memory, and TTL cache settings (`[cache]`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CacheConfig {
    /// Bounded on-disk `unixd-cache` limits (`[cache.disk]`).
    pub disk: DiskCacheLimits,
    /// Bounded in-memory daemon hot-tier limits (`[cache.memory]`).
    pub memory: MemoryCacheConfig,
    /// Per-command freshness and stale horizons (`[cache.ttl]`).
    pub ttl: CacheTtls,
}

/// Safety bounds for `lookup crawl` and `lookup fetch --subpages` (`[crawl]`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CrawlConfig {
    /// Maximum pages fetched per crawl (default 10).
    pub max_pages: usize,
    /// Maximum BFS link-discovery depth from seed URL (default 2).
    pub max_depth: usize,
    /// Maximum concurrent fetches during a crawl (default 8).
    pub concurrency: usize,
    /// Restrict discovery to child paths beneath the seed URL (default `true`).
    pub child_prefix_only: bool,
    /// Collapse query parameters when deduplicating discovered URLs (default
    /// `true`).
    pub ignore_query_params: bool,
}

impl Default for CrawlConfig {
    fn default() -> Self {
        Self {
            max_pages: 10,
            max_depth: 2,
            concurrency: 8,
            child_prefix_only: true,
            ignore_query_params: true,
        }
    }
}

/// Daemon lifecycle and RPC resource limits (`[daemon]`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DaemonConfig {
    /// Idle exit timeout (`0s` disables; default `10m`).
    #[serde(deserialize_with = "deserialize_duration")]
    pub idle_timeout: Duration,
    /// Shutdown drain deadline (default `5s`).
    #[serde(deserialize_with = "deserialize_duration")]
    pub drain_timeout: Duration,
    /// Ask allocator to reclaim pages when idle (default `true`).
    pub reclaim_on_idle: bool,
    /// Maximum concurrent RPC requests (default 64).
    pub max_concurrent_rpc: usize,
    /// Maximum wire frame size in bytes (default 16 MiB).
    pub max_frame_bytes: usize,
    /// Handshake timeout (default `5s`).
    #[serde(deserialize_with = "deserialize_duration")]
    pub handshake_timeout: Duration,
    /// RPC read timeout (default `10s`).
    #[serde(deserialize_with = "deserialize_duration")]
    pub read_timeout: Duration,
    /// RPC write timeout (default `10s`).
    #[serde(deserialize_with = "deserialize_duration")]
    pub write_timeout: Duration,
}

impl Default for DaemonConfig {
    fn default() -> Self {
        let lifecycle = DaemonLifecycle::default();
        let limits = DaemonLimits::default();
        Self {
            idle_timeout: lifecycle.idle_timeout,
            drain_timeout: lifecycle.drain_timeout,
            reclaim_on_idle: lifecycle.reclaim_on_idle,
            max_concurrent_rpc: limits.max_concurrent_rpc,
            max_frame_bytes: limits.max_frame_bytes,
            handshake_timeout: limits.handshake_timeout,
            read_timeout: limits.read_timeout,
            write_timeout: limits.write_timeout,
        }
    }
}

impl DaemonConfig {
    /// Converts to `unixd::protocol::Lifecycle`.
    #[must_use]
    pub const fn lifecycle(&self) -> DaemonLifecycle {
        DaemonLifecycle {
            idle_timeout: self.idle_timeout,
            drain_timeout: self.drain_timeout,
            reclaim_on_idle: self.reclaim_on_idle,
            reclaim_on_pressure: false,
        }
    }

    /// Converts to `unixd::protocol::Limits`.
    #[must_use]
    pub fn limits(&self) -> DaemonLimits {
        DaemonLimits {
            max_frame_bytes: self.max_frame_bytes,
            handshake_timeout: self.handshake_timeout,
            read_timeout: self.read_timeout,
            write_timeout: self.write_timeout,
            max_concurrent_rpc: self.max_concurrent_rpc,
            ..DaemonLimits::default()
        }
    }
}

/// Secret broker and in-memory `unixd-secrets` lifetime configuration
/// (`[secrets]`).
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SecretsConfig {
    /// Drop an unread in-memory secret after this idle duration (default
    /// `10m`).
    #[serde(deserialize_with = "deserialize_duration")]
    pub idle: Duration,
    /// Hard maximum age for an in-memory secret (default `2h`).
    #[serde(deserialize_with = "deserialize_duration")]
    pub max_age: Duration,
    /// Background sweeper interval (`0s` disables; default `1m`).
    #[serde(deserialize_with = "deserialize_duration")]
    pub sweep_every: Duration,
    /// Optional command argv invoked to fetch missing provider keys (for
    /// example `["secret-helper", "get"]`).
    pub command: Option<Vec<String>>,
    /// Timeout for one secret command invocation (default `5s`).
    #[serde(deserialize_with = "deserialize_duration")]
    pub command_timeout: Duration,
}

impl Default for SecretsConfig {
    fn default() -> Self {
        let limits = SecretLimits::default();
        Self {
            idle: limits.idle,
            max_age: limits.max_age,
            sweep_every: limits.sweep_every,
            command: None,
            command_timeout: Duration::from_secs(5),
        }
    }
}

impl SecretsConfig {
    /// Converts to `unixd::secrets::SecretLimits`.
    #[must_use]
    pub const fn limits(&self) -> SecretLimits {
        SecretLimits {
            idle: self.idle,
            max_age: self.max_age,
            sweep_every: self.sweep_every,
        }
    }
}

/// Embedded `lookup mcp` server configuration (`[mcp]`).
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct McpConfig {
    /// Enabled MCP tools (`fetch`, `search`, `synthesize`, `answer`, `decide`,
    /// `map`, `crawl`).
    pub tools: Vec<String>,
    /// Default character budget returned by one MCP `fetch` call (default
    /// 20,000).
    pub default_read_chars: usize,
    /// Maximum character budget accepted by one MCP `fetch` call (default
    /// 40,000).
    pub max_read_chars: usize,
    /// Maximum pages retained in one MCP session LRU store (default 64).
    pub max_session_pages: usize,
    /// Maximum total bytes retained in one MCP session LRU store (default 32
    /// MiB).
    pub max_session_bytes: usize,
    /// Retain bounded secret-free JSON call artifacts as
    /// `lookup://artifacts/{id}` MCP resources (default `true`).
    pub retain_artifacts: bool,
    /// Maximum call artifacts retained in one MCP session LRU store (default
    /// 64).
    pub max_session_artifacts: usize,
    /// Maximum total bytes retained in one MCP session artifact store (default
    /// 16 MiB).
    pub max_session_artifact_bytes: usize,
}

impl Default for McpConfig {
    fn default() -> Self {
        Self {
            tools: vec![
                "fetch".to_owned(),
                "search".to_owned(),
                "synthesize".to_owned(),
                "answer".to_owned(),
                "decide".to_owned(),
                "map".to_owned(),
                "crawl".to_owned(),
            ],
            default_read_chars: 20_000,
            max_read_chars: 40_000,
            max_session_pages: 64,
            max_session_bytes: 32 * 1024 * 1024,
            retain_artifacts: true,
            max_session_artifacts: 64,
            max_session_artifact_bytes: 16 * 1024 * 1024,
        }
    }
}
