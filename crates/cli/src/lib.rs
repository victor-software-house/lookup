//! `lookup` CLI binary crate over [`lookup_core`] and [`lookup_mcp`].
//!
//! All domain functionality lives in [`lookup_core`], re-exported here for
//! callers that import `lookup_cli`. The embedded MCP server lives in
//! [`lookup_mcp`] and runs via `lookup mcp`.

#![cfg_attr(docsrs, feature(doc_cfg))]

pub mod cli;
pub mod format;

pub use lookup_core::{
    answer, cache, client, config, crawl, credentials, daemon, decisions, fetch, http, map,
    paid_fetch, providers, quality, render, search, sites, ssrf,
};

pub use crate::cli::output;
