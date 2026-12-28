//! Typed System-1 Decisions domain, calibrated `unsettled` detection,
//! context-aware routing (`<= 96 KiB` `TypeSafe` -> Perplexity flash; `> 96
//! KiB` Perplexity standard -> `TypeSafe` long-context), and `unixd-cache`
//! support (`LKP-017`).

mod parallel;
mod parser;
mod providers;
mod serde_impl;

use std::collections::BTreeMap;
use std::fmt;
use std::time::Duration;

use bok::With;
use serde::{Deserialize, Serialize};
use thiserror::Error as ThisError;
use unixd::cache::{Cache, Error as CacheError, Key, Policy};

pub use self::parser::{
    is_valid_decision_name, parse_decision_spec, parse_decision_specs,
    parse_decision_specs_with_prefix, parse_questions_json, validate_question,
};
pub use self::providers::run_decide;
use crate::cache::{
    CACHE_SCHEMA_VERSION, CachePolicy, CacheSpec, CacheStatus, CacheableResult, CallTelemetry,
    PaidMode, cached_request,
};
use crate::config::{DecideConfig, DecideProvider};
use crate::paid_fetch::PaidKeys;
use crate::providers::provider_cache_part;

/// Freshness horizon for `lookup decide` responses (1 day).
pub const DECIDE_FRESH: Duration = Duration::from_hours(24);

/// Stale-if-error horizon for `lookup decide` responses (7 days).
pub const DECIDE_STALE: Duration = Duration::from_hours(7 * 24);

/// Optional yes/no criteria definitions for a [`DecisionQuestion::Noul`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NoulCriteria {
    /// What counts as a yes / true answer.
    #[serde(rename = "true", default, skip_serializing_if = "Option::is_none")]
    pub true_criteria: Option<String>,
    /// What counts as a no / false answer.
    #[serde(rename = "false", default, skip_serializing_if = "Option::is_none")]
    pub false_criteria: Option<String>,
}

/// Typed decision question evaluated against a document or search evidence.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum DecisionQuestion {
    /// Yes/no or true/false probability question.
    Noul {
        /// Prompt or statement to evaluate.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        instructions: Option<String>,
        /// Optional definitions of yes and no.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        criteria: Option<NoulCriteria>,
    },
    /// Discrete classification over named choices.
    Choice {
        /// Prompt describing how to pick a choice.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        instructions: Option<String>,
        /// Choice labels mapped to optional descriptions (`None` lets the
        /// choice name speak for itself).
        criteria: BTreeMap<String, Option<String>>,
    },
    /// Ordered 0-based rubric rating.
    Score {
        /// Prompt describing what to rate.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        instructions: Option<String>,
        /// Ordered rubric level descriptions starting at score `0`.
        criteria: Vec<String>,
    },
}

/// Calibration thresholds used to mark borderline decisions `unsettled`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DecisionCalibration {
    /// Lower bound of the `noul` unsettled probability band (default `0.15`).
    pub noul_unsettled_low: f64,
    /// Upper bound of the `noul` unsettled probability band (default `0.85`).
    pub noul_unsettled_high: f64,
    /// Minimum confidence for settled `choice` and `score` answers (default
    /// `0.75`).
    pub min_confidence: f64,
}

impl Default for DecisionCalibration {
    fn default() -> Self {
        Self {
            noul_unsettled_low: 0.15,
            noul_unsettled_high: 0.85,
            min_confidence: 0.75,
        }
    }
}

impl DecisionCalibration {
    /// Extracts calibration thresholds from `[decide]` configuration.
    #[must_use]
    pub const fn from_config(config: &DecideConfig) -> Self {
        config.calibration
    }

    /// Maps a `noul` probability into [`NoulVerdict`].
    #[must_use]
    pub fn noul_verdict(self, probability: f64) -> NoulVerdict {
        if !probability.is_finite() {
            return NoulVerdict::Unsettled;
        }
        if probability >= self.noul_unsettled_high {
            NoulVerdict::Yes
        } else if probability <= self.noul_unsettled_low {
            NoulVerdict::No
        } else {
            NoulVerdict::Unsettled
        }
    }

    /// Returns `true` when `confidence` meets or exceeds
    /// [`Self::min_confidence`].
    #[must_use]
    pub fn is_confident(self, confidence: f64) -> bool {
        confidence.is_finite() && confidence >= self.min_confidence
    }

    /// Deterministic cache-key encoding of these thresholds.
    #[must_use]
    pub fn cache_part(self) -> String {
        format!(
            "{:.4},{:.4},{:.4}",
            self.noul_unsettled_low, self.noul_unsettled_high, self.min_confidence
        )
    }
}

/// Discrete verdict derived from a `noul` probability and
/// [`DecisionCalibration`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(rename_all = "lowercase")]
pub enum NoulVerdict {
    /// Probability is at or above `noul_unsettled_high`.
    Yes,
    /// Probability is at or below `noul_unsettled_low`.
    No,
    /// Probability lies inside `(noul_unsettled_low, noul_unsettled_high)`.
    Unsettled,
}

impl fmt::Display for NoulVerdict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let label = match self {
            Self::Yes => "yes",
            Self::No => "no",
            Self::Unsettled => "unsettled",
        };
        f.write_str(label)
    }
}

/// Typed calibrated answer for one [`DecisionQuestion`].
#[derive(Clone, Debug, PartialEq, Serialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum DecisionAnswer {
    /// Calibrated yes/no probability answer.
    Noul {
        /// Probability of yes/true in `[0.0, 1.0]`.
        probability: f64,
        /// Calibrated discrete verdict (`yes`, `no`, or `unsettled`).
        verdict: NoulVerdict,
        /// `true` when `verdict == NoulVerdict::Unsettled`.
        unsettled: bool,
    },
    /// Calibrated discrete choice answer.
    Choice {
        /// Winning choice label.
        choice: String,
        /// Provider-reported confidence in `[0.0, 1.0]`.
        confidence: f64,
        /// `true` when `confidence < min_confidence`.
        unsettled: bool,
        /// Per-choice probability distribution keyed by choice label.
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        probabilities: BTreeMap<String, f64>,
    },
    /// Calibrated rubric score answer.
    Score {
        /// Probability-weighted expected score.
        score: f64,
        /// Provider-reported confidence in `[0.0, 1.0]`.
        confidence: f64,
        /// `true` when `confidence < min_confidence`.
        unsettled: bool,
        /// Score level index (`"0"`, `"1"`, ...) mapped to its rubric text.
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        legend: BTreeMap<String, String>,
        /// Per-level probability distribution keyed by level index.
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        probabilities: BTreeMap<String, f64>,
    },
    /// Provider refused or could not evaluate the question.
    Refusal {
        /// Optional refusal detail.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
        /// Always `true` for refusals.
        unsettled: bool,
    },
}

impl DecisionAnswer {
    /// Builds a calibrated `noul` answer.
    #[must_use]
    pub fn noul(probability: f64, calibration: DecisionCalibration) -> Self {
        let verdict = calibration.noul_verdict(probability);
        Self::Noul {
            probability,
            verdict,
            unsettled: verdict == NoulVerdict::Unsettled,
        }
    }

    /// Builds a calibrated `choice` answer.
    #[must_use]
    pub fn choice(
        choice: String,
        confidence: f64,
        probabilities: BTreeMap<String, f64>,
        calibration: DecisionCalibration,
    ) -> Self {
        Self::Choice {
            choice,
            confidence,
            unsettled: !calibration.is_confident(confidence),
            probabilities,
        }
    }

    /// Builds a calibrated `score` answer.
    #[must_use]
    pub fn score(
        score: f64,
        confidence: f64,
        legend: BTreeMap<String, String>,
        probabilities: BTreeMap<String, f64>,
        calibration: DecisionCalibration,
    ) -> Self {
        Self::Score {
            score,
            confidence,
            unsettled: !calibration.is_confident(confidence),
            legend,
            probabilities,
        }
    }

    /// Builds a refusal answer (always marked `unsettled: true`).
    #[must_use]
    pub const fn refusal(reason: Option<String>) -> Self {
        Self::Refusal {
            reason,
            unsettled: true,
        }
    }

    /// Returns whether this answer fell into the calibrated `unsettled` zone.
    #[must_use]
    pub const fn is_unsettled(&self) -> bool {
        match self {
            Self::Noul {
                probability: _,
                verdict: _,
                unsettled,
            }
            | Self::Choice {
                choice: _,
                confidence: _,
                unsettled,
                probabilities: _,
            }
            | Self::Score {
                score: _,
                confidence: _,
                unsettled,
                legend: _,
                probabilities: _,
            }
            | Self::Refusal {
                reason: _,
                unsettled,
            } => *unsettled,
        }
    }

    /// Formats a concise one-line human summary for CLI and MCP Markdown.
    #[must_use]
    pub fn summary(&self) -> String {
        let suffix = if self.is_unsettled() { " [unsettled]" } else { "" };
        match self {
            Self::Noul {
                probability,
                verdict,
                unsettled: _,
            } => format!("{verdict} (p={probability:.2}){suffix}"),
            Self::Choice {
                choice,
                confidence,
                unsettled: _,
                probabilities: _,
            } => format!("{choice} (confidence={confidence:.2}){suffix}"),
            Self::Score {
                score,
                confidence,
                unsettled: _,
                legend: _,
                probabilities: _,
            } => format!("{score:.2} (confidence={confidence:.2}){suffix}"),
            Self::Refusal {
                reason,
                unsettled: _,
            } => reason.as_deref().map_or_else(
                || "refusal [unsettled]".to_owned(),
                |msg| format!("refusal ({msg}) [unsettled]"),
            ),
        }
    }
}

/// Structured warning emitted alongside decision answers (for example
/// `long_context_danger_zone` or `exa_decision_dilution`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct DecisionWarning {
    /// Machine-readable warning code.
    pub code: String,
    /// Human-readable explanation.
    pub message: String,
}

/// Routing tier selected for a [`DecideQuery`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(rename_all = "lowercase")]
pub enum DecideRoute {
    /// Input fit within `long_context_bytes` (default `<= 96 KiB`).
    Short,
    /// Input exceeded `long_context_bytes` or hit `TypeSafe`'s default token
    /// cap.
    Long,
}

impl fmt::Display for DecideRoute {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Short => f.write_str("short"),
            Self::Long => f.write_str("long"),
        }
    }
}

/// Token usage reported by the decider provider.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct DecideUsage {
    /// Billable input tokens evaluated.
    pub input_tokens: u64,
    /// Output tokens generated.
    pub output_tokens: u64,
}

/// Base URLs for decider providers (production defaults or wiremock servers).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecideEndpoints {
    /// Base URL for `TypeSafe` (`https://api.typesafe.ai`).
    pub typesafe: String,
    /// Base URL for Perplexity (`https://api.perplexity.ai`).
    pub perplexity: String,
    /// Base URL for Parallel (`https://api.parallel.ai`).
    pub parallel: String,
}

impl Default for DecideEndpoints {
    fn default() -> Self {
        Self {
            typesafe: lookup_typesafe_api::BASE_URL.to_owned(),
            perplexity: lookup_perplexity_api::BASE_URL.to_owned(),
            parallel: lookup_parallel_api::BASE_URL.to_owned(),
        }
    }
}

/// Parameters for one batched `lookup decide` evaluation.
#[derive(Clone, Debug, PartialEq, Eq, With)]
pub struct DecideQuery {
    /// Document or state text evaluated by every question in one batched call.
    pub state: String,
    /// Named decision questions evaluated together in a single provider
    /// request.
    pub questions: BTreeMap<String, DecisionQuestion>,
    /// Optional explicit model override.
    pub model: Option<String>,
    /// Request timeout.
    pub timeout: Duration,
}

impl DecideQuery {
    /// Creates default decision query parameters for `state` and `questions`.
    #[must_use]
    pub fn new(state: impl Into<String>, questions: BTreeMap<String, DecisionQuestion>) -> Self {
        Self {
            state: state.into(),
            questions,
            model: None,
            timeout: Duration::from_secs(30),
        }
    }
}

/// Structured result of `lookup decide`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct DecideResult {
    /// Provider that answered (`typesafe` or `perplexity`).
    pub provider: String,
    /// Model name echoed by the provider.
    pub model: String,
    /// Routing tier used (`short` or `long`).
    pub route: DecideRoute,
    /// UTF-8 byte length of the evaluated `state`.
    pub state_bytes: usize,
    /// Calibrated answers keyed by question name.
    pub answers: BTreeMap<String, DecisionAnswer>,
    /// Token usage when reported by the provider.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<DecideUsage>,
    /// Structured warnings (for example `long_context_danger_zone`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<DecisionWarning>,
    /// Diagnostic notes (skipped providers, automatic failover notices).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
    /// Per-call cache, latency, and real upstream cost telemetry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub telemetry: Option<CallTelemetry>,
}

impl DecideResult {
    /// Appends a provider/route summary note, structured warnings, and
    /// diagnostic notes into `target` (used when composing `--decide` with
    /// `fetch` or `search`).
    pub fn append_notes_into(&self, target: &mut Vec<String>) {
        target.push(format!(
            "decided via {} ({}, {} route)",
            self.provider, self.model, self.route
        ));
        for warn in &self.warnings {
            target.push(format!("decide warning ({}): {}", warn.code, warn.message));
        }
        target.extend(self.notes.iter().cloned());
    }
}

impl CacheableResult for DecideResult {
    fn push_note(&mut self, note: String) {
        self.notes.push(note);
    }

    fn apply_cache_outcome(&mut self, status: CacheStatus) {
        CallTelemetry::apply_cache_outcome(&mut self.telemetry, status);
    }
}

/// Why `lookup decide` failed.
#[derive(Clone, Debug, PartialEq, Eq, ThisError)]
pub enum DecideError {
    /// Invalid state, question specification, or provider flag.
    #[error("{0}")]
    InvalidInput(String),
    /// Initializing the HTTP client failed.
    #[error("HTTP client init failed: {detail}")]
    HttpClientInit {
        /// Underlying HTTP client initialization error.
        detail: String,
    },
    /// An explicitly chosen provider requires paid access while `--no-paid` is
    /// set.
    #[error("provider `{provider}` requires paid access and `--no-paid` is set")]
    PaidDisabled {
        /// Provider name.
        provider: &'static str,
    },
    /// An explicitly chosen provider is missing its required API key.
    #[error("provider `{provider}` requires `{env_var}` to be set")]
    MissingApiKey {
        /// Provider name.
        provider: &'static str,
        /// Missing environment variable name.
        env_var: &'static str,
    },
    /// `TypeSafe` hit its default token limit while long-context opt-in is
    /// disabled.
    #[error(
        "typesafe: {detail} (set `decide.allow_typesafe_long_context = true` or use `--provider perplexity`)"
    )]
    LongContextDisabled {
        /// Provider token-limit detail.
        detail: String,
    },
    /// A specific decider provider returned an error.
    #[error("{provider}: {detail}")]
    ProviderFailed {
        /// Provider name (`typesafe` or `perplexity`).
        provider: &'static str,
        /// Provider failure detail.
        detail: String,
    },
    /// Every candidate decider provider was skipped or failed.
    #[error("{0}")]
    Failed(String),
}

impl DecideError {
    /// Returns `true` when this error reflects invalid caller input rather than
    /// a provider runtime failure.
    #[must_use]
    pub const fn is_invalid_input(&self) -> bool {
        match self {
            Self::InvalidInput(_) => true,
            Self::HttpClientInit { detail: _ }
            | Self::PaidDisabled { provider: _ }
            | Self::MissingApiKey {
                provider: _,
                env_var: _,
            }
            | Self::LongContextDisabled { detail: _ }
            | Self::ProviderFailed {
                provider: _,
                detail: _,
            }
            | Self::Failed(_) => false,
        }
    }

    /// Returns `true` when this error represents a runtime/provider failure
    /// eligible for stale-if-error fallback.
    #[must_use]
    pub const fn is_failed(&self) -> bool {
        !self.is_invalid_input()
    }
}

/// Builds the deterministic, secret-free `unixd-cache` key for a `decide`
/// request.
///
/// # Errors
///
/// Returns [`CacheError`] only if a duplicate part name were ever added.
pub fn decide_cache_key(
    request: &DecideQuery,
    config: &DecideConfig,
    only: Option<DecideProvider>,
    paid: PaidMode,
) -> Result<Key, CacheError> {
    let route = if request.state.len() > config.long_context_bytes {
        DecideRoute::Long
    } else {
        DecideRoute::Short
    };
    let order = match route {
        DecideRoute::Short => &config.short_order,
        DecideRoute::Long => &config.long_order,
    };
    let questions_json = serde_json::to_string(&request.questions).unwrap_or_default();
    let paid_part = match paid {
        PaidMode::Allowed => "default",
        PaidMode::Disabled => "free",
    };
    let calibration = DecisionCalibration::from_config(config);
    let model_part = request.model.as_deref().map_or_else(
        || {
            format!(
                "ts:{},ps:{},pl:{},pa:{}",
                config.typesafe_model,
                config.perplexity_short_model,
                config.perplexity_long_model,
                config.parallel_model
            )
        },
        |explicit| format!("explicit:{explicit}"),
    );
    Ok(Key::builder("decide")
        .part("schema", CACHE_SCHEMA_VERSION.to_string())?
        .part("state", request.state.as_str())?
        .part("questions", questions_json)?
        .part("route", route.to_string())?
        .part("provider", provider_cache_part(order, only))?
        .part("model", model_part)?
        .part(
            "allow_ts_long",
            if config.allow_typesafe_long_context { "1" } else { "0" },
        )?
        .part("calibration", calibration.cache_part())?
        .part("paid", paid_part)?
        .build())
}

/// Runs `lookup decide` with `unixd-cache` support using an explicit `ttl`.
///
/// # Errors
///
/// Returns [`DecideError`] on invalid input or when every provider fails with
/// no stale cache entry.
#[expect(
    clippy::too_many_arguments,
    reason = "explicit inputs keep keys, endpoints, cache, TTL, and config injectable for tests"
)]
pub async fn decide_cached_with_ttl(
    cache: &Cache,
    request: &DecideQuery,
    config: &DecideConfig,
    only: Option<DecideProvider>,
    paid: PaidMode,
    policy: CachePolicy,
    ttl: Policy,
    keys: &PaidKeys,
    endpoints: &DecideEndpoints,
) -> Result<DecideResult, DecideError> {
    if request.model.is_some() && only.is_none() {
        return Err(DecideError::InvalidInput(
            "`--model` requires an explicit `--provider` (`typesafe`, `perplexity`, or `parallel`)"
                .to_owned(),
        ));
    }
    cached_request(
        CacheSpec {
            cache,
            policy,
            ttl,
            stale_note: "served stale cache entry after decide failure",
        },
        decide_cache_key(request, config, only, paid),
        DecideError::is_failed,
        || run_decide(request, config, only, paid, keys, endpoints),
    )
    .await
}
