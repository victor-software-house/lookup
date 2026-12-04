//! Typed client for the [Perplexity API](https://docs.perplexity.ai),
//! generated from Perplexity's `OpenAPI` description by `progenitor` for
//! `/search`, `/v1/context`, `/v1/agent`, and `/v1/decisions`.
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
//! use lookup_perplexity_api::{ApiKey, BASE_URL, Client};
//!
//! # async fn example() -> Result<(), Box<dyn std::error::Error>> {
//! let http = reqwest::Client::builder()
//!     .redirect(reqwest::redirect::Policy::none())
//!     .build()?;
//! let client = Client::new_with_client(BASE_URL, http, ApiKey::new("pplx-key")?);
//! drop(client);
//! # Ok(())
//! # }
//! ```
//!
//! ## Key types
//!
//! - [`Client`]: generated async client for `/search`, `/v1/context`,
//!   `/v1/agent`, and `/v1/decisions`.
//! - [`ApiKey`]: sensitive wrapper for the `Authorization: Bearer` header that
//!   omits the key from `Debug` and error output.
//! - [`BASE_URL`]: Perplexity's production endpoint (`https://api.perplexity.ai`).
//! - [`types`] and [`builder`]: generated request/response models and fluent
//!   request builders using `jiff` date/timestamp types.

#![cfg_attr(docsrs, feature(doc_cfg))]

mod generated;

pub use generated::{Client, Error, ResponseValue, builder, prelude, types};

/// Perplexity's production base URL.
pub const BASE_URL: &str = "https://api.perplexity.ai";

lookup_api_auth::define_api_auth!(
    bearer,
    provider = "Perplexity",
    client = Client,
    error = Error
);
