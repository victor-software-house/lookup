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

use std::{error, fmt, future};

use progenitor_client::{ClientHooks, ClientInfo, OperationInfo};
use reqwest::header::{HeaderName, HeaderValue};

mod generated;

pub use generated::{Client, Error, ResponseValue, builder, prelude, types};

/// Exa's production base URL.
pub const BASE_URL: &str = "https://api.exa.ai";

const X_API_KEY: HeaderName = HeaderName::from_static("x-api-key");

/// An Exa API key. Its `Debug` output and every error leave the key out.
#[derive(Clone)]
pub struct ApiKey(HeaderValue);

impl ApiKey {
    /// Wraps a key for the `x-api-key` header, marked sensitive so `reqwest`
    /// never prints it.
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
        let mut value = HeaderValue::from_str(key).map_err(|_| InvalidApiKey)?;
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
        f.write_str("the Exa API key holds a character an HTTP header cannot carry")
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
            .insert(X_API_KEY, self.inner().0.clone());
        future::ready(Ok(()))
    }
}
