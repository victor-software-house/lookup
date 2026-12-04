//! Typed client for the [Exa API](https://exa.ai/docs), generated from Exa's
//! `OpenAPI` description by `progenitor`.
//!
//! The caller supplies the `reqwest::Client`, so timeouts and TLS stay with
//! the caller, and the key, which the client sends only in the `x-api-key`
//! header. [`Client::new_with_client`] takes both, with [`BASE_URL`] or a test
//! server's address.
//!
//! The caller's client must not follow a redirect to another origin. `reqwest`
//! drops only `Authorization`, `Cookie`, `Proxy-Authorization`, and
//! `WWW-Authenticate` on such a redirect, so a followed one carries
//! `x-api-key` to the new host. Build it with
//! [`reqwest::redirect::Policy::none`].
//!
//! ## Quick start
//!
//! ```no_run
//! use lookup_exa_api::{ApiKey, BASE_URL, Client};
//!
//! # async fn example() -> Result<(), Box<dyn std::error::Error>> {
//! let http = reqwest::Client::builder()
//!     .redirect(reqwest::redirect::Policy::none())
//!     .build()?;
//! let client = Client::new_with_client(BASE_URL, http, ApiKey::new("exa-key")?);
//! let response = client
//!     .search()
//!     .body_map(|body| body.query("rust async runtime"))
//!     .send()
//!     .await?
//!     .into_inner();
//! drop(response);
//! # Ok(())
//! # }
//! ```
//!
//! ## Key types
//!
//! - [`Client`]: generated async client for `/search`, `/contents`, and
//!   `/answer`.
//! - [`ApiKey`]: sensitive wrapper for the `x-api-key` header that omits the
//!   key from `Debug` and error output.
//! - [`BASE_URL`]: Exa's production endpoint (`https://api.exa.ai`).
//! - [`types`] and [`builder`]: generated request/response models and fluent
//!   request builders using `jiff` date/timestamp types.

#![cfg_attr(docsrs, feature(doc_cfg))]

mod generated;

pub use generated::{Client, Error, ResponseValue, builder, prelude, types};

/// Exa's production base URL.
pub const BASE_URL: &str = "https://api.exa.ai";

lookup_api_auth::define_api_auth!(
    header = "x-api-key",
    provider = "Exa",
    client = Client,
    error = Error
);
