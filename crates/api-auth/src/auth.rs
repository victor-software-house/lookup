//! Sensitive API-key header values and crate-local `ApiKey` macro.

use std::fmt;

use reqwest::header::HeaderValue;

/// Sensitive HTTP credential value validated for header transport.
///
/// [`fmt::Debug`] always renders `SensitiveHeader(..)` so key material never
/// leaks into logs or error diagnostics.
#[derive(Clone)]
pub struct SensitiveHeader {
    secret: HeaderValue,
}

impl SensitiveHeader {
    /// Wraps a raw API key header value (such as `x-api-key`) and marks it
    /// sensitive.
    ///
    /// Returns `None` if `key` contains characters an HTTP header cannot carry.
    #[must_use]
    pub fn from_raw(key: &str) -> Option<Self> {
        let mut secret = HeaderValue::from_str(key).ok()?;
        secret.set_sensitive(true);
        Some(Self { secret })
    }

    /// Validates a bearer token for `Authorization: Bearer <key>` transport and
    /// stores the raw token marked sensitive for `progeny`'s bearer credential
    /// builder.
    ///
    /// Returns `None` if `key` or `Bearer <key>` cannot be carried in an HTTP
    /// header.
    #[must_use]
    pub fn from_bearer(key: &str) -> Option<Self> {
        let _ = HeaderValue::from_str(&format!("Bearer {key}")).ok()?;
        Self::from_raw(key)
    }

    /// Consumes the wrapper and returns the underlying sensitive
    /// [`HeaderValue`].
    #[must_use]
    pub fn into_header(self) -> HeaderValue {
        self.secret
    }
}

impl fmt::Debug for SensitiveHeader {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SensitiveHeader(..)")
    }
}

/// Generates a crate-local `ApiKey` and `InvalidApiKey` backed by
/// [`SensitiveHeader`].
#[macro_export]
macro_rules! define_api_auth {
    (bearer, provider = $provider:literal) => {
        $crate::define_api_auth!(@impl
            provider = $provider,
            build = $crate::SensitiveHeader::from_bearer
        );
    };
    (header = $header:literal, provider = $provider:literal) => {
        $crate::define_api_auth!(@impl
            provider = $provider,
            build = $crate::SensitiveHeader::from_raw
        );
    };
    (@impl provider = $provider:literal, build = $build:expr) => {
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
            pub fn new(key: &str) -> ::core::result::Result<Self, InvalidApiKey> {
                ($build)(key).map(Self).ok_or(InvalidApiKey)
            }

            /// Consumes the key and returns its sensitive [`HeaderValue`].
            #[must_use]
            pub(crate) fn into_header(self) -> $crate::HeaderValue {
                self.0.into_header()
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
    };
}

#[cfg(test)]
mod tests {
    use super::SensitiveHeader;

    #[test]
    fn sensitive_header_redacts_debug_and_rejects_control_chars() {
        let token = "example-token-value";
        let bearer = SensitiveHeader::from_bearer(token).unwrap();
        assert_eq!(format!("{bearer:?}"), "SensitiveHeader(..)");
        assert!(!format!("{bearer:?}").contains(token));
        assert!(bearer.into_header().is_sensitive());

        let bad = format!("bad{}key", '\n');
        assert!(SensitiveHeader::from_bearer(&bad).is_none());
        assert!(SensitiveHeader::from_raw(&bad).is_none());

        let raw = SensitiveHeader::from_raw(token).unwrap();
        assert_eq!(format!("{raw:?}"), "SensitiveHeader(..)");
        assert!(raw.into_header().is_sensitive());
    }
}
