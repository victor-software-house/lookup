//! Shared sensitive API-key header wrapper and `progenitor` [`ClientHooks`]
//! helper used by every generated `lookup-*-api` client crate.
//!
//! Keys are stored inside a [`reqwest::header::HeaderValue`] marked sensitive
//! (`set_sensitive(true)`), redacted from [`fmt::Debug`] output, and rejected
//! with a unit error carrying no secret characters when invalid for HTTP
//! headers.

#![cfg_attr(docsrs, feature(doc_cfg))]

use std::fmt;

pub use progenitor_client::{ClientHooks, ClientInfo, OperationInfo};
pub use reqwest::Request;
pub use reqwest::header::{AUTHORIZATION, HeaderName, HeaderValue};

/// Sensitive HTTP authentication header stored inside generated API clients.
///
/// [`fmt::Debug`] always renders `SensitiveHeader(..)` so key material never
/// leaks into logs or error diagnostics.
#[derive(Clone)]
pub struct SensitiveHeader {
    name: HeaderName,
    secret: HeaderValue,
}

impl SensitiveHeader {
    /// Wraps `key` as a sensitive raw value for header `name`.
    ///
    /// Returns `None` if `key` contains bytes an HTTP header cannot carry.
    #[must_use]
    pub fn from_raw(name: HeaderName, key: &str) -> Option<Self> {
        let mut secret = HeaderValue::from_str(key).ok()?;
        secret.set_sensitive(true);
        Some(Self { name, secret })
    }

    /// Wraps `key` as a sensitive `Bearer <key>` value for the `Authorization`
    /// header.
    ///
    /// Returns `None` if `key` contains bytes an HTTP header cannot carry.
    #[must_use]
    pub fn from_bearer(key: &str) -> Option<Self> {
        Self::from_raw(AUTHORIZATION, &format!("Bearer {key}"))
    }

    /// Inserts this sensitive authentication header into `request`.
    pub fn apply(&self, request: &mut Request) {
        request
            .headers_mut()
            .insert(self.name.clone(), self.secret.clone());
    }
}

impl fmt::Debug for SensitiveHeader {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SensitiveHeader(..)")
    }
}

/// Generates a crate-local `ApiKey`, `InvalidApiKey`, and
/// `progenitor_client::ClientHooks<ApiKey>` implementation backed by
/// [`SensitiveHeader`].
#[macro_export]
macro_rules! define_api_auth {
    (bearer, provider = $provider:literal, client = $client:ident, error = $err:ident) => {
        $crate::define_api_auth!(@impl
            provider = $provider,
            client = $client,
            error = $err,
            build = $crate::SensitiveHeader::from_bearer
        );
    };
    (header = $header:literal, provider = $provider:literal, client = $client:ident, error = $err:ident) => {
        $crate::define_api_auth!(@impl
            provider = $provider,
            client = $client,
            error = $err,
            build = |key: &str| {
                $crate::SensitiveHeader::from_raw(
                    $crate::HeaderName::from_static($header),
                    key,
                )
            }
        );
    };
    (@impl provider = $provider:literal, client = $client:ident, error = $err:ident, build = $build:expr) => {
        /// Sensitive API key wrapper. Its `Debug` output and every error leave
        /// the key out.
        #[derive(Clone)]
        pub struct ApiKey($crate::SensitiveHeader);

        impl ApiKey {
            /// Wraps an API key in a sensitive HTTP header value so `reqwest`
            /// never prints it.
            ///
            /// # Errors
            ///
            /// [`InvalidApiKey`] when the key holds a character an HTTP header
            /// cannot carry.
            pub fn new(key: &str) -> Result<Self, InvalidApiKey> {
                ($build)(key).map(Self).ok_or(InvalidApiKey)
            }
        }

        impl ::core::fmt::Debug for ApiKey {
            fn fmt(&self, f: &mut ::core::fmt::Formatter<'_>) -> ::core::fmt::Result {
                f.write_str("ApiKey(..)")
            }
        }

        /// The key held a character an HTTP header cannot carry.
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub struct InvalidApiKey;

        impl ::core::fmt::Display for InvalidApiKey {
            fn fmt(&self, f: &mut ::core::fmt::Formatter<'_>) -> ::core::fmt::Result {
                f.write_str("the ")?;
                f.write_str($provider)?;
                f.write_str(" API key holds a character an HTTP header cannot carry")
            }
        }

        impl ::core::error::Error for InvalidApiKey {}

        impl $crate::ClientHooks<ApiKey> for $client {
            fn pre<E>(
                &self,
                request: &mut $crate::Request,
                _info: &$crate::OperationInfo,
            ) -> impl Future<Output = Result<(), $err<E>>> {
                $crate::ClientInfo::inner(self).0.apply(request);
                ::core::future::ready(Ok(()))
            }
        }
    };
}

#[cfg(test)]
mod tests {
    use reqwest::header::HeaderName;

    use super::SensitiveHeader;

    #[test]
    fn sensitive_header_redacts_debug_and_rejects_control_chars() {
        let token = "example-token-value";
        let header = SensitiveHeader::from_bearer(token).unwrap();
        assert_eq!(format!("{header:?}"), "SensitiveHeader(..)");
        assert!(!format!("{header:?}").contains(token));
        let bad = format!("bad{}key", '\n');
        assert!(SensitiveHeader::from_bearer(&bad).is_none());
        let raw = SensitiveHeader::from_raw(HeaderName::from_static("x-api-key"), token).unwrap();
        assert_eq!(format!("{raw:?}"), "SensitiveHeader(..)");
    }
}
