//! Anonymous redirect-following HTTP client with `Accept-Encoding: identity`,
//! bounded streaming reads, split connect/TTFB timeouts, configurable HTTP 429
//! `Retry-After` handling, and conditional `ETag` / `Last-Modified` 304
//! revalidation.

use std::{
    error::Error,
    fmt, str,
    sync::Arc,
    time::{Duration, Instant},
};

use bok::With;
use jiff::{Timestamp, fmt::rfc2822::DateTimeParser};
pub use reqwest::Client as HttpClient;
use reqwest::{
    Client, Response, StatusCode,
    header::{
        ACCEPT, ACCEPT_ENCODING, CONTENT_TYPE, ETAG, HeaderMap, HeaderName, HeaderValue,
        IF_MODIFIED_SINCE, IF_NONE_MATCH, LAST_MODIFIED, RETRY_AFTER,
    },
    redirect::Policy as RedirectPolicy,
};
use serde::{Deserialize, Serialize};
use tokio::time;
use url::Url;

use crate::{
    config::HttpConfig,
    ssrf::{HostPolicy, PublicOnlyDnsResolver, check_url_syntax},
};

/// Default total timeout for a `lookup fetch` run (20 seconds).
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(20);

/// Default time-to-first-byte timeout before failing over (5 seconds).
pub const DEFAULT_TTFB_TIMEOUT: Duration = Duration::from_secs(5);

/// Maximum response body size read into memory (50 MiB).
pub const MAX_BODY_BYTES: usize = 50 * 1024 * 1024;

/// Maximum `Retry-After` delay honoured on an HTTP 429 response (10 seconds).
pub const MAX_RETRY_AFTER: Duration = Duration::from_secs(10);

/// Maximum stored validator header length (`ETag` or `Last-Modified`).
const MAX_VALIDATOR_BYTES: usize = 256;

/// `Accept` header sent by `lookup fetch` step 2.
pub const FETCH_ACCEPT_HEADER: &str = "text/markdown, text/plain;q=0.9, text/html;q=0.8";

/// High-level media category classified from an HTTP `Content-Type` header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MediaClass {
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

/// Conditional HTTP revalidation headers (`ETag` and `Last-Modified`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConditionalHeaders {
    /// Entity tag sent via `If-None-Match`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub etag: Option<String>,
    /// Modification timestamp sent via `If-Modified-Since`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_modified: Option<String>,
}

impl ConditionalHeaders {
    /// Returns `true` when neither `etag` nor `last_modified` is present.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.etag.is_none() && self.last_modified.is_none()
    }
}

/// Parameters controlling one [`get_text_with`] HTTP GET request.
#[derive(Clone, Debug, With)]
pub struct HttpRequestOptions<'a> {
    /// Value sent in the `Accept` request header.
    pub accept: &'a str,
    /// Overall deadline covering headers and streaming body reads.
    pub deadline: Instant,
    /// Maximum wait for initial response headers (`Duration::ZERO` disables
    /// the split cap and uses `deadline`).
    pub ttfb_timeout: Duration,
    /// Maximum body bytes read into memory.
    pub max_body_bytes: usize,
    /// Maximum HTTP 429 `Retry-After` wait before failing fast so paid
    /// fallback can run immediately (`Duration::ZERO` never retries 429).
    pub retry_429_max_wait: Duration,
    /// Optional `ETag` / `Last-Modified` validators for conditional 304 GET.
    pub conditional: Option<&'a ConditionalHeaders>,
}

impl<'a> HttpRequestOptions<'a> {
    /// Creates request options for `accept` and `deadline` with no split TTFB
    /// cap, the default [`MAX_BODY_BYTES`] ceiling, no 429 retries, and no
    /// conditional validators.
    #[must_use]
    pub const fn new(accept: &'a str, deadline: Instant) -> Self {
        Self {
            accept,
            deadline,
            ttfb_timeout: Duration::ZERO,
            max_body_bytes: MAX_BODY_BYTES,
            retry_429_max_wait: Duration::ZERO,
            conditional: None,
        }
    }
}

/// Outcome of a conditional-capable HTTP GET request.
#[derive(Clone, Debug)]
pub enum HttpOutcome {
    /// Upstream answered `304 Not Modified`; reuse the cached body and refresh
    /// validators if updated ones were sent.
    NotModified {
        /// Final URL after any redirects.
        final_url: Url,
        /// Updated validators from the 304 response headers, if present.
        validators: ConditionalHeaders,
    },
    /// Upstream answered with a full 2xx textual payload.
    Payload(HttpPayload),
}

/// Completed HTTP response with bounded body bytes, validators, and truncation
/// status.
#[derive(Clone, Debug)]
pub struct HttpPayload {
    /// Final URL after following any redirects.
    pub final_url: Url,
    /// HTTP status code.
    pub status: StatusCode,
    /// Normalized media essence (for example `text/html`), if present.
    pub mime: String,
    /// Classified media category.
    pub media_class: MediaClass,
    /// UTF-8 response body, truncated cleanly if [`Self::truncated`] is `true`.
    pub body: String,
    /// Whether the body exceeded the byte cap and was truncated.
    pub truncated: bool,
    /// Optional `ETag` header returned by the origin.
    pub etag: Option<String>,
    /// Optional `Last-Modified` header returned by the origin.
    pub last_modified: Option<String>,
}

/// Failure during an HTTP fetch.
#[derive(Debug)]
pub enum HttpError {
    /// Request failed at transport or TLS level.
    Transport(reqwest::Error),
    /// The overall fetch deadline or TTFB cap expired.
    Timeout,
    /// Non-success HTTP status code.
    Status {
        /// Response status code.
        status: StatusCode,
        /// Final URL that answered.
        url: Url,
    },
    /// Binary or document body that requires a paid conversion step.
    UnsupportedMedia {
        /// Reported media type.
        mime: String,
    },
}

impl fmt::Display for HttpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Transport(error) => write!(f, "HTTP request failed: {error}"),
            Self::Timeout => f.write_str("request timed out"),
            Self::Status { status, url } => write!(f, "HTTP {status} from {url}"),
            Self::UnsupportedMedia { mime } => {
                write!(f, "unsupported binary or document content type: {mime}")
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
            | Self::UnsupportedMedia { mime: _ } => None,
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

/// Resolves the effective HTTP `User-Agent` header value from `http`,
/// defaulting to `lookup/<version> (+<repository>)` when `[http].user_agent`
/// is unset or blank.
#[must_use]
pub fn effective_user_agent(http: &HttpConfig) -> String {
    http.user_agent
        .as_deref()
        .map(str::trim)
        .filter(|ua| !ua.is_empty())
        .map_or_else(
            || {
                format!(
                    "lookup/{} (+{})",
                    env!("CARGO_PKG_VERSION"),
                    env!("CARGO_PKG_REPOSITORY")
                )
            },
            str::to_owned,
        )
}

/// Builds a redirect-following HTTP client with a custom `User-Agent` and
/// timeout for unauthenticated public package and documentation registries.
pub(crate) fn build_index_client(
    timeout: Duration,
    user_agent: &str,
) -> Result<Client, reqwest::Error> {
    Client::builder()
        .user_agent(user_agent)
        .timeout(timeout)
        .redirect(RedirectPolicy::limited(5))
        .build()
}

/// Builds a non-redirecting HTTP client with a custom `User-Agent` and timeout
/// for authenticated API calls so credentials never cross origins.
pub(crate) fn build_no_redirect_client(
    timeout: Duration,
    user_agent: &str,
) -> Result<Client, reqwest::Error> {
    Client::builder()
        .user_agent(user_agent)
        .timeout(timeout)
        .redirect(RedirectPolicy::none())
        .build()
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
    let user_agent = effective_user_agent(http);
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
    let options = HttpRequestOptions {
        accept,
        deadline,
        ttfb_timeout: Duration::ZERO,
        max_body_bytes,
        retry_429_max_wait: MAX_RETRY_AFTER,
        conditional: None,
    };
    match get_text_with(client, url, &options).await? {
        HttpOutcome::Payload(payload) => Ok(payload),
        HttpOutcome::NotModified {
            final_url,
            validators: _,
        } => Err(HttpError::Status {
            status: StatusCode::NOT_MODIFIED,
            url: final_url,
        }),
    }
}

/// Performs a GET request honoring split TTFB timeout, configurable fast-429
/// failover (`retry_429_max_wait`), and optional conditional `ETag` /
/// `Last-Modified` 304 revalidation.
///
/// # Errors
///
/// Returns [`HttpError`] on transport, timeout, non-2xx/304 status, or
/// unsupported binary content type.
pub async fn get_text_with(
    client: &Client,
    url: &Url,
    options: &HttpRequestOptions<'_>,
) -> Result<HttpOutcome, HttpError> {
    let response = send_with_429_retry(client, url, options).await?;
    let final_url = response.url().clone();
    let status = response.status();
    let validators = extract_validators(response.headers());
    if status == StatusCode::NOT_MODIFIED {
        return Ok(HttpOutcome::NotModified {
            final_url,
            validators,
        });
    }
    status
        .is_success()
        .then_some(())
        .ok_or_else(|| HttpError::Status {
            status,
            url: final_url.clone(),
        })?;
    let mime = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map_or_default(media_essence);
    let media_class = classify_media(&mime);
    (media_class != MediaClass::Binary)
        .then_some(())
        .ok_or_else(|| HttpError::UnsupportedMedia { mime: mime.clone() })?;
    let (body, truncated) =
        read_bounded_utf8(response, options.deadline, options.max_body_bytes).await?;
    Ok(HttpOutcome::Payload(HttpPayload {
        final_url,
        status,
        mime,
        media_class,
        body,
        truncated,
        etag: validators.etag,
        last_modified: validators.last_modified,
    }))
}

async fn send_with_429_retry(
    client: &Client,
    url: &Url,
    options: &HttpRequestOptions<'_>,
) -> Result<Response, HttpError> {
    let first = send_once(client, url, options).await?;
    let max_wait = options.retry_429_max_wait.min(MAX_RETRY_AFTER);
    let retry_delay = (first.status() == StatusCode::TOO_MANY_REQUESTS && !max_wait.is_zero())
        .then(|| {
            parse_retry_after_raw(first.headers().get(RETRY_AFTER))
                .unwrap_or(Duration::from_secs(1))
        })
        .filter(|delay| *delay <= max_wait);
    match retry_delay {
        None => Ok(first),
        Some(delay) => {
            let left = remaining(options.deadline)?;
            (delay < left).then_some(()).ok_or(HttpError::Timeout)?;
            time::sleep(delay).await;
            send_once(client, url, options).await
        }
    }
}

async fn send_once(
    client: &Client,
    url: &Url,
    options: &HttpRequestOptions<'_>,
) -> Result<Response, HttpError> {
    let left = remaining(options.deadline)?;
    let header_budget = if options.ttfb_timeout.is_zero() {
        left
    } else {
        left.min(options.ttfb_timeout)
    };
    let mut request = client
        .get(url.clone())
        .header(ACCEPT, options.accept)
        .header(ACCEPT_ENCODING, "identity")
        .timeout(left);
    if let Some(cond) = options.conditional {
        if let Some(etag) = cond.etag.as_deref() {
            request = request.header(IF_NONE_MATCH, etag);
        }
        if let Some(last_modified) = cond.last_modified.as_deref() {
            request = request.header(IF_MODIFIED_SINCE, last_modified);
        }
    }
    let response = time::timeout(header_budget, request.send())
        .await
        .map_err(|_elapsed| HttpError::Timeout)?;
    match response {
        Ok(res) => Ok(res),
        Err(error) if error.is_timeout() => Err(HttpError::Timeout),
        Err(error) => Err(HttpError::Transport(error)),
    }
}

fn extract_validators(headers: &HeaderMap) -> ConditionalHeaders {
    ConditionalHeaders {
        etag: bounded_header(headers, &ETAG),
        last_modified: bounded_header(headers, &LAST_MODIFIED),
    }
}

fn bounded_header(headers: &HeaderMap, name: &HeaderName) -> Option<String> {
    let raw = headers.get(name)?.to_str().ok()?.trim();
    (!raw.is_empty() && raw.len() <= MAX_VALIDATOR_BYTES).then(|| raw.to_owned())
}

pub(crate) async fn read_bounded_bytes(
    mut response: Response,
    deadline: Instant,
    cap: usize,
) -> Result<(Vec<u8>, bool), HttpError> {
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
        if let Some(head) = chunk.get(..room)
            && chunk.len() > room
        {
            bytes.extend_from_slice(head);
            truncated = true;
            break;
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok((bytes, truncated))
}

pub(crate) async fn read_bounded_utf8(
    response: Response,
    deadline: Instant,
    cap: usize,
) -> Result<(String, bool), HttpError> {
    let (mut bytes, truncated) = read_bounded_bytes(response, deadline, cap).await?;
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
/// RFC 2822 / IMF-fixdate timestamp without capping it.
#[must_use]
pub fn parse_retry_after_raw(header: Option<&HeaderValue>) -> Option<Duration> {
    let raw = header?.to_str().ok()?.trim();
    if let Ok(seconds) = raw.parse::<u64>() {
        return Some(Duration::from_secs(seconds));
    }
    let target = DateTimeParser::new().parse_timestamp(raw).ok()?;
    let delta = target.duration_since(Timestamp::now());
    if delta.is_negative() {
        return Some(Duration::ZERO);
    }
    let secs = u64::try_from(delta.as_secs()).ok()?;
    Some(Duration::from_secs(secs))
}

/// Parses an HTTP `Retry-After` header value as either delta seconds or an
/// RFC 2822 / IMF-fixdate timestamp, capped at [`MAX_RETRY_AFTER`].
#[must_use]
pub fn parse_retry_after(header: Option<&HeaderValue>) -> Option<Duration> {
    parse_retry_after_raw(header).map(|delay| delay.min(MAX_RETRY_AFTER))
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

/// Classifies a lowercase media essence into [`MediaClass`].
#[must_use]
pub fn classify_media(essence: &str) -> MediaClass {
    match essence {
        "text/markdown" | "text/x-markdown" => MediaClass::Markdown,
        "text/plain" => MediaClass::PlainText,
        "text/html" | "application/xhtml+xml" | "" => MediaClass::Html,
        other
            if other.starts_with("text/")
                || other == "application/json"
                || other == "application/xml"
                || other.ends_with("+json")
                || other.ends_with("+xml") =>
        {
            MediaClass::OtherText
        }
        _ => MediaClass::Binary,
    }
}
