//! Pure Rust SDK for `lookup`: free-first web fetch, search, cited answers,
//! bounded `unixd-cache` disk caching, SSRF host guards, and `unixd` daemon
//! coalescing.
//!
//! `lookup-core` has zero CLI (`clap`, `ctl-core`) and zero MCP (`rmcp`)
//! dependencies so Rust applications, embedded MCP servers, and future language
//! bindings can all build on one shared engine.
//!
//! ## Quick start
//!
//! ```no_run
//! use lookup_core::client::{FetchCallOptions, LookupClient};
//!
//! # async fn example() -> Result<(), Box<dyn std::error::Error>> {
//! let client = LookupClient::builder().build()?;
//! let page = client
//!     .fetch("https://example.com/docs", FetchCallOptions::default())
//!     .await?;
//! assert!(!page.body.is_empty());
//! # Ok(())
//! # }
//! ```

#![cfg_attr(docsrs, feature(doc_cfg))]

pub mod cache;
pub mod client;
pub mod config;
pub mod credentials;
pub mod daemon;
pub mod fetch;
pub mod http;
pub mod paid_fetch;
pub mod providers;
pub mod quality;
pub mod ssrf;

pub use crate::client::render;
pub use crate::credentials::github as github_auth;
pub use crate::fetch::{crawl, map, sites};
pub use crate::paid_fetch::firecrawl_batch;
pub use crate::providers::{
    answer, code, decisions, docs, firecrawl_search, pkg, research, search,
};
