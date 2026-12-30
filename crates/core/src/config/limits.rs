//! Resource, cache, HTTP, crawl, daemon, secret, and MCP configuration tables
//! loaded from `config.toml` (`LKP-010`).

use std::{fmt, time::Duration};

use bok::{Defaults, With};
use serde::{
    Deserialize,
    de::{Deserializer, Error as DeError, MapAccess, Visitor},
};
use unixd::{
    cache::Limits as DiskCacheLimits,
    os::duration::deserialize as deserialize_duration,
    protocol::{Lifecycle as DaemonLifecycle, Limits as DaemonLimits},
    secrets::SecretLimits,
};

use super::{ConfigError, EmptyPolicy, parse_provider_list};
use crate::{decisions::DecisionCalibration, providers::DecideProvider};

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
#[derive(Clone, Debug, PartialEq, With)]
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
    /// Parallel Grounded Decisions mode/model name (default `fast`).
    pub parallel_model: String,
    /// Allow sending `TypeSafe-Danger-Zone-Long-Context: true` when `TypeSafe`
    /// serves a long-context or `400 max_tokens_exceeded` retry (default
    /// `true`).
    pub allow_typesafe_long_context: bool,
    /// Calibration thresholds for marking borderline answers `unsettled`.
    pub calibration: DecisionCalibration,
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
            parallel_model: "fast".to_owned(),
            allow_typesafe_long_context: true,
            calibration: DecisionCalibration::default(),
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
    pub parallel_model: Option<String>,
    pub allow_typesafe_long_context: Option<bool>,
    pub noul_unsettled_low: Option<f64>,
    pub noul_unsettled_high: Option<f64>,
    pub min_confidence: Option<f64>,
    pub exa_dilution_limit: Option<u64>,
}

impl RawDecideConfig {
    pub(super) fn resolve(self) -> Result<DecideConfig, ConfigError> {
        let defaults = DecideConfig::default();
        let short_order = match self.short_order {
            Some(list) => parse_provider_list::<DecideProvider>(
                "decide.short_order",
                &list,
                EmptyPolicy::Reject,
            )?,
            None => defaults.short_order,
        };
        let long_order = match self.long_order {
            Some(list) => parse_provider_list::<DecideProvider>(
                "decide.long_order",
                &list,
                EmptyPolicy::Reject,
            )?,
            None => defaults.long_order,
        };
        let long_context_bytes = self
            .long_context_bytes
            .unwrap_or(defaults.long_context_bytes);
        (long_context_bytes > 0)
            .then_some(())
            .ok_or_else(|| ConfigError::Invalid {
                key: "decide.long_context_bytes",
                message: "must be at least 1 byte".to_owned(),
            })?;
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
        let parallel_model = non_empty_model(
            "decide.parallel_model",
            self.parallel_model,
            defaults.parallel_model,
        )?;
        let noul_unsettled_low = self
            .noul_unsettled_low
            .unwrap_or(defaults.calibration.noul_unsettled_low);
        let noul_unsettled_high = self
            .noul_unsettled_high
            .unwrap_or(defaults.calibration.noul_unsettled_high);
        let valid_band = noul_unsettled_low.is_finite()
            && noul_unsettled_high.is_finite()
            && (0.0..=1.0).contains(&noul_unsettled_low)
            && (0.0..=1.0).contains(&noul_unsettled_high)
            && noul_unsettled_low < noul_unsettled_high;
        valid_band
            .then_some(())
            .ok_or_else(|| ConfigError::Invalid {
                key: "decide.noul_unsettled_low",
                message: "must satisfy 0.0 <= noul_unsettled_low < noul_unsettled_high <= 1.0"
                    .to_owned(),
            })?;
        let min_confidence = self
            .min_confidence
            .unwrap_or(defaults.calibration.min_confidence);
        (min_confidence.is_finite() && (0.0..=1.0).contains(&min_confidence))
            .then_some(())
            .ok_or_else(|| ConfigError::Invalid {
                key: "decide.min_confidence",
                message: "must be a finite number between 0.0 and 1.0".to_owned(),
            })?;
        let exa_dilution_limit = self
            .exa_dilution_limit
            .unwrap_or(defaults.exa_dilution_limit);
        (exa_dilution_limit > 0)
            .then_some(())
            .ok_or_else(|| ConfigError::Invalid {
                key: "decide.exa_dilution_limit",
                message: "must be at least 1".to_owned(),
            })?;
        Ok(DecideConfig {
            short_order,
            long_order,
            long_context_bytes,
            typesafe_model,
            perplexity_short_model,
            perplexity_long_model,
            parallel_model,
            allow_typesafe_long_context: self
                .allow_typesafe_long_context
                .unwrap_or(defaults.allow_typesafe_long_context),
            calibration: DecisionCalibration {
                noul_unsettled_low,
                noul_unsettled_high,
                min_confidence,
            },
            exa_dilution_limit,
        })
    }
}

fn non_empty_model(
    key: &'static str,
    raw: Option<String>,
    default: String,
) -> Result<String, ConfigError> {
    let Some(candidate) = raw else {
        return Ok(default);
    };
    let trimmed = candidate.trim();
    if trimmed.is_empty() {
        return Err(ConfigError::Invalid {
            key,
            message: "model name must not be empty".to_owned(),
        });
    }
    Ok(trimmed.to_owned())
}

/// HTTP transport, fast-fallback timeout, and host-cache bounds (`[http]`).
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Defaults, With)]
#[bok(file = "src/assets/defaults.toml", section = "http")]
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

/// Freshness and stale-if-error window for one command (`[cache.ttl.*]`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, With)]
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
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, With)]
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
    /// `lookup code` TTL (default `1h` fresh, `24h` stale).
    pub code: TtlWindow,
    /// `lookup pkg` TTL (default `1h` fresh, `24h` stale).
    pub pkg: TtlWindow,
    /// `lookup docs` TTL (default `6h` fresh, `72h` stale).
    pub docs: TtlWindow,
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
            code: TtlWindow {
                fresh: Duration::from_hours(1),
                stale: Duration::from_hours(24),
            },
            pkg: TtlWindow {
                fresh: Duration::from_hours(1),
                stale: Duration::from_hours(24),
            },
            docs: TtlWindow {
                fresh: Duration::from_hours(6),
                stale: Duration::from_hours(72),
            },
        }
    }
}

/// Bounded in-memory hot cache inside `lookup daemon` (`[cache.memory]`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Defaults, With)]
#[bok(file = "src/assets/defaults.toml", section = "cache.memory")]
#[serde(default, deny_unknown_fields)]
pub struct MemoryCacheConfig {
    /// Maximum cached bytes in RAM (`0` disables; default 64 MiB).
    pub max_bytes: u64,
    /// Maximum cached entries in RAM (`0` disables; default 1,000).
    pub max_entries: u64,
}

/// Disk, in-memory, and TTL cache settings (`[cache]`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, With)]
#[serde(default, deny_unknown_fields)]
pub struct CacheConfig {
    /// Bounded on-disk `unixd-cache` limits (`[cache.disk]`).
    pub disk: DiskCacheLimits,
    /// Bounded in-memory daemon hot-tier limits (`[cache.memory]`).
    #[bok(nested)]
    pub memory: MemoryCacheConfig,
    /// Per-command freshness and stale horizons (`[cache.ttl]`).
    #[bok(nested)]
    pub ttl: CacheTtls,
}

/// Safety bounds for `lookup crawl` and `lookup fetch --subpages` (`[crawl]`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Defaults, With)]
#[bok(file = "src/assets/defaults.toml", section = "crawl")]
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

#[derive(Deserialize)]
struct ParsedDuration(#[serde(deserialize_with = "deserialize_duration")] Duration);

/// Daemon lifecycle and RPC resource limits (`[daemon]`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, With)]
pub struct DaemonConfig {
    /// `unixd` idle exit, drain deadline, and allocator reclaim settings.
    pub lifecycle: DaemonLifecycle,
    /// `unixd` RPC concurrency, frame size, and I/O timeout limits.
    pub limits: DaemonLimits,
}

impl Default for DaemonConfig {
    fn default() -> Self {
        Self {
            lifecycle: DaemonLifecycle {
                reclaim_on_pressure: false,
                ..DaemonLifecycle::default()
            },
            limits: DaemonLimits::default(),
        }
    }
}

impl DaemonConfig {
    /// Returns the configured `unixd::protocol::Lifecycle`.
    #[must_use]
    pub const fn lifecycle(&self) -> DaemonLifecycle {
        self.lifecycle
    }

    /// Returns the configured `unixd::protocol::Limits`.
    #[must_use]
    pub const fn limits(&self) -> DaemonLimits {
        self.limits
    }

    /// Sets `lifecycle.idle_timeout`.
    #[must_use]
    pub const fn with_idle_timeout(mut self, timeout: Duration) -> Self {
        self.lifecycle.idle_timeout = timeout;
        self
    }

    /// Sets `lifecycle.drain_timeout`.
    #[must_use]
    pub const fn with_drain_timeout(mut self, timeout: Duration) -> Self {
        self.lifecycle.drain_timeout = timeout;
        self
    }
}

impl<'de> Deserialize<'de> for DaemonConfig {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct DaemonVisitor;

        impl<'de> Visitor<'de> for DaemonVisitor {
            type Value = DaemonConfig;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a [daemon] configuration table")
            }

            fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                const FIELDS: &[&str] = &[
                    "idle_timeout",
                    "drain_timeout",
                    "reclaim_on_idle",
                    "max_concurrent_rpc",
                    "max_frame_bytes",
                    "handshake_timeout",
                    "read_timeout",
                    "write_timeout",
                ];
                let mut cfg = DaemonConfig::default();
                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "idle_timeout" => {
                            cfg.lifecycle.idle_timeout = map.next_value::<ParsedDuration>()?.0;
                        }
                        "drain_timeout" => {
                            cfg.lifecycle.drain_timeout = map.next_value::<ParsedDuration>()?.0;
                        }
                        "reclaim_on_idle" => {
                            cfg.lifecycle.reclaim_on_idle = map.next_value()?;
                        }
                        "max_concurrent_rpc" => {
                            cfg.limits.max_concurrent_rpc = map.next_value()?;
                        }
                        "max_frame_bytes" => {
                            cfg.limits.max_frame_bytes = map.next_value()?;
                        }
                        "handshake_timeout" => {
                            cfg.limits.handshake_timeout = map.next_value::<ParsedDuration>()?.0;
                        }
                        "read_timeout" => {
                            cfg.limits.read_timeout = map.next_value::<ParsedDuration>()?.0;
                        }
                        "write_timeout" => {
                            cfg.limits.write_timeout = map.next_value::<ParsedDuration>()?.0;
                        }
                        other => return Err(DeError::unknown_field(other, FIELDS)),
                    }
                }
                Ok(cfg)
            }
        }

        deserializer.deserialize_map(DaemonVisitor)
    }
}

/// Secret broker and in-memory `unixd-secrets` lifetime configuration
/// (`[secrets]`).
#[derive(Clone, Debug, PartialEq, Eq, With)]
pub struct SecretsConfig {
    /// In-memory `unixd-secrets` idle, max-age, and sweep lifetime bounds.
    pub limits: SecretLimits,
    /// Optional command argv invoked to fetch missing provider keys (for
    /// example `["secret-helper", "get"]`).
    pub command: Option<Vec<String>>,
    /// Timeout for one secret command invocation (default `5s`).
    pub command_timeout: Duration,
}

impl Default for SecretsConfig {
    fn default() -> Self {
        Self {
            limits: SecretLimits::default(),
            command: None,
            command_timeout: Duration::from_secs(5),
        }
    }
}

impl SecretsConfig {
    /// Returns the configured `unixd::secrets::SecretLimits`.
    #[must_use]
    pub const fn limits(&self) -> SecretLimits {
        self.limits
    }

    /// Sets `limits.sweep_every`.
    #[must_use]
    pub const fn with_sweep_every(mut self, sweep_every: Duration) -> Self {
        self.limits.sweep_every = sweep_every;
        self
    }
}

impl<'de> Deserialize<'de> for SecretsConfig {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct SecretsVisitor;

        impl<'de> Visitor<'de> for SecretsVisitor {
            type Value = SecretsConfig;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a [secrets] configuration table")
            }

            fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                const FIELDS: &[&str] = &[
                    "idle",
                    "max_age",
                    "sweep_every",
                    "command",
                    "command_timeout",
                ];
                let mut cfg = SecretsConfig::default();
                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "idle" => cfg.limits.idle = map.next_value::<ParsedDuration>()?.0,
                        "max_age" => cfg.limits.max_age = map.next_value::<ParsedDuration>()?.0,
                        "sweep_every" => {
                            cfg.limits.sweep_every = map.next_value::<ParsedDuration>()?.0;
                        }
                        "command" => cfg.command = map.next_value()?,
                        "command_timeout" => {
                            cfg.command_timeout = map.next_value::<ParsedDuration>()?.0;
                        }
                        other => return Err(DeError::unknown_field(other, FIELDS)),
                    }
                }
                Ok(cfg)
            }
        }

        deserializer.deserialize_map(SecretsVisitor)
    }
}

/// Embedded `lookup mcp` server configuration (`[mcp]`).
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Defaults, With)]
#[bok(file = "src/assets/defaults.toml", section = "mcp")]
#[serde(default, deny_unknown_fields)]
pub struct McpConfig {
    /// Enabled MCP tools (`fetch`, `search`, `synthesize`, `answer`, `decide`,
    /// `map`, `crawl`).
    #[bok(iter)]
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
