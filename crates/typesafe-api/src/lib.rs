//! Typed client for the [`TypeSafe` API](https://api.typesafe.ai/docs),
//! generated from `TypeSafe`'s `OpenAPI` description by `progenitor` for
//! `GET /v1/models` and `POST /v1/systemone`.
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
//! use lookup_typesafe_api::{ApiKey, BASE_URL, Client};
//!
//! # async fn example() -> Result<(), Box<dyn std::error::Error>> {
//! let http = reqwest::Client::builder()
//!     .redirect(reqwest::redirect::Policy::none())
//!     .build()?;
//! let client = Client::new_with_client(BASE_URL, http, ApiKey::new("ts-key")?);
//! drop(client);
//! # Ok(())
//! # }
//! ```
//!
//! ## Key types
//!
//! - [`Client`]: generated async client for `GET /v1/models` and `POST
//!   /v1/systemone`.
//! - [`ApiKey`]: sensitive wrapper for the `Authorization: Bearer` header that
//!   omits the key from `Debug` and error output.
//! - [`BASE_URL`]: `TypeSafe`'s production endpoint (`https://api.typesafe.ai`).
//! - [`types`] and [`builder`]: generated request/response models and fluent
//!   request builders.

#![cfg_attr(docsrs, feature(doc_cfg))]

mod generated;

pub use generated::{Client, Error, ResponseValue, builder, prelude, types};

/// `TypeSafe`'s production base URL.
pub const BASE_URL: &str = "https://api.typesafe.ai";

lookup_api_auth::define_api_auth!(
    bearer,
    provider = "TypeSafe",
    client = Client,
    error = Error
);
