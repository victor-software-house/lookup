//! Typed TOML configuration for `lookup` (`LKP-010`).
//!
//! Configuration lives at `$XDG_CONFIG_HOME/lookup/config.toml` (or
//! `~/.config/lookup/config.toml` when unset), overridable via `LOOKUP_CONFIG`
//! or `--config PATH`. With no file, compiled defaults apply across providers,
//! disk and memory caches, TTLs, HTTP timeouts, daemon lifecycle, secrets,
//! bounded crawling, and embedded MCP settings.
//!
//! Every table uses `#[serde(deny_unknown_fields)]` so typos, unknown
//! providers, invalid durations, and conflicting options fail at load time.
//!
//! ## Example
//!
//! ```
//! use lookup_core::config::{PaidFetchProvider, parse_config};
//!
//! let config = parse_config("fetch.paid = ['perplexity', 'exa']\n")?;
//! assert_eq!(
//!     config.fetch.paid,
//!     vec![PaidFetchProvider::Perplexity, PaidFetchProvider::Exa]
//! );
//! # Ok::<(), lookup_core::config::ConfigError>(())
//! ```

mod limits;

use std::collections::HashSet;
use std::error::Error;
use std::hash::Hash;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::Duration;
use std::{env, fmt, fs, io};

use serde::Deserialize;
use unixd::os::duration::deserialize as deserialize_duration;

use self::limits::RawDecideConfig;
pub use self::limits::{
    CacheConfig, CacheTtls, CrawlConfig, DaemonConfig, DecideConfig, HttpConfig, McpConfig,
    MemoryCacheConfig, SecretsConfig, TtlWindow, default_decide_long_order,
    default_decide_short_order,
};
pub use crate::providers::{
    AnswerProvider, DecideProvider, PaidFetchProvider, ParseProviderError, ProviderSpec,
    SearchProvider, WalkError, WalkSuccess, env_key_present, walk_providers,
};

/// Exa `/search` mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ExaSearchMode {
    /// Low-cost, low-latency cached search (`$4 / 1k`).
    #[default]
    Lite,
    /// Full-compute hybrid search (`$7 / 1k`).
    Auto,
    /// Deep iterative search (`$12 / 1k`).
    Deep,
}

impl ExaSearchMode {
    /// Wire value sent to Exa `/search`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Lite => "lite",
            Self::Auto => "auto",
            Self::Deep => "deep",
        }
    }
}

impl fmt::Display for ExaSearchMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ExaSearchMode {
    type Err = ParseProviderError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "lite" => Ok(Self::Lite),
            "auto" => Ok(Self::Auto),
            "deep" => Ok(Self::Deep),
            other => Err(ParseProviderError {
                command: "exa.search",
                rejected: other.to_owned(),
                allowed: "lite, auto, deep",
            }),
        }
    }
}

/// Perplexity Search API `search_type`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PerplexitySearchMode {
    /// Low-latency, low-cost search (`$1 / 1k`).
    #[default]
    Fast,
    /// Standard web search (`$5 / 1k`).
    Web,
}

impl PerplexitySearchMode {
    /// Wire value sent to Perplexity `/search`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Fast => "fast",
            Self::Web => "web",
        }
    }
}

impl fmt::Display for PerplexitySearchMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Perplexity Agent API effort level (also accepted under the `preset` alias).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PerplexityEffort {
    /// Lowest latency and cost.
    #[default]
    Fast,
    /// Light synthesis.
    Low,
    /// Balanced synthesis.
    Medium,
    /// Deep synthesis.
    High,
}

impl PerplexityEffort {
    /// Wire value sent to Perplexity `POST /v1/agent`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Fast => "fast",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
        }
    }
}

impl fmt::Display for PerplexityEffort {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Mutually exclusive Perplexity Agent configuration: either an effort level
/// or a saved organization profile ID.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PerplexityTarget {
    /// Dynamic Perplexity effort level (`fast`, `low`, `medium`, `high`).
    Effort(PerplexityEffort),
    /// Saved organization profile identifier.
    Profile(String),
}

impl Default for PerplexityTarget {
    fn default() -> Self {
        Self::Effort(PerplexityEffort::default())
    }
}

/// Default paid fetch provider order tried after free steps.
#[must_use]
pub fn default_fetch_paid_order() -> Vec<PaidFetchProvider> {
    vec![PaidFetchProvider::Exa, PaidFetchProvider::Perplexity]
}

/// Default search provider order.
#[must_use]
pub fn default_search_order() -> Vec<SearchProvider> {
    vec![
        SearchProvider::Exa,
        SearchProvider::Perplexity,
        SearchProvider::DuckDuckGo,
    ]
}

/// Default answer provider order.
#[must_use]
pub fn default_answer_order() -> Vec<AnswerProvider> {
    vec![AnswerProvider::Perplexity, AnswerProvider::Exa]
}

/// Paid fetch provider configuration (`[fetch]`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FetchConfig {
    /// Ordered list of paid fetch providers tried after free steps.
    pub paid: Vec<PaidFetchProvider>,
}

impl Default for FetchConfig {
    fn default() -> Self {
        Self {
            paid: default_fetch_paid_order(),
        }
    }
}

/// Search provider configuration (`[search]`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchConfig {
    /// Ordered list of search providers.
    pub order: Vec<SearchProvider>,
}

impl Default for SearchConfig {
    fn default() -> Self {
        Self {
            order: default_search_order(),
        }
    }
}

/// Default maximum HTTP 429 retries for a Perplexity `lookup answer` call.
pub const DEFAULT_ANSWER_RETRY_429_MAX_RETRIES: usize = 2;

/// Default total HTTP 429 `Retry-After` wait budget for a Perplexity
/// `lookup answer` call (5 seconds).
pub const DEFAULT_ANSWER_RETRY_429_MAX_WAIT: Duration = Duration::from_secs(5);

/// Answer provider configuration (`[answer]`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AnswerConfig {
    /// Ordered list of answer providers.
    pub order: Vec<AnswerProvider>,
    /// Maximum HTTP 429 retries before failing over to the next provider
    /// (default `2`; `0` disables retries).
    pub retry_429_max_retries: usize,
    /// Total wait budget across HTTP 429 `Retry-After` delays before failing
    /// over to the next provider (default `5s`; `0s` disables retries).
    pub retry_429_max_wait: Duration,
}

impl Default for AnswerConfig {
    fn default() -> Self {
        Self {
            order: default_answer_order(),
            retry_429_max_retries: DEFAULT_ANSWER_RETRY_429_MAX_RETRIES,
            retry_429_max_wait: DEFAULT_ANSWER_RETRY_429_MAX_WAIT,
        }
    }
}

/// Exa-specific configuration (`[exa]`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ExaConfig {
    /// Default Exa `/search` mode (`lite`, `auto`, or `deep`).
    pub search: ExaSearchMode,
}

/// Parallel `/v1/search` mode (`turbo`, `fast`, `basic`, or `advanced`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ParallelSearchMode {
    /// Fastest response tier.
    Turbo,
    /// High-quality search within a 1-second latency budget.
    #[default]
    Fast,
    /// Low-latency search tuned for keyword queries.
    Basic,
    /// Highest quality retrieval and compression.
    Advanced,
}

impl ParallelSearchMode {
    /// Wire value sent to Parallel `/v1/search`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Turbo => "turbo",
            Self::Fast => "fast",
            Self::Basic => "basic",
            Self::Advanced => "advanced",
        }
    }
}

impl fmt::Display for ParallelSearchMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ParallelSearchMode {
    type Err = ParseProviderError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "turbo" => Ok(Self::Turbo),
            "fast" => Ok(Self::Fast),
            "basic" => Ok(Self::Basic),
            "advanced" => Ok(Self::Advanced),
            other => Err(ParseProviderError {
                command: "parallel.search",
                rejected: other.to_owned(),
                allowed: "turbo, fast, basic, advanced",
            }),
        }
    }
}

/// Parallel-specific configuration (`[parallel]`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ParallelConfig {
    /// Default Parallel `/v1/search` mode (`turbo`, `fast`, `basic`, or
    /// `advanced`).
    pub search: ParallelSearchMode,
    /// Optional `fetch_policy.max_age_seconds` freshness ceiling sent to
    /// Parallel Search and Extract (minimum `600` seconds when set).
    pub max_age_seconds: Option<u64>,
}

/// Perplexity-specific configuration (`[perplexity]`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PerplexityConfig {
    /// Agent API effort level or saved profile ID.
    pub target: PerplexityTarget,
    /// Search API `search_type` (`fast` or `web`).
    pub search: PerplexitySearchMode,
}

/// Validated `lookup` configuration.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Config {
    /// Fetch command settings.
    pub fetch: FetchConfig,
    /// Search command settings.
    pub search: SearchConfig,
    /// Answer command settings.
    pub answer: AnswerConfig,
    /// Decisions routing, model, and calibration settings.
    pub decide: DecideConfig,
    /// Exa provider settings.
    pub exa: ExaConfig,
    /// Parallel provider settings.
    pub parallel: ParallelConfig,
    /// Perplexity provider settings.
    pub perplexity: PerplexityConfig,
    /// HTTP transport and fallback timing limits.
    pub http: HttpConfig,
    /// Disk, memory, and TTL cache settings.
    pub cache: CacheConfig,
    /// Bounded crawl defaults.
    pub crawl: CrawlConfig,
    /// Background daemon lifecycle and framing limits.
    pub daemon: DaemonConfig,
    /// Secret broker and `unixd-secrets` lifetime limits.
    pub secrets: SecretsConfig,
    /// Embedded MCP server settings.
    pub mcp: McpConfig,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RawConfig {
    fetch: RawFetchConfig,
    search: RawSearchConfig,
    answer: RawAnswerConfig,
    decide: RawDecideConfig,
    exa: ExaConfig,
    parallel: ParallelConfig,
    perplexity: RawPerplexityConfig,
    http: HttpConfig,
    cache: CacheConfig,
    crawl: CrawlConfig,
    daemon: DaemonConfig,
    secrets: SecretsConfig,
    mcp: McpConfig,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawFetchConfig {
    paid: Option<Vec<String>>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSearchConfig {
    order: Option<Vec<String>>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawAnswerConfig {
    order: Option<Vec<String>>,
    retry_429_max_retries: Option<usize>,
    #[serde(default, deserialize_with = "deserialize_opt_duration")]
    retry_429_max_wait: Option<Duration>,
}

fn deserialize_opt_duration<'de, D>(deserializer: D) -> Result<Option<Duration>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    struct ParsedDuration(#[serde(deserialize_with = "deserialize_duration")] Duration);

    Ok(Option::<ParsedDuration>::deserialize(deserializer)?.map(|wrapped| wrapped.0))
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPerplexityConfig {
    effort: Option<PerplexityEffort>,
    preset: Option<PerplexityEffort>,
    profile: Option<String>,
    search: Option<PerplexitySearchMode>,
}

/// Why loading or validating a configuration file failed.
#[derive(Debug)]
pub enum ConfigError {
    /// Reading the configuration file from disk failed.
    Io {
        /// Path that failed to read.
        path: PathBuf,
        /// Underlying OS error.
        source: io::Error,
    },
    /// Parsing TOML or validating typed fields failed.
    Parse(String),
    /// A configuration field carried an invalid or conflicting value.
    Invalid {
        /// Dotted configuration key name (for example `fetch.paid`).
        key: &'static str,
        /// Human-readable reason.
        message: String,
    },
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { path, source } => {
                write!(f, "failed to read config {}: {source}", path.display())
            }
            Self::Parse(message) => write!(f, "invalid config: {message}"),
            Self::Invalid { key, message } => write!(f, "invalid config key `{key}`: {message}"),
        }
    }
}

impl Error for ConfigError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Io { path: _, source } => Some(source),
            Self::Parse(_) | Self::Invalid { key: _, message: _ } => None,
        }
    }
}

/// Resolves the default configuration file path: `LOOKUP_CONFIG` if set and
/// non-empty, otherwise `$XDG_CONFIG_HOME/lookup/config.toml` or
/// `~/.config/lookup/config.toml`.
#[must_use]
pub fn default_config_path() -> Option<PathBuf> {
    if let Some(override_path) = env::var_os("LOOKUP_CONFIG")
        && !override_path.is_empty()
    {
        return Some(PathBuf::from(override_path));
    }
    if let Some(xdg) = env::var_os("XDG_CONFIG_HOME")
        && !xdg.is_empty()
    {
        return Some(PathBuf::from(xdg).join("lookup").join("config.toml"));
    }
    env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(|home| PathBuf::from(home).join(".config/lookup/config.toml"))
}

/// Loads `lookup` configuration from `explicit_path` (if given), or from
/// [`default_config_path`]. Missing default files yield [`Config::default`]; a
/// missing explicit `--config` or `LOOKUP_CONFIG` file is an error.
///
/// # Errors
///
/// Returns [`ConfigError`] if reading, parsing, or validating fails.
pub fn load_config(explicit_path: Option<&Path>) -> Result<Config, ConfigError> {
    if let Some(path) = explicit_path {
        return load_config_file(path);
    }
    if let Some(env_path) = env::var_os("LOOKUP_CONFIG").filter(|val| !val.is_empty()) {
        return load_config_file(Path::new(&env_path));
    }
    let Some(path) = default_config_path() else {
        return Ok(Config::default());
    };
    match fs::read_to_string(&path) {
        Ok(text) => parse_config(&text),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(Config::default()),
        Err(source) => Err(ConfigError::Io { path, source }),
    }
}

/// Reads and parses a TOML configuration file at `path`.
///
/// # Errors
///
/// Returns [`ConfigError`] on I/O, TOML syntax, or validation failure.
pub fn load_config_file(path: &Path) -> Result<Config, ConfigError> {
    let text = fs::read_to_string(path).map_err(|source| ConfigError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    parse_config(&text)
}

/// Parses and validates TOML configuration text.
///
/// # Errors
///
/// Returns [`ConfigError`] on unknown keys, malformed TOML, unknown or
/// wrong-command providers, duplicate provider entries, or conflicting options.
pub fn parse_config(toml_text: &str) -> Result<Config, ConfigError> {
    if toml_text.trim().is_empty() {
        return Ok(Config::default());
    }
    let raw: RawConfig =
        toml::from_str(toml_text).map_err(|err| ConfigError::Parse(err.to_string()))?;

    validate_limits(&raw)?;
    let fetch_paid = match raw.fetch.paid {
        Some(list) => {
            parse_provider_list::<PaidFetchProvider>("fetch.paid", &list, EmptyPolicy::Allow)?
        }
        None => default_fetch_paid_order(),
    };
    let search_order = match raw.search.order {
        Some(list) => {
            parse_provider_list::<SearchProvider>("search.order", &list, EmptyPolicy::Reject)?
        }
        None => default_search_order(),
    };
    let answer_order = match raw.answer.order {
        Some(list) => {
            parse_provider_list::<AnswerProvider>("answer.order", &list, EmptyPolicy::Reject)?
        }
        None => default_answer_order(),
    };
    let decide = raw.decide.resolve()?;

    let perplexity_search = raw.perplexity.search.unwrap_or_default();
    let target = resolve_perplexity_target(raw.perplexity)?;

    Ok(Config {
        fetch: FetchConfig { paid: fetch_paid },
        search: SearchConfig {
            order: search_order,
        },
        answer: AnswerConfig {
            order: answer_order,
            retry_429_max_retries: raw
                .answer
                .retry_429_max_retries
                .unwrap_or(DEFAULT_ANSWER_RETRY_429_MAX_RETRIES),
            retry_429_max_wait: raw
                .answer
                .retry_429_max_wait
                .unwrap_or(DEFAULT_ANSWER_RETRY_429_MAX_WAIT),
        },
        decide,
        exa: raw.exa,
        parallel: raw.parallel,
        perplexity: PerplexityConfig {
            target,
            search: perplexity_search,
        },
        http: raw.http,
        cache: raw.cache,
        crawl: raw.crawl,
        daemon: raw.daemon,
        secrets: raw.secrets,
        mcp: raw.mcp,
    })
}

fn resolve_perplexity_target(raw: RawPerplexityConfig) -> Result<PerplexityTarget, ConfigError> {
    if raw.effort.is_some() && raw.preset.is_some() {
        return Err(ConfigError::Invalid {
            key: "perplexity.effort",
            message: "set either `perplexity.effort` or `perplexity.preset`, not both".to_owned(),
        });
    }
    let effort = raw.effort.or(raw.preset);
    match (effort, raw.profile) {
        (Some(_), Some(_)) => Err(ConfigError::Invalid {
            key: "perplexity.profile",
            message:
                "cannot set both `perplexity.profile` and `perplexity.effort`/`perplexity.preset`"
                    .to_owned(),
        }),
        (None, Some(profile)) => {
            let trimmed = profile.trim();
            if trimmed.is_empty() {
                return Err(ConfigError::Invalid {
                    key: "perplexity.profile",
                    message: "profile ID must not be empty".to_owned(),
                });
            }
            Ok(PerplexityTarget::Profile(trimmed.to_owned()))
        }
        (Some(level), None) => Ok(PerplexityTarget::Effort(level)),
        (None, None) => Ok(PerplexityTarget::default()),
    }
}

fn validate_limits(raw: &RawConfig) -> Result<(), ConfigError> {
    if let Some(max_age) = raw.parallel.max_age_seconds
        && max_age < 600
    {
        return Err(ConfigError::Invalid {
            key: "parallel.max_age_seconds",
            message: "must be at least 600 seconds".to_owned(),
        });
    }
    if raw.http.timeout.is_zero() {
        return Err(ConfigError::Invalid {
            key: "http.timeout",
            message: "timeout must be greater than zero".to_owned(),
        });
    }
    if raw.http.max_body_bytes == 0 {
        return Err(ConfigError::Invalid {
            key: "http.max_body_bytes",
            message: "max_body_bytes must be greater than zero".to_owned(),
        });
    }
    if raw.crawl.max_pages == 0 || raw.crawl.concurrency == 0 {
        return Err(ConfigError::Invalid {
            key: "crawl",
            message: "`crawl.max_pages` and `crawl.concurrency` must be at least 1".to_owned(),
        });
    }
    if raw.daemon.max_concurrent_rpc == 0 || raw.daemon.max_frame_bytes == 0 {
        return Err(ConfigError::Invalid {
            key: "daemon",
            message: "`daemon.max_concurrent_rpc` and `daemon.max_frame_bytes` must be at least 1"
                .to_owned(),
        });
    }
    if let Some(cmd) = &raw.secrets.command
        && cmd.first().is_none_or(|arg| arg.trim().is_empty())
    {
        return Err(ConfigError::Invalid {
            key: "secrets.command",
            message: "secret command must contain a non-empty program name".to_owned(),
        });
    }
    if raw.mcp.default_read_chars == 0 || raw.mcp.default_read_chars > raw.mcp.max_read_chars {
        return Err(ConfigError::Invalid {
            key: "mcp.default_read_chars",
            message: "must be between 1 and `mcp.max_read_chars`".to_owned(),
        });
    }
    if raw.mcp.max_session_pages == 0 || raw.mcp.max_session_bytes == 0 {
        return Err(ConfigError::Invalid {
            key: "mcp",
            message: "`mcp.max_session_pages` and `mcp.max_session_bytes` must be at least 1"
                .to_owned(),
        });
    }
    for tool in &raw.mcp.tools {
        if !matches!(
            tool.as_str(),
            "fetch" | "search" | "synthesize" | "answer" | "decide" | "map" | "crawl"
        ) {
            return Err(ConfigError::Invalid {
                key: "mcp.tools",
                message: format!(
                    "unknown MCP tool `{tool}`; expected fetch, search, synthesize, answer, decide, map, or crawl"
                ),
            });
        }
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum EmptyPolicy {
    Allow,
    Reject,
}

pub(super) fn parse_provider_list<P>(
    key: &'static str,
    raw: &[String],
    empty: EmptyPolicy,
) -> Result<Vec<P>, ConfigError>
where
    P: FromStr<Err = ParseProviderError> + Copy + Eq + Hash,
{
    if empty == EmptyPolicy::Reject && raw.is_empty() {
        return Err(ConfigError::Invalid {
            key,
            message: "provider list must not be empty".to_owned(),
        });
    }
    let mut seen = HashSet::with_capacity(raw.len());
    let mut parsed = Vec::with_capacity(raw.len());
    for entry in raw {
        let provider = entry.parse::<P>().map_err(|err| ConfigError::Invalid {
            key,
            message: err.to_string(),
        })?;
        if !seen.insert(provider) {
            return Err(ConfigError::Invalid {
                key,
                message: format!("duplicate provider `{entry}`"),
            });
        }
        parsed.push(provider);
    }
    Ok(parsed)
}
