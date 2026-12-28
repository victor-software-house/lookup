//! Per-call cache status and real upstream cost/latency telemetry.

use std::time::Duration;

use serde::{Deserialize, Serialize};

/// Cache resolution status recorded for one lookup call.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum CacheStatus {
    /// Served fresh from the disk or daemon in-memory cache without contacting
    /// upstream.
    Hit,
    /// Served stale from cache after a transient upstream failure.
    Stale,
    /// Revalidated against upstream via conditional HTTP `304 Not Modified`.
    Revalidated,
    /// Fetched live from upstream after a cache miss or `--refresh`.
    #[default]
    Miss,
    /// Cache disabled or explicitly bypassed (`--no-cache`).
    Bypass,
}

impl CacheStatus {
    /// Lowercase wire string representing this cache status.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Hit => "hit",
            Self::Stale => "stale",
            Self::Revalidated => "revalidated",
            Self::Miss => "miss",
            Self::Bypass => "bypass",
        }
    }
}

/// Per-call execution telemetry reported alongside lookup results.
///
/// Only records real upstream USD cost returned by providers (such as Exa
/// `costDollars.total` or Perplexity `usage.cost.total_cost`); never
/// fabricates estimated prices.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct CallTelemetry {
    /// Cache resolution status for this call.
    pub cache_status: CacheStatus,
    /// Wall-clock duration of this call in milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    /// Upstream spend in USD billed for this call (`0.0` on cache hits of a
    /// previously paid call; `None` on free steps or providers that report no
    /// cost).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
    /// Upstream spend in USD avoided because this call was served from cache
    /// or revalidated via `304 Not Modified`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avoided_cost_usd: Option<f64>,
}

impl CallTelemetry {
    /// Builds initial telemetry from an optional provider-reported USD cost on
    /// a live call.
    #[must_use]
    pub fn from_upstream_cost(cost_usd: Option<f64>) -> Option<Self> {
        cost_usd
            .filter(|value| value.is_finite() && *value >= 0.0)
            .map(|cost| Self {
                cache_status: CacheStatus::Miss,
                duration_ms: None,
                cost_usd: Some(cost),
                avoided_cost_usd: None,
            })
    }

    /// Applies `status` idempotently onto `slot`.
    ///
    /// When a previously paid entry is served from cache or revalidated, moves
    /// its recorded `cost_usd` into `avoided_cost_usd` and sets `cost_usd` to
    /// `Some(0.0)`.
    pub fn apply_cache_outcome(slot: &mut Option<Self>, status: CacheStatus) {
        let entry = slot.get_or_insert_with(|| Self {
            cache_status: status,
            duration_ms: None,
            cost_usd: None,
            avoided_cost_usd: None,
        });
        entry.cache_status = status;
        match status {
            CacheStatus::Hit | CacheStatus::Stale | CacheStatus::Revalidated => {
                if let Some(cost) = entry.cost_usd
                    && cost > 0.0
                {
                    entry.avoided_cost_usd = Some(cost);
                    entry.cost_usd = Some(0.0);
                }
            }
            CacheStatus::Miss | CacheStatus::Bypass => {
                entry.avoided_cost_usd = None;
            }
        }
    }

    /// Records the measured elapsed duration in milliseconds on `slot`.
    pub fn set_duration(slot: &mut Option<Self>, elapsed: Duration, default_status: CacheStatus) {
        let ms = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX);
        let entry = slot.get_or_insert_with(|| Self {
            cache_status: default_status,
            duration_ms: None,
            cost_usd: None,
            avoided_cost_usd: None,
        });
        entry.duration_ms = Some(ms);
    }
}
