//! Developer package (`[pkg]`) and library documentation (`[docs]`) index
//! configuration.

use bok::With;
use serde::Deserialize;

use super::code::validate_endpoint_url;
use super::{ConfigError, EmptyPolicy, parse_provider_list};
use crate::docs::DocsEndpoints;
use crate::pkg::PkgEndpoints;
use crate::providers::{DocsProvider, PkgProvider};

/// Default `crates.io` base URL.
pub const DEFAULT_CRATES_IO_URL: &str = "https://crates.io";

/// Default `npm` registry base URL.
pub const DEFAULT_NPM_REGISTRY_URL: &str = "https://registry.npmjs.org";

/// Default `pkg.go.dev` base URL.
pub const DEFAULT_PKG_GO_DEV_URL: &str = "https://pkg.go.dev";

/// Default `deps.dev` v3 API base URL.
pub const DEFAULT_DEPS_DEV_URL: &str = "https://api.deps.dev";

/// Default `OSV.dev` v1 API base URL.
pub const DEFAULT_OSV_URL: &str = "https://api.osv.dev";

/// Default Context7 documentation API base URL.
pub const DEFAULT_CONTEXT7_URL: &str = "https://context7.com";

/// Default `docs.rs` base URL.
pub const DEFAULT_DOCS_RS_URL: &str = "https://docs.rs";

/// Default official `DeepWiki` MCP Streamable HTTP URL.
pub const DEFAULT_DEEPWIKI_MCP_URL: &str = "https://mcp.deepwiki.com/mcp";

/// Default maximum hits returned by `lookup pkg` and `lookup docs`.
pub const DEFAULT_INDEX_LIMIT: u64 = 10;

/// Maximum hits accepted by `lookup pkg` and `lookup docs`.
pub const MAX_INDEX_LIMIT: u64 = 30;

/// Default package index provider walk order.
#[must_use]
pub fn default_pkg_order() -> Vec<PkgProvider> {
    vec![
        PkgProvider::CratesIo,
        PkgProvider::Npm,
        PkgProvider::PkgGoDev,
        PkgProvider::DepsDev,
        PkgProvider::Osv,
    ]
}

/// Default documentation index provider walk order (`context7` free/keyed
/// first, then `docs-rs` rustdoc JSON, `deepwiki` MCP, and paid Firecrawl
/// `alexandria`).
#[must_use]
pub fn default_docs_order() -> Vec<DocsProvider> {
    vec![
        DocsProvider::Context7,
        DocsProvider::DocsRs,
        DocsProvider::DeepWiki,
        DocsProvider::Alexandria,
    ]
}

/// Package and security index settings (`[pkg]`).
#[derive(Clone, Debug, PartialEq, Eq, With)]
pub struct PkgConfig {
    /// Ordered package providers tried when `--provider` and `--ecosystem` do
    /// not pin a single registry.
    #[bok(iter)]
    pub order: Vec<PkgProvider>,
    /// Default hit limit (1 to 30; default `10`).
    pub default_limit: u64,
    /// Configured package and advisory endpoint base URLs.
    #[bok(nested)]
    pub endpoints: PkgEndpoints,
}

impl Default for PkgConfig {
    fn default() -> Self {
        Self {
            order: default_pkg_order(),
            default_limit: DEFAULT_INDEX_LIMIT,
            endpoints: PkgEndpoints::default(),
        }
    }
}

/// Raw deserializable `[pkg]` section validated into [`PkgConfig`].
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawPkgConfig {
    pub order: Option<Vec<String>>,
    pub default_limit: Option<u64>,
    pub crates_io_url: Option<String>,
    pub npm_url: Option<String>,
    pub pkg_go_dev_url: Option<String>,
    pub deps_dev_url: Option<String>,
    pub osv_url: Option<String>,
}

impl RawPkgConfig {
    pub(super) fn resolve(self) -> Result<PkgConfig, ConfigError> {
        let defaults = PkgConfig::default();
        let order = match self.order {
            Some(list) => {
                parse_provider_list::<PkgProvider>("pkg.order", &list, EmptyPolicy::Reject)?
            }
            None => defaults.order,
        };
        let default_limit = self.default_limit.unwrap_or(defaults.default_limit);
        if !(1..=MAX_INDEX_LIMIT).contains(&default_limit) {
            return Err(ConfigError::Invalid {
                key: "pkg.default_limit",
                message: format!("must be between 1 and {MAX_INDEX_LIMIT}"),
            });
        }
        let endpoints = PkgEndpoints {
            crates_io: validate_endpoint_url(
                "pkg.crates_io_url",
                self.crates_io_url,
                defaults.endpoints.crates_io,
            )?,
            npm: validate_endpoint_url("pkg.npm_url", self.npm_url, defaults.endpoints.npm)?,
            pkg_go_dev: validate_endpoint_url(
                "pkg.pkg_go_dev_url",
                self.pkg_go_dev_url,
                defaults.endpoints.pkg_go_dev,
            )?,
            deps_dev: validate_endpoint_url(
                "pkg.deps_dev_url",
                self.deps_dev_url,
                defaults.endpoints.deps_dev,
            )?,
            osv: validate_endpoint_url("pkg.osv_url", self.osv_url, defaults.endpoints.osv)?,
        };
        Ok(PkgConfig {
            order,
            default_limit,
            endpoints,
        })
    }
}

/// Library documentation index settings (`[docs]`).
#[derive(Clone, Debug, PartialEq, Eq, With)]
pub struct DocsConfig {
    /// Ordered documentation providers walked until one returns hits.
    #[bok(iter)]
    pub order: Vec<DocsProvider>,
    /// Default hit limit (1 to 30; default `10`).
    pub default_limit: u64,
    /// Configured documentation indexer endpoint base URLs.
    #[bok(nested)]
    pub endpoints: DocsEndpoints,
}

impl Default for DocsConfig {
    fn default() -> Self {
        Self {
            order: default_docs_order(),
            default_limit: DEFAULT_INDEX_LIMIT,
            endpoints: DocsEndpoints::default(),
        }
    }
}

/// Raw deserializable `[docs]` section validated into [`DocsConfig`].
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawDocsConfig {
    pub order: Option<Vec<String>>,
    pub default_limit: Option<u64>,
    pub context7_url: Option<String>,
    pub docs_rs_url: Option<String>,
    pub deepwiki_mcp_url: Option<String>,
}

impl RawDocsConfig {
    pub(super) fn resolve(self) -> Result<DocsConfig, ConfigError> {
        let defaults = DocsConfig::default();
        let order = match self.order {
            Some(list) => {
                parse_provider_list::<DocsProvider>("docs.order", &list, EmptyPolicy::Reject)?
            }
            None => defaults.order,
        };
        let default_limit = self.default_limit.unwrap_or(defaults.default_limit);
        if !(1..=MAX_INDEX_LIMIT).contains(&default_limit) {
            return Err(ConfigError::Invalid {
                key: "docs.default_limit",
                message: format!("must be between 1 and {MAX_INDEX_LIMIT}"),
            });
        }
        let endpoints = DocsEndpoints {
            context7: validate_endpoint_url(
                "docs.context7_url",
                self.context7_url,
                defaults.endpoints.context7,
            )?,
            docs_rs: validate_endpoint_url(
                "docs.docs_rs_url",
                self.docs_rs_url,
                defaults.endpoints.docs_rs,
            )?,
            deepwiki_mcp: validate_endpoint_url(
                "docs.deepwiki_mcp_url",
                self.deepwiki_mcp_url,
                defaults.endpoints.deepwiki_mcp,
            )?,
            firecrawl: defaults.endpoints.firecrawl,
        };
        Ok(DocsConfig {
            order,
            default_limit,
            endpoints,
        })
    }
}
