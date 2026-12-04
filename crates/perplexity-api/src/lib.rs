//! Typed client for the [Perplexity API](https://docs.perplexity.ai),
//! generated from Perplexity's `OpenAPI` description by `progenitor` for
//! `/search`, `/v1/context`, and `/v1/agent`.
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
//! - [`Client`]: generated async client for `/search`, `/v1/context`, and
//!   `/v1/agent`.
//! - [`ApiKey`]: sensitive wrapper for the `Authorization: Bearer` header that
//!   omits the key from `Debug` and error output.
//! - [`BASE_URL`]: Perplexity's production endpoint (`https://api.perplexity.ai`).
//! - [`types`] and [`builder`]: generated request/response models and fluent
//!   request builders using `jiff` date/timestamp types.

#![cfg_attr(docsrs, feature(doc_cfg))]

use std::{error, fmt, future};

use progenitor_client::{ClientHooks, ClientInfo, OperationInfo};
use reqwest::header::{AUTHORIZATION, HeaderValue};

mod generated;

pub use generated::{Client, Error, ResponseValue, builder, prelude, types};

/// Perplexity's production base URL.
pub const BASE_URL: &str = "https://api.perplexity.ai";

/// A Perplexity API key. Its `Debug` output and every error leave the key out.
#[derive(Clone)]
pub struct ApiKey(HeaderValue);

impl ApiKey {
    /// Wraps a key as a sensitive `Bearer` token for the `Authorization`
    /// header so `reqwest` never prints it.
    ///
    /// # Errors
    ///
    /// [`InvalidApiKey`] when the key holds a character an HTTP header cannot
    /// carry.
    #[expect(
        clippy::map_err_ignore,
        reason = "`InvalidApiKey` is a unit error that must not echo any part of the key"
    )]
    pub fn new(key: &str) -> Result<Self, InvalidApiKey> {
        let mut value =
            HeaderValue::from_str(&format!("Bearer {key}")).map_err(|_| InvalidApiKey)?;
        value.set_sensitive(true);
        Ok(Self(value))
    }
}

impl fmt::Debug for ApiKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ApiKey(..)")
    }
}

/// The key held a character an HTTP header cannot carry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidApiKey;

impl fmt::Display for InvalidApiKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the Perplexity API key holds a character an HTTP header cannot carry")
    }
}

impl error::Error for InvalidApiKey {}

impl ClientHooks<ApiKey> for Client {
    fn pre<E>(
        &self,
        request: &mut reqwest::Request,
        _info: &OperationInfo,
    ) -> impl Future<Output = Result<(), Error<E>>> {
        request
            .headers_mut()
            .insert(AUTHORIZATION, self.inner().0.clone());
        future::ready(Ok(()))
    }
}
