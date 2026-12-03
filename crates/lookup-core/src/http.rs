//! Anonymous redirect-following HTTP client with `Accept-Encoding: identity`,
//! 50 MiB bounded streaming reads, and single HTTP 429 `Retry-After` handling.

use std::error::Error;
use std::sync::Arc;
use std::time::{Duration, Instant};
use std::{fmt, str};

use jiff::Timestamp;
use jiff::fmt::rfc2822::DateTimeParser;
pub use reqwest::Client as HttpClient;
use reqwest::header::{ACCEPT, ACCEPT_ENCODING, CONTENT_TYPE, HeaderValue, RETRY_AFTER};
use reqwest::redirect::Policy as RedirectPolicy;
use reqwest::{Client, Response, StatusCode};
use tokio::time;
use url::Url;

use crate::config::HttpConfig;
use crate::ssrf::{HostPolicy, PublicOnlyDnsResolver, check_url_syntax};

/// Default total timeout for a `lookup fetch` run (20 seconds).
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(20);

/// Maximum response body size read into memory (50 MiB).
pub const MAX_BODY_BYTES: usize = 50 * 1024 * 1024;

/// Maximum `Retry-After` delay honoured on an HTTP 429 response (10 seconds).
pub const MAX_RETRY_AFTER: Duration = Duration::from_secs(10);

/// `Accept` header sent by `lookup fetch` step 2.
pub const FETCH_ACCEPT_HEADER: &str = "text/markdown, text/plain;q=0.9, text/html;q=0.8";

/// High-level media category classified from an HTTP `Content-Type` header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MediaKind {
    /// `text/markdown` or `text/x-markdown`.
    Markdown,
    /// `text/plain`.
    PlainText,
    /// `text/html` or `application/xhtml+xml`.
    Html,
    /// Other textual formats (`application/json`, `application/xml`, `text/*`).
    OtherText,
    /// Binary, PDF, Office, image, audio, or video bodies that `lookup` does
    /// not convert locally.
    Binary,
}

/// Completed HTTP response with bounded body bytes and truncation status.
#[derive(Clone, Debug)]
pub struct HttpPayload {
    /// Final URL after following any redirects.
    pub final_url: Url,
    /// HTTP status code.
    pub status: StatusCode,
    /// Normalized media essence (for example `text/html`), if present.
    pub content_type: String,
    /// Classified media kind.
    pub media_kind: MediaKind,
    /// UTF-8 response body, truncated cleanly if [`Self::truncated`] is `true`.
    pub body: String,
    /// Whether the body exceeded the byte cap and was truncated.
    pub truncated: bool,
}

/// Failure during an HTTP fetch.
#[derive(Debug)]
pub enum HttpError {
    /// Request failed at transport or TLS level.
    Transport(reqwest::Error),
    /// The overall fetch deadline expired.
    Timeout,
    /// Non-success HTTP status code.
    Status {
        /// Response status code.
        status: StatusCode,
        /// Final URL that answered.
        url: Url,
    },
    /// Binary or document body that requires a paid conversion step.
    UnsupportedContentType {
        /// Reported media type.
        content_type: String,
    },
}

impl fmt::Display for HttpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Transport(error) => write!(f, "HTTP request failed: {error}"),
            Self::Timeout => f.write_str("request timed out"),
            Self::Status { status, url } => write!(f, "HTTP {status} from {url}"),
            Self::UnsupportedContentType { content_type } => {
                write!(
                    f,
                    "unsupported binary or document content type: {content_type}"
                )
            }
        }
    }
}

impl Error for HttpError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Transport(error) => Some(error),
            Self::Timeout
            | Self::Status { status: _, url: _ }
            | Self::UnsupportedContentType { content_type: _ } => None,
        }
    }
}

/// Builds the anonymous, redirect-following HTTP client used by free fetch
/// steps with default [`HttpConfig`] settings.
///
/// # Errors
///
/// Returns an error if the TLS backend or HTTP client fails to initialize.
pub fn build_fetch_client() -> Result<Client, reqwest::Error> {
    build_fetch_client_with(&HttpConfig::default())
}

/// Builds the anonymous, redirect-following HTTP client honoring
/// `connect_timeout`, `max_redirects`, `allow_private_hosts`, and `user_agent`
/// from `http`.
///
/// When `http.allow_private_hosts` is `false` (the default), every redirect hop
/// is checked against [`check_url_syntax`] and every connect-time DNS lookup
/// goes through [`PublicOnlyDnsResolver`].
///
/// # Errors
///
/// Returns an error if the TLS backend or HTTP client fails to initialize.
pub fn build_fetch_client_with(http: &HttpConfig) -> Result<Client, reqwest::Error> {
    let default_ua = format!("lookup/{}", env!("CARGO_PKG_VERSION"));
    let user_agent = http.user_agent.as_deref().unwrap_or(&default_ua);
    let max_redirects = http.max_redirects;
    let mut builder = Client::builder().user_agent(user_agent);
    if http.allow_private_hosts {
        builder = builder.redirect(RedirectPolicy::limited(max_redirects));
    } else {
        builder = builder
            .dns_resolver(Arc::new(PublicOnlyDnsResolver))
            .redirect(RedirectPolicy::custom(move |attempt| {
                if attempt.previous().len() >= max_redirects {
                    return attempt.error("too many redirects");
                }
                if let Err(err) = check_url_syntax(attempt.url(), HostPolicy::PublicOnly) {
                    return attempt.error(err);
                }
                attempt.follow()
            }));
    }
    if !http.connect_timeout.is_zero() {
        builder = builder.connect_timeout(http.connect_timeout);
    }
    builder.build()
}

/// Performs a GET request to `url` with `accept` header, retrying once on HTTP
/// 429 (honouring `Retry-After` up to [`MAX_RETRY_AFTER`]), rejecting binary
/// content types, and capping the body at `max_body_bytes`.
///
/// # Errors
///
/// Returns [`HttpError`] on transport, timeout, non-2xx status, or unsupported
/// binary content type.
pub async fn get_text(
    client: &Client,
    url: &Url,
    accept: &str,
    deadline: Instant,
    max_body_bytes: usize,
) -> Result<HttpPayload, HttpError> {
    let response = send_with_429_retry(client, url, accept, deadline).await?;
    let final_url = response.url().clone();
    let status = response.status();
    if !status.is_success() {
        return Err(HttpError::Status {
            status,
            url: final_url,
        });
    }
    let content_type = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map_or_default(media_essence);
    let media_kind = classify_media(&content_type);
    if media_kind == MediaKind::Binary {
        return Err(HttpError::UnsupportedContentType { content_type });
    }
    let (body, truncated) = read_bounded_utf8(response, deadline, max_body_bytes).await?;
    Ok(HttpPayload {
        final_url,
        status,
        content_type,
        media_kind,
        body,
        truncated,
    })
}

async fn send_with_429_retry(
    client: &Client,
    url: &Url,
    accept: &str,
    deadline: Instant,
) -> Result<Response, HttpError> {
    let first = send_once(client, url, accept, deadline).await?;
    if first.status() != StatusCode::TOO_MANY_REQUESTS {
        return Ok(first);
    }
    let delay = parse_retry_after(first.headers().get(RETRY_AFTER))
        .unwrap_or(Duration::from_secs(1))
        .min(MAX_RETRY_AFTER);
    let left = remaining(deadline)?;
    if delay >= left {
        return Err(HttpError::Timeout);
    }
    time::sleep(delay).await;
    send_once(client, url, accept, deadline).await
}

async fn send_once(
    client: &Client,
    url: &Url,
    accept: &str,
    deadline: Instant,
) -> Result<Response, HttpError> {
    let left = remaining(deadline)?;
    let request = client
        .get(url.clone())
        .header(ACCEPT, accept)
        .header(ACCEPT_ENCODING, "identity")
        .timeout(left);
    match request.send().await {
        Ok(response) => Ok(response),
        Err(error) if error.is_timeout() => Err(HttpError::Timeout),
        Err(error) => Err(HttpError::Transport(error)),
    }
}

async fn read_bounded_utf8(
    mut response: Response,
    deadline: Instant,
    cap: usize,
) -> Result<(String, bool), HttpError> {
    let mut bytes = Vec::new();
    let mut truncated = false;
    loop {
        let left = remaining(deadline)?;
        let next = time::timeout(left, response.chunk())
            .await
            .map_err(|_elapsed| HttpError::Timeout)?;
        let chunk = match next {
            Ok(Some(chunk)) => chunk,
            Ok(None) => break,
            Err(error) if error.is_timeout() => return Err(HttpError::Timeout),
            Err(error) => return Err(HttpError::Transport(error)),
        };
        let room = cap.saturating_sub(bytes.len());
        if chunk.len() > room {
            bytes.extend_from_slice(&chunk[..room]);
            truncated = true;
            break;
        }
        bytes.extend_from_slice(&chunk);
    }
    if truncated
        && let Err(err) = str::from_utf8(&bytes)
        && err.error_len().is_none()
    {
        bytes.truncate(err.valid_up_to());
    }
    let text = String::from_utf8_lossy(&bytes).into_owned();
    Ok((text, truncated))
}

fn remaining(deadline: Instant) -> Result<Duration, HttpError> {
    let Some(left) = deadline.checked_duration_since(Instant::now()) else {
        return Err(HttpError::Timeout);
    };
    if left.is_zero() {
        return Err(HttpError::Timeout);
    }
    Ok(left)
}

/// Parses an HTTP `Retry-After` header value as either delta seconds or an
/// RFC 2822 / IMF-fixdate timestamp, capped at [`MAX_RETRY_AFTER`].
#[must_use]
pub fn parse_retry_after(header: Option<&HeaderValue>) -> Option<Duration> {
    let raw = header?.to_str().ok()?.trim();
    if let Ok(seconds) = raw.parse::<u64>() {
        return Some(Duration::from_secs(seconds).min(MAX_RETRY_AFTER));
    }
    let target = DateTimeParser::new().parse_timestamp(raw).ok()?;
    let delta = target.duration_since(Timestamp::now());
    if delta.is_negative() {
        return Some(Duration::ZERO);
    }
    let secs = u64::try_from(delta.as_secs()).ok()?;
    Some(Duration::from_secs(secs).min(MAX_RETRY_AFTER))
}

/// Extracts the lowercase media essence (stripping `; charset=...` parameters).
#[must_use]
pub fn media_essence(raw: &str) -> String {
    raw.split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase()
}

/// Classifies a lowercase media essence into [`MediaKind`].
#[must_use]
pub fn classify_media(essence: &str) -> MediaKind {
    match essence {
        "text/markdown" | "text/x-markdown" => MediaKind::Markdown,
        "text/plain" => MediaKind::PlainText,
        "text/html" | "application/xhtml+xml" | "" => MediaKind::Html,
        other
            if other.starts_with("text/")
                || other == "application/json"
                || other == "application/xml"
                || other.ends_with("+json")
                || other.ends_with("+xml") =>
        {
            MediaKind::OtherText
        }
        _ => MediaKind::Binary,
    }
}
