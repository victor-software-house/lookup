//! Shared sensitive API-key header wrapper and `progeny` runtime support used
//! by every generated `lookup-*-api` client crate.
//!
//! Keys are validated once at construction, stored inside a
//! [`reqwest::header::HeaderValue`] marked sensitive (`set_sensitive(true)`),
//! redacted from [`std::fmt::Debug`] output, and rejected with a unit error
//! carrying no secret characters when invalid for HTTP headers.

#![cfg_attr(docsrs, feature(doc_cfg))]

mod auth;
#[doc(hidden)]
pub mod support;

pub use reqwest::header::HeaderValue;

pub use crate::{
    auth::SensitiveHeader,
    support::{
        BodyReadError, BodyTooLarge, DecodeError, Degradations, Error, HeaderDecodeError,
        HeaderProblem, ResponseValue,
    },
};
