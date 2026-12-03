//! `lookup`: search, fetch, scrape, and synthesize web content, trying free
//! sources before paid ones.
//!
//! `lookup-cli` provides both the `lookup` command-line binary and the
//! underlying library modules for the free-sources-first fetch pipeline,
//! paid fetch fallbacks, web search, cited answers, bounded `unixd-cache` disk
//! cache, and optional `unixd` async Unix-socket daemon.
//!
//! ## Free fetch order
//!
//! [`fetch::fetch_free`] executes the free steps from `docs/design/lookup.md`
//! without sending any provider credentials (step 1 is reserved for site
//! handlers):
//!
//! - **Step 0** — normalize the URL ([`fetch::normalize_url`]), adding `https://`
//!   when omitted and rejecting non-HTTP(S) schemes.
//! - **Step 2** — fetch anonymously with `Accept-Encoding: identity` and
//!   `Accept: text/markdown, text/plain;q=0.9, text/html;q=0.8`, retrying once
//!   on HTTP 429 and rejecting binary media types.
//! - **Step 3** — return `text/markdown`, `text/plain`, or other textual bodies
//!   directly when non-empty.
//! - **Step 4** — probe same-origin `<link rel="alternate"
//!   type="text/markdown">` targets declared in HTML.
//! - **Step 5** — probe `.md` / `index.html.md` mirrors beside the fetched URL.
//! - **Step 6** — extract the primary article with `dom_smoothie` and convert
//!   it to Markdown with `htmd`.
//! - **Step 7** — probe up to nine `llms.txt` / `llms.md` paths concurrently in
//!   depth order, keeping the deepest match that passes
//!   [`quality::passes_quality_gate`].
//!
//! ## Quick start
//!
//! Normalize URLs and run the quality gate without network access:
//!
//! ```
//! use lookup_cli::fetch::normalize_url;
//! use lookup_cli::quality::passes_quality_gate;
//!
//! let url = normalize_url("example.com/guide")?;
//! assert_eq!(url.as_str(), "https://example.com/guide");
//! assert!(!passes_quality_gate(
//!     "Please enable JavaScript to continue reading this application page and load widgets."
//! ));
//! # Ok::<(), lookup_cli::fetch::FetchError>(())
//! ```
//!
//! Fetch through the bounded per-user disk cache with stale-if-error fallback:
//!
//! ```no_run
//! use std::path::Path;
//!
//! use lookup_cli::cache::{CachePolicy, PaidMode, fetch_cached, open_cache};
//! use lookup_cli::fetch::FetchOptions;
//!
//! # async fn example() -> Result<(), Box<dyn std::error::Error>> {
//! let cache = open_cache(Path::new("/tmp/lookup-cache"))?;
//! let page = fetch_cached(
//!     &cache,
//!     "https://example.com/docs",
//!     &FetchOptions::default(),
//!     CachePolicy::Normal,
//!     PaidMode::Disabled,
//! )
//! .await?;
//! assert!(!page.body.is_empty());
//! # Ok(())
//! # }
//! ```
//!
//! ## Modules
//!
//! - [`answer`]: cited web synthesis across Perplexity Agent (`POST /v1/agent`)
//!   and Exa `/answer`, cached 1 day fresh / 7 days stale.
//! - [`cache`]: bounded on-disk `unixd-cache` store, 1-day fresh / 7-day
//!   stale-if-error policy, and deterministic cache keys.
//! - [`cli`]: `clap` command tree (`fetch`, `search`, `answer`, `cache`,
//!   `daemon`) and `ctl-core` application entry point.
//! - [`config`]: typed TOML configuration (`config.toml`) with full cache,
//!   HTTP, daemon, secret, crawl, and MCP customization plus provider-walk
//!   logic.
//! - [`daemon`]: optional per-user `unixd` async RPC server with
//!   `AsyncSingleFlight` request coalescing and `launchd` / `systemd --user`
//!   socket activation.
//! - [`fetch`]: URL normalization and free-source fetch steps 0 to 7.
//! - [`mod@format`]: `ctl-core` output format registry (`text`, `json`,
//!   body-only `markdown`).
//! - [`http`]: anonymous HTTP client, 50 MiB bounded UTF-8 reads, media
//!   classification, and HTTP 429 `Retry-After` retry.
//! - [`output`]: `ctl-core` presentation types for every `lookup` command.
//! - [`paid_fetch`]: paid fetch fallback steps (Exa `/contents`, Perplexity
//!   Context, optional Firecrawl `/v2/scrape`) over a non-redirecting client.
//! - [`providers`]: per-command provider identifiers and ordered fallback
//!   walking.
//! - [`quality`]: minimum-length, JavaScript-gate, and navigation-heavy body
//!   checks.
//! - [`search`]: web search across Exa (`lite`/`auto`/`deep`), Perplexity
//!   (`fast`/`web`), and `DuckDuckGo` HTML fallback, cached 1 hour fresh / 1
//!   day stale.

#![cfg_attr(docsrs, feature(doc_cfg))]

pub mod cache;
pub mod cli;
pub mod config;
pub mod daemon;
pub mod fetch;
pub mod format;
pub mod http;
pub mod paid_fetch;
pub mod providers;
pub mod quality;

pub use crate::cli::output;
pub use crate::providers::{answer, search};
