//! Typed client for the [Parallel API](https://docs.parallel.ai/), generated
//! from Parallel's `OpenAPI` description by `progenitor` for `POST /v1/search`
//! and `POST /v1/extract`.
//!
//! The caller supplies the `reqwest::Client`, so timeouts and TLS stay with
//! the caller, and the key, which the client sends only in the `x-api-key`
//! header. [`Client::new_with_client`] takes both, with [`BASE_URL`] or a test
//! server's address.
//!
//! Build the HTTP client with [`reqwest::redirect::Policy::none`] so a
//! redirect never carries `x-api-key` to another host.
//!
//! ## Quick start
//!
//! ```no_run
//! use lookup_parallel_api::{ApiKey, BASE_URL, Client};
//!
//! # async fn example() -> Result<(), Box<dyn std::error::Error>> {
//! let http = reqwest::Client::builder()
//!     .redirect(reqwest::redirect::Policy::none())
//!     .build()?;
//! let client = Client::new_with_client(BASE_URL, http, ApiKey::new("parallel-key")?);
//! drop(client);
//! # Ok(())
//! # }
//! ```
//!
//! ## Key types
//!
//! - [`Client`]: generated async client for `POST /v1/search` and `POST
//!   /v1/extract`.
//! - [`ApiKey`]: sensitive wrapper for the `x-api-key` header that omits the
//!   key from `Debug` and error output.
//! - [`BASE_URL`]: Parallel's production endpoint (`https://api.parallel.ai`).
//! - [`types`] and [`builder`]: generated request/response models and fluent
//!   request builders using `jiff` date/timestamp types.

#![cfg_attr(docsrs, feature(doc_cfg))]

mod generated;

pub use generated::{Client, Error, ResponseValue, builder, prelude, types};

/// Parallel's production base URL.
pub const BASE_URL: &str = "https://api.parallel.ai";

lookup_api_auth::define_api_auth!(
    header = "x-api-key",
    provider = "Parallel",
    client = Client,
    error = Error
);
