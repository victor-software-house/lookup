//! Typed YAML configuration and ordered provider-walk logic (`LKP-009`).
//!
//! With no configuration file, `lookup` uses the compiled defaults:
//!
//! - `fetch.paid`: `[exa, perplexity]` (`firecrawl` is also supported)
//! - `search.order`: `[exa, perplexity, duckduckgo]`
//! - `answer.order`: `[perplexity, exa]`
//! - `exa.search`: `lite` (`lite`, `auto`, or `deep`)
//! - `perplexity.effort`: `fast` (`fast`, `low`, `medium`, `high`, or `profile:
//!   ID`)
//! - `perplexity.search`: `fast` (`fast` or `web`)
//!
//! Configuration files are parsed with `serde-saphyr` using strict
//! `deny_unknown_fields` deserialization so typos, unknown providers, and
//! providers listed under an unsupported command fail at load time.
//!
//! ## Example
//!
//! ```
//! use lookup_cli::config::{PaidFetchProvider, parse_config};
//!
//! let config = parse_config("{fetch: {paid: [perplexity, exa]}}")?;
//! assert_eq!(
//!     config.fetch.paid,
//!     vec![PaidFetchProvider::Perplexity, PaidFetchProvider::Exa]
//! );
//! # Ok::<(), lookup_cli::config::ConfigError>(())
//! ```

use std::collections::HashSet;
use std::future::Future;
use std::hash::Hash;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::{env, error, fmt, fs, io};

use serde::Deserialize;

/// Paid providers supported by `lookup fetch` after free steps 0 to 7.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PaidFetchProvider {
    /// Exa `/contents`.
    Exa,
    /// Perplexity Context API (`POST /v1/context`).
    Perplexity,
    /// Optional Firecrawl `/v2/scrape`.
    Firecrawl,
}

impl PaidFetchProvider {
    /// Canonical lowercase name used in config, `--provider`, and `method`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Exa => "exa",
            Self::Perplexity => "perplexity",
            Self::Firecrawl => "firecrawl",
        }
    }

    /// Environment variable carrying this provider's API key.
    #[must_use]
    pub const fn env_var(self) -> &'static str {
        match self {
            Self::Exa => "EXA_API_KEY",
            Self::Perplexity => "PERPLEXITY_API_KEY",
            Self::Firecrawl => "FIRECRAWL_API_KEY",
        }
    }
}

impl fmt::Display for PaidFetchProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for PaidFetchProvider {
    type Err = ParseProviderError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "exa" => Ok(Self::Exa),
            "perplexity" => Ok(Self::Perplexity),
            "firecrawl" => Ok(Self::Firecrawl),
            other => Err(ParseProviderError {
                command: "fetch",
                value: other.to_owned(),
                allowed: "exa, perplexity, firecrawl",
            }),
        }
    }
}

/// Providers supported by `lookup search`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SearchProvider {
    /// Exa `/search`.
    Exa,
    /// Perplexity `/search`.
    Perplexity,
    /// DuckDuckGo HTML fallback (free, no key).
    DuckDuckGo,
}

impl SearchProvider {
    /// Canonical lowercase name used in config, `--provider`, and `method`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Exa => "exa",
            Self::Perplexity => "perplexity",
            Self::DuckDuckGo => "duckduckgo",
        }
    }

    /// Environment variable carrying this provider's API key, or `None` for
    /// keyless providers.
    #[must_use]
    pub const fn env_var(self) -> Option<&'static str> {
        match self {
            Self::Exa => Some("EXA_API_KEY"),
            Self::Perplexity => Some("PERPLEXITY_API_KEY"),
            Self::DuckDuckGo => None,
        }
    }
}

impl fmt::Display for SearchProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for SearchProvider {
    type Err = ParseProviderError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "exa" => Ok(Self::Exa),
            "perplexity" => Ok(Self::Perplexity),
            "duckduckgo" => Ok(Self::DuckDuckGo),
            other => Err(ParseProviderError {
                command: "search",
                value: other.to_owned(),
                allowed: "exa, perplexity, duckduckgo",
            }),
        }
    }
}

/// Providers supported by `lookup answer`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AnswerProvider {
    /// Perplexity Agent API (`POST /v1/agent`).
    Perplexity,
    /// Exa `/answer`.
    Exa,
}

impl AnswerProvider {
    /// Canonical lowercase name used in config, `--provider`, and `method`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Perplexity => "perplexity",
            Self::Exa => "exa",
        }
    }

    /// Environment variable carrying this provider's API key.
    #[must_use]
    pub const fn env_var(self) -> &'static str {
        match self {
            Self::Perplexity => "PERPLEXITY_API_KEY",
            Self::Exa => "EXA_API_KEY",
        }
    }
}

impl fmt::Display for AnswerProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for AnswerProvider {
    type Err = ParseProviderError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "perplexity" => Ok(Self::Perplexity),
            "exa" => Ok(Self::Exa),
            other => Err(ParseProviderError {
                command: "answer",
                value: other.to_owned(),
                allowed: "perplexity, exa",
            }),
        }
    }
}

/// Error returned when `--provider` names a provider a command does not
/// support.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParseProviderError {
    /// Command that rejected the provider name.
    pub command: &'static str,
    /// Rejected provider name.
    pub value: String,
    /// Comma-separated list of supported names.
    pub allowed: &'static str,
}

impl fmt::Display for ParseProviderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "unknown {command} provider `{value}` (expected one of: {allowed})",
            command = self.command,
            value = self.value,
            allowed = self.allowed,
        )
    }
}

impl error::Error for ParseProviderError {}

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
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "lite" => Ok(Self::Lite),
            "auto" => Ok(Self::Auto),
            "deep" => Ok(Self::Deep),
            other => Err(format!(
                "unknown Exa search mode `{other}` (expected one of: lite, auto, deep)"
            )),
        }
    }
}

/// Perplexity `/search` type.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PerplexitySearchType {
    /// Fast Search (`$1 / 1k`).
    #[default]
    Fast,
    /// Standard web search (`$5 / 1k`).
    Web,
}

impl PerplexitySearchType {
    /// Wire value sent as `search_type` to Perplexity `/search`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Fast => "fast",
            Self::Web => "web",
        }
    }
}

impl fmt::Display for PerplexitySearchType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Perplexity Agent API effort level.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PerplexityEffort {
    /// Single-fact lookup with minimal latency.
    #[default]
    Fast,
    /// Everyday research with light tool use.
    Low,
    /// Multi-hop aggregation across sources.
    Medium,
    /// Exhaustive source coverage without code execution.
    High,
}

impl PerplexityEffort {
    /// Wire value sent as `effort` to Perplexity `/v1/agent`.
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

/// Paid fetch provider configuration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FetchConfig {
    /// Ordered list of paid fetch providers tried after free steps 0 to 7.
    pub paid: Vec<PaidFetchProvider>,
}

impl Default for FetchConfig {
    fn default() -> Self {
        Self {
            paid: vec![PaidFetchProvider::Exa, PaidFetchProvider::Perplexity],
        }
    }
}

/// Search provider configuration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchConfig {
    /// Ordered list of search providers.
    pub order: Vec<SearchProvider>,
}

impl Default for SearchConfig {
    fn default() -> Self {
        Self {
            order: vec![
                SearchProvider::Exa,
                SearchProvider::Perplexity,
                SearchProvider::DuckDuckGo,
            ],
        }
    }
}

/// Answer provider configuration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AnswerConfig {
    /// Ordered list of answer providers.
    pub order: Vec<AnswerProvider>,
}

impl Default for AnswerConfig {
    fn default() -> Self {
        Self {
            order: vec![AnswerProvider::Perplexity, AnswerProvider::Exa],
        }
    }
}

/// Exa-specific configuration.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExaConfig {
    /// Default Exa `/search` mode (`lite`, `auto`, or `deep`).
    pub search: ExaSearchMode,
}

/// Perplexity-specific configuration.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PerplexityConfig {
    /// Agent API effort level or saved profile ID.
    pub target: PerplexityTarget,
    /// Search API `search_type` (`fast` or `web`).
    pub search: PerplexitySearchType,
}

/// Validated `lookup` configuration.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Config {
    /// Fetch command settings.
    pub fetch: FetchConfig,
    /// Search command settings.
    pub search: SearchConfig,
    /// Answer command settings.
    pub answer: AnswerConfig,
    /// Exa provider settings.
    pub exa: ExaConfig,
    /// Perplexity provider settings.
    pub perplexity: PerplexityConfig,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawConfig {
    #[serde(default)]
    fetch: RawFetchConfig,
    #[serde(default)]
    search: RawSearchConfig,
    #[serde(default)]
    answer: RawAnswerConfig,
    #[serde(default)]
    exa: RawExaConfig,
    #[serde(default)]
    perplexity: RawPerplexityConfig,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawFetchConfig {
    paid: Option<Vec<PaidFetchProvider>>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSearchConfig {
    order: Option<Vec<SearchProvider>>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawAnswerConfig {
    order: Option<Vec<AnswerProvider>>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawExaConfig {
    search: Option<ExaSearchMode>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPerplexityConfig {
    effort: Option<PerplexityEffort>,
    preset: Option<PerplexityEffort>,
    profile: Option<String>,
    search: Option<PerplexitySearchType>,
}

/// Error returned while reading or validating `lookup`'s configuration file.
#[derive(Debug)]
pub enum ConfigError {
    /// Failed to read the configuration file from disk.
    Io {
        /// Path that failed to read.
        path: PathBuf,
        /// Underlying OS error.
        source: io::Error,
    },
    /// Invalid YAML syntax, unknown key, or unsupported provider for a command.
    Parse(String),
    /// A configured provider list was empty.
    EmptyOrder {
        /// Dotted key name (`fetch.paid`, `search.order`, `answer.order`).
        key: &'static str,
    },
    /// A configured provider list named the same provider twice.
    DuplicateProvider {
        /// Dotted key name.
        key: &'static str,
        /// Duplicated provider name.
        provider: &'static str,
    },
    /// Both `perplexity.effort`/`preset` and `perplexity.profile` were set.
    ConflictingPerplexityTarget,
    /// `perplexity.profile` was blank.
    EmptyProfile,
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { path, source } => {
                write!(f, "failed to read config `{}`: {source}", path.display())
            }
            Self::Parse(message) => write!(f, "invalid config: {message}"),
            Self::EmptyOrder { key } => write!(f, "invalid config: `{key}` must not be empty"),
            Self::DuplicateProvider { key, provider } => {
                write!(
                    f,
                    "invalid config: `{key}` lists provider `{provider}` more than once"
                )
            }
            Self::ConflictingPerplexityTarget => f.write_str(
                "invalid config: `perplexity.effort`/`perplexity.preset` and `perplexity.profile` cannot be set at the same time",
            ),
            Self::EmptyProfile => {
                f.write_str("invalid config: `perplexity.profile` must not be empty")
            }
        }
    }
}

impl error::Error for ConfigError {
    fn source(&self) -> Option<&(dyn error::Error + 'static)> {
        match self {
            Self::Io { path: _, source } => Some(source),
            Self::Parse(_)
            | Self::EmptyOrder { key: _ }
            | Self::DuplicateProvider {
                key: _,
                provider: _,
            }
            | Self::ConflictingPerplexityTarget
            | Self::EmptyProfile => None,
        }
    }
}

/// Resolves the default configuration file path:
///
/// 1. `LOOKUP_CONFIG` when set and non-empty (`explicit = true`);
/// 2. `$XDG_CONFIG_HOME/lookup/config.yaml` when set and non-empty;
/// 3. `$HOME/.config/lookup/config.yaml`.
///
/// Returns `(path, explicit)` where `explicit` indicates the caller named the
/// file via `LOOKUP_CONFIG` (so a missing file is an error rather than
/// compiled defaults).
#[must_use]
pub fn resolve_config_path() -> Option<(PathBuf, bool)> {
    if let Some(override_path) = env::var_os("LOOKUP_CONFIG")
        && !override_path.is_empty()
    {
        return Some((PathBuf::from(override_path), true));
    }
    if let Some(xdg) = env::var_os("XDG_CONFIG_HOME")
        && !xdg.is_empty()
    {
        return Some((PathBuf::from(xdg).join("lookup").join("config.yaml"), false));
    }
    env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(|home| {
            (
                PathBuf::from(home)
                    .join(".config")
                    .join("lookup")
                    .join("config.yaml"),
                false,
            )
        })
}

/// Loads `lookup` configuration from `override_path` (or
/// [`resolve_config_path`]).
///
/// Returns [`Config::default`] when no explicit path is given and the default
/// configuration file does not exist.
///
/// # Errors
///
/// Returns [`ConfigError`] if an explicit file is missing, unreadable, or
/// fails validation.
pub fn load_config(override_path: Option<&Path>) -> Result<Config, ConfigError> {
    let (path, explicit) = match override_path {
        Some(path) => (path.to_path_buf(), true),
        None => {
            let Some(found) = resolve_config_path() else {
                return Ok(Config::default());
            };
            found
        }
    };
    match fs::read_to_string(&path) {
        Ok(text) => parse_config(&text),
        Err(error) if error.kind() == io::ErrorKind::NotFound && !explicit => Ok(Config::default()),
        Err(source) => Err(ConfigError::Io { path, source }),
    }
}

/// Parses and validates a YAML configuration string with `serde-saphyr`.
///
/// # Errors
///
/// Returns [`ConfigError`] on unknown keys, unsupported providers, duplicate
/// or empty provider orders, or conflicting Perplexity `effort`/`profile`
/// settings.
pub fn parse_config(yaml: &str) -> Result<Config, ConfigError> {
    if yaml.trim().is_empty() {
        return Ok(Config::default());
    }
    let options = serde_saphyr::options! { strict_booleans: true };
    let raw: RawConfig = serde_saphyr::from_str_with_options(yaml, options)
        .map_err(|err| ConfigError::Parse(err.to_string()))?;

    let defaults = Config::default();
    let fetch_paid = match raw.fetch.paid {
        Some(list) => {
            validate_unique("fetch.paid", &list, PaidFetchProvider::as_str)?;
            list
        }
        None => defaults.fetch.paid,
    };
    let search_order = match raw.search.order {
        Some(list) => {
            validate_unique("search.order", &list, SearchProvider::as_str)?;
            list
        }
        None => defaults.search.order,
    };
    let answer_order = match raw.answer.order {
        Some(list) => {
            validate_unique("answer.order", &list, AnswerProvider::as_str)?;
            list
        }
        None => defaults.answer.order,
    };

    let perplexity_target = resolve_perplexity_target(
        raw.perplexity.effort,
        raw.perplexity.preset,
        raw.perplexity.profile,
    )?;

    Ok(Config {
        fetch: FetchConfig { paid: fetch_paid },
        search: SearchConfig {
            order: search_order,
        },
        answer: AnswerConfig {
            order: answer_order,
        },
        exa: ExaConfig {
            search: raw.exa.search.unwrap_or(defaults.exa.search),
        },
        perplexity: PerplexityConfig {
            target: perplexity_target,
            search: raw.perplexity.search.unwrap_or(defaults.perplexity.search),
        },
    })
}

fn validate_unique<T>(
    key: &'static str,
    list: &[T],
    name_of: fn(T) -> &'static str,
) -> Result<(), ConfigError>
where
    T: Copy + Eq + Hash,
{
    if list.is_empty() {
        return Err(ConfigError::EmptyOrder { key });
    }
    let mut seen = HashSet::with_capacity(list.len());
    for &item in list {
        if !seen.insert(item) {
            return Err(ConfigError::DuplicateProvider {
                key,
                provider: name_of(item),
            });
        }
    }
    Ok(())
}

fn resolve_perplexity_target(
    effort: Option<PerplexityEffort>,
    preset: Option<PerplexityEffort>,
    profile: Option<String>,
) -> Result<PerplexityTarget, ConfigError> {
    if effort.is_some() && preset.is_some() {
        return Err(ConfigError::Parse(
            "`perplexity.effort` and `perplexity.preset` cannot both be set".to_owned(),
        ));
    }
    let chosen_effort = effort.or(preset);
    match (chosen_effort, profile) {
        (Some(_), Some(_)) => Err(ConfigError::ConflictingPerplexityTarget),
        (None, Some(id)) => {
            let trimmed = id.trim();
            if trimmed.is_empty() {
                return Err(ConfigError::EmptyProfile);
            }
            Ok(PerplexityTarget::Profile(trimmed.to_owned()))
        }
        (Some(level), None) => Ok(PerplexityTarget::Effort(level)),
        (None, None) => Ok(PerplexityTarget::default()),
    }
}

/// Shared metadata implemented by every command's provider enum so one ordered
/// walk serves `fetch`, `search`, and `answer`.
pub trait ProviderSpec: Copy + Eq + fmt::Display {
    /// Canonical lowercase provider name.
    fn name(self) -> &'static str;

    /// Environment variable required for this provider, or `None` when free
    /// and keyless.
    fn env_var(self) -> Option<&'static str>;

    /// Whether this provider is paid (`--no-paid` skips it).
    fn is_paid(self) -> bool {
        self.env_var().is_some()
    }
}

impl ProviderSpec for PaidFetchProvider {
    fn name(self) -> &'static str {
        self.as_str()
    }

    fn env_var(self) -> Option<&'static str> {
        Some(self.env_var())
    }
}

impl ProviderSpec for SearchProvider {
    fn name(self) -> &'static str {
        self.as_str()
    }

    fn env_var(self) -> Option<&'static str> {
        self.env_var()
    }
}

impl ProviderSpec for AnswerProvider {
    fn name(self) -> &'static str {
        self.as_str()
    }

    fn env_var(self) -> Option<&'static str> {
        Some(self.env_var())
    }
}

/// Result of a successful provider walk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WalkSuccess<P, T> {
    /// Provider that answered the request.
    pub provider: P,
    /// Provider output payload.
    pub value: T,
    /// Notes explaining each provider skipped before `provider` succeeded.
    pub notes: Vec<String>,
}

/// Error returned when every candidate provider was skipped or failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WalkError {
    /// Final error message naming the failing or skipped provider.
    pub message: String,
    /// Notes explaining every provider skipped before failure.
    pub notes: Vec<String>,
}

impl fmt::Display for WalkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl error::Error for WalkError {}

/// Checks whether environment variable `name` is set and non-empty.
#[must_use]
pub fn env_key_present(name: &str) -> bool {
    env::var_os(name).is_some_and(|val| !val.is_empty())
}

/// Walks `order` (or runs `only` alone with no fallback) asynchronously,
/// skipping providers disallowed by `no_paid` or missing their required API
/// key and recording every skip reason in `notes`.
///
/// # Errors
///
/// Returns [`WalkError`] when no provider succeeds, reporting the last failure
/// or the reason the selected provider could not run.
pub async fn walk_providers<P, T, E, K, F, Fut>(
    order: &[P],
    only: Option<P>,
    no_paid: bool,
    key_present: K,
    mut run: F,
) -> Result<WalkSuccess<P, T>, WalkError>
where
    P: ProviderSpec,
    E: fmt::Display,
    K: Fn(&'static str) -> bool,
    F: FnMut(P) -> Fut,
    Fut: Future<Output = Result<T, E>>,
{
    if let Some(provider) = only {
        if no_paid && provider.is_paid() {
            let reason = format!(
                "provider `{}` requires paid access and `--no-paid` is set",
                provider.name()
            );
            return Err(WalkError {
                message: reason,
                notes: Vec::new(),
            });
        }
        if let Some(var) = provider.env_var()
            && !key_present(var)
        {
            let reason = format!("provider `{}` requires `{var}` to be set", provider.name());
            return Err(WalkError {
                message: reason,
                notes: Vec::new(),
            });
        }
        return match run(provider).await {
            Ok(value) => Ok(WalkSuccess {
                provider,
                value,
                notes: Vec::new(),
            }),
            Err(err) => Err(WalkError {
                message: format!("{}: {err}", provider.name()),
                notes: Vec::new(),
            }),
        };
    }

    let mut notes = Vec::new();
    let mut last_error: Option<String> = None;

    for &provider in order {
        if no_paid && provider.is_paid() {
            let reason = format!("skipped {}: `--no-paid` is set", provider.name());
            last_error = Some(reason.clone());
            notes.push(reason);
            continue;
        }
        if let Some(var) = provider.env_var()
            && !key_present(var)
        {
            let reason = format!("skipped {}: `{var}` is not set", provider.name());
            last_error = Some(reason.clone());
            notes.push(reason);
            continue;
        }
        match run(provider).await {
            Ok(value) => {
                return Ok(WalkSuccess {
                    provider,
                    value,
                    notes,
                });
            }
            Err(err) => {
                let err_msg = format!("{}: {err}", provider.name());
                notes.push(format!("skipped {}: {err}", provider.name()));
                last_error = Some(err_msg);
            }
        }
    }

    Err(WalkError {
        message: last_error.unwrap_or_else(|| "no providers configured".to_owned()),
        notes,
    })
}
