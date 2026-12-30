//! `lookup` CLI binary and feature-gated Rust facade over [`lookup_core`].
//!
//! Default features (`cli`) build the `lookup` executable, including the
//! embedded `lookup mcp` server. Library callers can disable default features
//! (`default-features = false`) to depend only on [`lookup_core`], and opt into
//! `mcp` or `providers` independently.

#![cfg_attr(docsrs, feature(doc_cfg))]

#[cfg(feature = "cli")]
#[cfg_attr(docsrs, doc(cfg(feature = "cli")))]
pub mod cli;
#[cfg(feature = "cli")]
#[cfg_attr(docsrs, doc(cfg(feature = "cli")))]
pub mod format;

pub use lookup_core::{
    answer, cache, client, code, config, crawl, credentials, daemon, decisions, docs, fetch,
    firecrawl_batch, firecrawl_search, github_auth, http, map, paid_fetch, pkg, providers, quality,
    render, research, search, sites, ssrf,
};
#[cfg(feature = "mcp")]
#[cfg_attr(docsrs, doc(cfg(feature = "mcp")))]
pub use lookup_mcp as mcp;

#[cfg(feature = "cli")]
#[cfg_attr(docsrs, doc(cfg(feature = "cli")))]
pub use crate::cli::output;

/// Generated typed provider `OpenAPI` clients (enabled with the `providers`
/// feature).
#[cfg(feature = "providers")]
#[cfg_attr(docsrs, doc(cfg(feature = "providers")))]
pub mod api {
    pub use lookup_exa_api as exa;
    pub use lookup_firecrawl_api as firecrawl;
    pub use lookup_parallel_api as parallel;
    pub use lookup_perplexity_api as perplexity;
    pub use lookup_typesafe_api as typesafe;
}
