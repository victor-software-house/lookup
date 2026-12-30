//! Firecrawl v2 search, keyless fallback, and batch polling configuration
//! (`[firecrawl]`).

use std::{str::FromStr, time::Duration};

use bok::{EnumStr, With};
use serde::Deserialize;
use unixd::os::duration::deserialize as deserialize_duration;

use super::ConfigError;
use crate::providers::ParseProviderError;

/// Default interval between Firecrawl `/batch/scrape` and `/extract` status
/// polls.
pub const DEFAULT_FIRECRAWL_BATCH_POLL_INTERVAL: Duration = Duration::from_secs(1);

/// Default overall wall-clock budget for Firecrawl `/batch/scrape` and
/// `/extract` polling.
pub const DEFAULT_FIRECRAWL_BATCH_TIMEOUT: Duration = Duration::from_secs(45);

/// Firecrawl `/search` lane (`instant` or `ultra`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, EnumStr)]
#[bok(
    rename_all = "lowercase",
    copy,
    trim,
    case_insensitive,
    no_from_str,
    deserialize
)]
pub enum FirecrawlSearchLane {
    /// Standard low-latency lane (`2 credits / 10 results`).
    #[default]
    Instant,
    /// Enriched lane that queries structured paid sources (up to 20 credits).
    Ultra,
}

impl FromStr for FirecrawlSearchLane {
    type Err = ParseProviderError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse_str(s).ok_or_else(|| ParseProviderError {
            command: "firecrawl.lane",
            rejected: s.trim().to_ascii_lowercase(),
            allowed: "instant, ultra",
        })
    }
}

/// Firecrawl-specific configuration (`[firecrawl]`).
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, With)]
#[serde(default, deny_unknown_fields)]
pub struct FirecrawlConfig {
    /// Default Firecrawl `/search` lane (`instant` or `ultra`).
    pub lane: FirecrawlSearchLane,
    /// Allow keyless Firecrawl fallback only when `FIRECRAWL_API_KEY` is not
    /// configured (default `true`). Never used when a key is present.
    pub keyless_fallback: bool,
    /// Interval between `/batch/scrape/{id}` or `/extract/{id}` status polls.
    #[serde(deserialize_with = "deserialize_duration")]
    pub batch_poll_interval: Duration,
    /// Maximum total time spent polling a `/batch/scrape` or `/extract` job.
    #[serde(deserialize_with = "deserialize_duration")]
    pub batch_timeout: Duration,
}

impl Default for FirecrawlConfig {
    fn default() -> Self {
        Self {
            lane: FirecrawlSearchLane::default(),
            keyless_fallback: true,
            batch_poll_interval: DEFAULT_FIRECRAWL_BATCH_POLL_INTERVAL,
            batch_timeout: DEFAULT_FIRECRAWL_BATCH_TIMEOUT,
        }
    }
}

impl FirecrawlConfig {
    pub(super) fn validate(&self) -> Result<(), ConfigError> {
        (!self.batch_poll_interval.is_zero())
            .then_some(())
            .ok_or_else(|| ConfigError::Invalid {
                key: "firecrawl.batch_poll_interval",
                message: "must be greater than zero".to_owned(),
            })?;
        (!self.batch_timeout.is_zero())
            .then_some(())
            .ok_or_else(|| ConfigError::Invalid {
                key: "firecrawl.batch_timeout",
                message: "must be greater than zero".to_owned(),
            })?;
        (self.batch_poll_interval <= self.batch_timeout)
            .then_some(())
            .ok_or_else(|| ConfigError::Invalid {
                key: "firecrawl.batch_poll_interval",
                message: "must not exceed `firecrawl.batch_timeout`".to_owned(),
            })
    }
}
