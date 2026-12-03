//! Default-deny SSRF host and IP address guard (`LKP-011`).
//!
//! Rejects URLs targeting loopback, private RFC 1918 / IPv6 ULA, link-local
//! (including cloud metadata endpoints), RFC 6598 shared address space,
//! unspecified, multicast, or broadcast addresses unless explicitly allowed by
//! [`HostPolicy::AllowPrivate`].

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::{error, fmt};

use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use tokio::net::lookup_host;
use url::{Host, Url};

use crate::config::HttpConfig;

/// Policy controlling whether private or loopback targets are permitted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HostPolicy {
    /// Reject loopback, private, link-local, metadata, and other non-public
    /// IP addresses (the safe default for CLI, MCP, and crawl).
    #[default]
    PublicOnly,
    /// Allow private and loopback targets (`http.allow_private_hosts = true`).
    AllowPrivate,
}

impl HostPolicy {
    /// Resolves the [`HostPolicy`] from [`HttpConfig::allow_private_hosts`].
    #[must_use]
    pub const fn from_http(http: &HttpConfig) -> Self {
        if http.allow_private_hosts {
            Self::AllowPrivate
        } else {
            Self::PublicOnly
        }
    }
}

/// Why a URL target was rejected by the SSRF guard.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SsrfError {
    /// Scheme is neither `http` nor `https`.
    InvalidScheme(String),
    /// URL lacks a host component.
    MissingHost,
    /// Host or resolved IP belongs to a non-public address range.
    BlockedHost {
        /// Hostname or literal IP string.
        host: String,
    },
    /// DNS resolution failed for the target host.
    DnsFailed {
        /// Hostname that failed resolution.
        host: String,
        /// Underlying OS message.
        reason: String,
    },
}

impl fmt::Display for SsrfError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidScheme(scheme) => {
                write!(
                    f,
                    "unsupported URL scheme `{scheme}`; expected http or https"
                )
            }
            Self::MissingHost => f.write_str("URL is missing a host"),
            Self::BlockedHost { host } => write!(
                f,
                "blocked non-public host `{host}` (set `http.allow_private_hosts = true` to opt in)"
            ),
            Self::DnsFailed { host, reason } => {
                write!(f, "failed to resolve host `{host}`: {reason}")
            }
        }
    }
}

impl error::Error for SsrfError {}

/// Returns `true` when `ip` is non-public (loopback, private, link-local,
/// cloud metadata, CGNAT, multicast, broadcast, or unspecified).
#[must_use]
pub const fn is_non_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_non_public_v4(v4),
        IpAddr::V6(v6) => is_non_public_v6(v6),
    }
}

const fn is_non_public_v4(v4: Ipv4Addr) -> bool {
    let octets = v4.octets();
    let is_cgnat = octets[0] == 100 && (octets[1] & 0b1100_0000) == 64;
    let is_benchmark = octets[0] == 198 && (octets[1] & 0b1111_1110) == 18;
    let is_reserved = octets[0] >= 240;
    v4.is_loopback()
        || v4.is_private()
        || v4.is_link_local()
        || v4.is_broadcast()
        || v4.is_multicast()
        || v4.is_unspecified()
        || v4.is_documentation()
        || octets[0] == 0
        || is_cgnat
        || is_benchmark
        || is_reserved
}

const fn is_non_public_v6(v6: Ipv6Addr) -> bool {
    if let Some(mapped) = v6.to_ipv4_mapped() {
        return is_non_public_v4(mapped);
    }
    let segs = v6.segments();
    let is_ula = (segs[0] & 0xfe00) == 0xfc00;
    let is_link_local = (segs[0] & 0xffc0) == 0xfe80;
    let is_doc = segs[0] == 0x2001 && segs[1] == 0x0db8;
    v6.is_loopback()
        || v6.is_multicast()
        || v6.is_unspecified()
        || is_ula
        || is_link_local
        || is_doc
}

/// Checks `url` synchronously for scheme and literal/obvious local hostnames
/// (`localhost`, `*.localhost`, literal non-public IPs).
///
/// # Errors
///
/// Returns [`SsrfError`] if the scheme is not HTTP(S) or the host is blocked
/// under [`HostPolicy::PublicOnly`].
pub fn check_url_syntax(url: &Url, policy: HostPolicy) -> Result<(), SsrfError> {
    if !matches!(url.scheme(), "http" | "https") {
        return Err(SsrfError::InvalidScheme(url.scheme().to_owned()));
    }
    let Some(host) = url.host() else {
        return Err(SsrfError::MissingHost);
    };
    if policy == HostPolicy::AllowPrivate {
        return Ok(());
    }
    match host {
        Host::Ipv4(v4) if is_non_public_v4(v4) => Err(SsrfError::BlockedHost {
            host: v4.to_string(),
        }),
        Host::Ipv6(v6) if is_non_public_v6(v6) => Err(SsrfError::BlockedHost {
            host: v6.to_string(),
        }),
        Host::Domain(domain) => {
            let lower = domain.trim_end_matches('.').to_ascii_lowercase();
            if lower == "localhost" || lower.ends_with(".localhost") {
                return Err(SsrfError::BlockedHost {
                    host: domain.to_owned(),
                });
            }
            Ok(())
        }
        Host::Ipv4(_) | Host::Ipv6(_) => Ok(()),
    }
}

/// Validates `url` and resolves its hostname via DNS, rejecting any target
/// whose resolved IP falls in a non-public range under
/// [`HostPolicy::PublicOnly`].
///
/// # Errors
///
/// Returns [`SsrfError`] when the URL scheme is invalid, DNS resolution fails,
/// or any resolved IP is non-public.
pub async fn check_public_url(url: &Url, policy: HostPolicy) -> Result<(), SsrfError> {
    check_url_syntax(url, policy)?;
    if policy == HostPolicy::AllowPrivate {
        return Ok(());
    }
    let domain = match url.host() {
        Some(Host::Domain(domain)) => domain,
        Some(Host::Ipv4(_) | Host::Ipv6(_)) => return Ok(()),
        None => return Err(SsrfError::MissingHost),
    };
    let port = url.port_or_known_default().unwrap_or(443);
    let addrs = lookup_host((domain, port))
        .await
        .map_err(|err| SsrfError::DnsFailed {
            host: domain.to_owned(),
            reason: err.to_string(),
        })?;
    let mut saw_any = false;
    for addr in addrs {
        saw_any = true;
        if is_non_public_ip(addr.ip()) {
            return Err(SsrfError::BlockedHost {
                host: domain.to_owned(),
            });
        }
    }
    if !saw_any {
        return Err(SsrfError::DnsFailed {
            host: domain.to_owned(),
            reason: "host resolved to no addresses".to_owned(),
        });
    }
    Ok(())
}

/// Custom `reqwest` DNS resolver that refuses any hostname resolving to a
/// non-public IP address at connect time, preventing DNS-rebinding and
/// redirect-hop SSRF bypasses.
#[derive(Clone, Copy, Debug, Default)]
pub struct PublicOnlyDnsResolver;

fn box_err(err: SsrfError) -> Box<dyn error::Error + Send + Sync> {
    Box::new(err)
}

fn box_addrs(addrs: Vec<SocketAddr>) -> Addrs {
    Box::new(addrs.into_iter())
}

impl Resolve for PublicOnlyDnsResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name.as_str().to_owned();
        Box::pin(async move {
            let addrs: Vec<_> = lookup_host((host.as_str(), 0))
                .await
                .map_err(|err| {
                    box_err(SsrfError::DnsFailed {
                        host: host.clone(),
                        reason: err.to_string(),
                    })
                })?
                .collect();
            let mut public = Vec::with_capacity(addrs.len());
            for addr in addrs {
                if is_non_public_ip(addr.ip()) {
                    return Err(box_err(SsrfError::BlockedHost { host }));
                }
                public.push(addr);
            }
            if public.is_empty() {
                return Err(box_err(SsrfError::DnsFailed {
                    host,
                    reason: "host resolved to no addresses".to_owned(),
                }));
            }
            Ok(box_addrs(public))
        })
    }
}
