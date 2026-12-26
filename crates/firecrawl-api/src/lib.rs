//! Typed client for the [Firecrawl v2 Scrape API](https://docs.firecrawl.dev/features/scrape),
//! generated from Firecrawl's v2 `OpenAPI` description by `progeny`.
//!
//! The caller supplies the `reqwest::Client`, so timeouts and TLS stay with
//! the caller, and the key, which the client sends only in the
//! `Authorization: Bearer` header. [`Client::new_with_client`] takes both,
//! with [`BASE_URL`] or a test server's address.
//!
//! Build the HTTP client with [`reqwest::redirect::Policy::none`] so a
//! redirect never leaves the intended host.
//!
//! ## Quick start
//!
//! ```no_run
//! use lookup_firecrawl_api::{ApiKey, BASE_URL, Client};
//!
//! # async fn example() -> Result<(), Box<dyn std::error::Error>> {
//! let http = reqwest::Client::builder()
//!     .redirect(reqwest::redirect::Policy::none())
//!     .build()?;
//! let client = Client::new_with_client(BASE_URL, http, ApiKey::new("fc-key")?);
//! drop(client);
//! # Ok(())
//! # }
//! ```
//!
//! ## Key types
//!
//! - [`Client`]: generated async client for `POST /scrape` and `POST /map`.
//! - [`ApiKey`]: sensitive wrapper for the `Authorization: Bearer` header that
//!   omits the key from `Debug` and error output.
//! - [`BASE_URL`]: Firecrawl's v2 production endpoint (`https://api.firecrawl.dev/v2`).
//! - [`types`], [`client`], and [`operations`]: generated request/response
//!   models and typed operation parameters using `jiff` date/timestamp types.

#![cfg_attr(docsrs, feature(doc_cfg))]

mod generated;

pub use generated::client::{Client, Error, ResponseValue};
pub use generated::{client, operations, types};

/// Firecrawl's v2 production base URL.
pub const BASE_URL: &str = "https://api.firecrawl.dev/v2";

lookup_api_auth::define_api_auth!(bearer, provider = "Firecrawl");
