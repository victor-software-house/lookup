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

mod code;
mod dev_indexes;
mod firecrawl;
mod github;
mod limits;

use std::collections::HashSet;
use std::error::Error;
use std::hash::Hash;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::Duration;
use std::{env, fmt, fs, io};

use bok::{EnumStr, With};
use serde::Deserialize;
use unixd::os::duration::deserialize as deserialize_duration;

use self::code::RawCodeConfig;
pub use self::code::{
    CodeConfig, DEFAULT_CODE_LIMIT, DEFAULT_GITLAB_BASE_URL, DEFAULT_GREP_APP_MCP_URL,
    DEFAULT_SOURCEGRAPH_ENDPOINT, MAX_CODE_LIMIT, default_code_order,
};
pub use self::dev_indexes::{
    DEFAULT_CONTEXT7_URL, DEFAULT_CRATES_IO_URL, DEFAULT_DEEPWIKI_MCP_URL, DEFAULT_DEPS_DEV_URL,
    DEFAULT_DOCS_RS_URL, DEFAULT_INDEX_LIMIT, DEFAULT_NPM_REGISTRY_URL, DEFAULT_OSV_URL,
    DEFAULT_PKG_GO_DEV_URL, DocsConfig, MAX_INDEX_LIMIT, PkgConfig, default_docs_order,
    default_pkg_order,
};
use self::dev_indexes::{RawDocsConfig, RawPkgConfig};
pub use self::firecrawl::{
    DEFAULT_FIRECRAWL_BATCH_POLL_INTERVAL, DEFAULT_FIRECRAWL_BATCH_TIMEOUT, FirecrawlConfig,
    FirecrawlSearchLane,
};
pub use self::github::{GitHubConfig, default_api_base_for_host, normalize_github_host};
use self::limits::RawDecideConfig;
pub use self::limits::{
    CacheConfig, CacheTtls, CrawlConfig, DaemonConfig, DecideConfig, HttpConfig, McpConfig,
    MemoryCacheConfig, SecretsConfig, TtlWindow, default_decide_long_order,
    default_decide_short_order,
};
pub use crate::providers::{
    AnswerProvider, CodeProvider, DecideProvider, DocsProvider, PaidFetchProvider,
    ParseProviderError, PkgProvider, ProviderSpec, SearchProvider, WalkError, WalkSuccess,
    env_key_present, walk_providers,
};

/// Exa `/search` mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, EnumStr)]
#[bok(rename_all = "kebab-case", copy, trim, case_insensitive, no_from_str)]
#[serde(rename_all = "kebab-case")]
pub enum ExaSearchMode {
    /// Sub-second low-latency cached search.
    Instant,
    /// Fast hybrid search.
    Fast,
    /// Low-cost, low-latency cached search (`$4 / 1k`).
    #[default]
    Lite,
    /// Full-compute hybrid search (`$7 / 1k`).
    Auto,
    /// Lighter iterative deep search.
    DeepLite,
    /// Deep iterative search (`$12 / 1k`).
    Deep,
    /// Deep reasoning search with multi-hop synthesis.
    DeepReasoning,
}

impl ExaSearchMode {
    /// Returns `true` for Exa deep-search variants (`deep-lite`, `deep`,
    /// `deep-reasoning`) that accept `additionalQueries`.
    #[must_use]
    pub const fn is_deep(self) -> bool {
        matches!(self, Self::DeepLite | Self::Deep | Self::DeepReasoning)
    }

    /// Returns `true` when this mode supports Exa synthesis (`outputSchema`).
    #[must_use]
    pub const fn supports_synthesis(self) -> bool {
        matches!(
            self,
            Self::Auto | Self::DeepLite | Self::Deep | Self::DeepReasoning
        )
    }
}

impl FromStr for ExaSearchMode {
    type Err = ParseProviderError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse_str(s).ok_or_else(|| ParseProviderError {
            command: "exa.search",
            rejected: s.trim().to_ascii_lowercase(),
            allowed: "instant, fast, lite, auto, deep-lite, deep, deep-reasoning",
        })
    }
}

/// Perplexity Search API `search_type`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, EnumStr)]
#[bok(rename_all = "lowercase", copy, no_from_str)]
#[serde(rename_all = "lowercase")]
pub enum PerplexitySearchMode {
    /// Low-latency, low-cost search (`$1 / 1k`).
    #[default]
    Fast,
    /// Standard web search (`$5 / 1k`).
    Web,
}

/// Perplexity Agent API effort level (also accepted under the `preset` alias).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, EnumStr)]
#[bok(rename_all = "lowercase", copy, no_from_str)]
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
#[derive(Clone, Debug, PartialEq, Eq, With)]
pub struct FetchConfig {
    /// Ordered list of paid fetch providers tried after free steps.
    #[bok(iter)]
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
#[derive(Clone, Debug, PartialEq, Eq, With)]
pub struct SearchConfig {
    /// Ordered list of search providers.
    #[bok(iter)]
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
#[derive(Clone, Debug, PartialEq, Eq, With)]
pub struct AnswerConfig {
    /// Ordered list of answer providers.
    #[bok(iter)]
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
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, With)]
#[serde(default, deny_unknown_fields)]
pub struct ExaConfig {
    /// Default Exa `/search` mode (`lite`, `auto`, or `deep`).
    pub search: ExaSearchMode,
}

/// Parallel `/v1/search` mode (`turbo`, `fast`, `basic`, or `advanced`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, EnumStr)]
#[bok(rename_all = "lowercase", copy, trim, case_insensitive, no_from_str)]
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

impl FromStr for ParallelSearchMode {
    type Err = ParseProviderError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse_str(s).ok_or_else(|| ParseProviderError {
            command: "parallel.search",
            rejected: s.trim().to_ascii_lowercase(),
            allowed: "turbo, fast, basic, advanced",
        })
    }
}

/// Parallel-specific configuration (`[parallel]`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, With)]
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
#[derive(Clone, Debug, Default, PartialEq, Eq, With)]
pub struct PerplexityConfig {
    /// Agent API effort level or saved profile ID.
    pub target: PerplexityTarget,
    /// Search API `search_type` (`fast` or `web`).
    pub search: PerplexitySearchMode,
    /// Optional `max_age_seconds` freshness ceiling sent to Perplexity
    /// `/v1/context` (must be at least 1 second when set).
    pub max_age_seconds: Option<u64>,
}

/// Validated `lookup` configuration.
#[derive(Clone, Debug, Default, PartialEq, With)]
#[bok(nested)]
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
    /// Firecrawl v2 search, keyless fallback, and batch polling settings.
    pub firecrawl: FirecrawlConfig,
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
    /// GitHub host, Device Flow OAuth, and `gh` CLI fallback settings.
    pub github: GitHubConfig,
    /// Multi-engine public code search settings.
    pub code: CodeConfig,
    /// Package registry and security advisory index settings.
    pub pkg: PkgConfig,
    /// Library documentation index settings.
    pub docs: DocsConfig,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RawConfig {
    fetch: RawFetchConfig,
    search: RawSearchConfig,
    answer: RawAnswerConfig,
    decide: RawDecideConfig,
    exa: ExaConfig,
    firecrawl: FirecrawlConfig,
    parallel: ParallelConfig,
    perplexity: RawPerplexityConfig,
    http: HttpConfig,
    cache: CacheConfig,
    crawl: CrawlConfig,
    daemon: DaemonConfig,
    secrets: SecretsConfig,
    mcp: McpConfig,
    github: GitHubConfig,
    code: RawCodeConfig,
    pkg: RawPkgConfig,
    docs: RawDocsConfig,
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
    max_age_seconds: Option<u64>,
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

    let mut config = Config::default()
        .with_exa(|_| raw.exa)
        .with_firecrawl(|_| raw.firecrawl)
        .with_parallel(|_| raw.parallel)
        .with_http(|_| raw.http)
        .with_cache(|_| raw.cache)
        .with_crawl(|_| raw.crawl)
        .with_daemon(|_| raw.daemon)
        .with_secrets(|_| raw.secrets)
        .with_mcp(|_| raw.mcp)
        .with_github(|_| raw.github);

    validate_limits(&config)?;
    if let Some(list) = raw.fetch.paid {
        config.fetch.paid =
            parse_provider_list::<PaidFetchProvider>("fetch.paid", &list, EmptyPolicy::Allow)?;
    }
    if let Some(list) = raw.search.order {
        config.search.order =
            parse_provider_list::<SearchProvider>("search.order", &list, EmptyPolicy::Reject)?;
    }
    if let Some(list) = raw.answer.order {
        config.answer.order =
            parse_provider_list::<AnswerProvider>("answer.order", &list, EmptyPolicy::Reject)?;
    }
    if let Some(retries) = raw.answer.retry_429_max_retries {
        config.answer.retry_429_max_retries = retries;
    }
    if let Some(wait) = raw.answer.retry_429_max_wait {
        config.answer.retry_429_max_wait = wait;
    }
    config.decide = raw.decide.resolve()?;
    config.code = raw.code.resolve()?;
    config.pkg = raw.pkg.resolve()?;
    config.docs = raw.docs.resolve()?;
    let perplexity_search = raw.perplexity.search.unwrap_or_default();
    let perplexity_max_age_seconds = raw.perplexity.max_age_seconds;
    if perplexity_max_age_seconds == Some(0) {
        return Err(ConfigError::Invalid {
            key: "perplexity.max_age_seconds",
            message: "must be at least 1 second".to_owned(),
        });
    }
    let target = resolve_perplexity_target(raw.perplexity)?;
    config.perplexity = PerplexityConfig {
        target,
        search: perplexity_search,
        max_age_seconds: perplexity_max_age_seconds,
    };

    Ok(config)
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

fn validate_limits(config: &Config) -> Result<(), ConfigError> {
    if let Some(max_age) = config.parallel.max_age_seconds
        && max_age < 600
    {
        return Err(ConfigError::Invalid {
            key: "parallel.max_age_seconds",
            message: "must be at least 600 seconds".to_owned(),
        });
    }
    if config.http.timeout.is_zero() {
        return Err(ConfigError::Invalid {
            key: "http.timeout",
            message: "timeout must be greater than zero".to_owned(),
        });
    }
    if config.http.max_body_bytes == 0 {
        return Err(ConfigError::Invalid {
            key: "http.max_body_bytes",
            message: "max_body_bytes must be greater than zero".to_owned(),
        });
    }
    if config.crawl.max_pages == 0 || config.crawl.concurrency == 0 {
        return Err(ConfigError::Invalid {
            key: "crawl",
            message: "`crawl.max_pages` and `crawl.concurrency` must be at least 1".to_owned(),
        });
    }
    if config.daemon.limits.max_concurrent_rpc == 0 || config.daemon.limits.max_frame_bytes == 0 {
        return Err(ConfigError::Invalid {
            key: "daemon",
            message: "`daemon.max_concurrent_rpc` and `daemon.max_frame_bytes` must be at least 1"
                .to_owned(),
        });
    }
    if let Some(cmd) = &config.secrets.command
        && cmd.first().is_none_or(|arg| arg.trim().is_empty())
    {
        return Err(ConfigError::Invalid {
            key: "secrets.command",
            message: "secret command must contain a non-empty program name".to_owned(),
        });
    }
    if config.mcp.default_read_chars == 0
        || config.mcp.default_read_chars > config.mcp.max_read_chars
    {
        return Err(ConfigError::Invalid {
            key: "mcp.default_read_chars",
            message: "must be between 1 and `mcp.max_read_chars`".to_owned(),
        });
    }
    if config.mcp.max_session_pages == 0 || config.mcp.max_session_bytes == 0 {
        return Err(ConfigError::Invalid {
            key: "mcp",
            message: "`mcp.max_session_pages` and `mcp.max_session_bytes` must be at least 1"
                .to_owned(),
        });
    }
    config.github.validate()?;
    config.firecrawl.validate()?;
    for tool in &config.mcp.tools {
        if !matches!(
            tool.as_str(),
            "fetch"
                | "search"
                | "synthesize"
                | "answer"
                | "decide"
                | "map"
                | "crawl"
                | "code"
                | "pkg"
                | "docs"
        ) {
            return Err(ConfigError::Invalid {
                key: "mcp.tools",
                message: format!(
                    "unknown MCP tool `{tool}`; expected fetch, search, synthesize, answer, decide, map, crawl, code, pkg, or docs"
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
