//! Integration tests for `lookup-core`: pure Rust SDK `LookupClient` builder,
//! SSRF default-deny host validation, and opt-in `allow_private_hosts`.

#![expect(
    clippy::unwrap_used,
    reason = "integration test helpers panic on setup failure like tests do"
)]

mod common;
mod credentials;
mod daemon;
mod decisions;
mod decisions_serde;
mod fast_fallback;
mod map_crawl;
mod sites;

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::Arc;

use indoc::indoc;
use lookup_core::client::{FetchCallOptions, LookupClient};
use lookup_core::config::{Config, HttpConfig};
use lookup_core::ssrf::{
    HostPolicy, PublicOnlyDnsResolver, SsrfError, check_public_url, check_url_syntax,
    is_non_public_ip,
};
use reqwest::Client;
use url::Url;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

#[test]
fn ssrf_ip_classifier_blocks_loopback_private_link_local_metadata_and_cgnat() {
    for blocked in [
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        IpAddr::V4(Ipv4Addr::new(0, 1, 2, 3)),
        IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1)),
        IpAddr::V4(Ipv4Addr::new(172, 16, 0, 1)),
        IpAddr::V4(Ipv4Addr::new(192, 168, 1, 1)),
        IpAddr::V4(Ipv4Addr::new(169, 254, 169, 254)),
        IpAddr::V4(Ipv4Addr::new(100, 64, 0, 1)),
        IpAddr::V4(Ipv4Addr::new(198, 18, 0, 1)),
        IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1)),
        IpAddr::V4(Ipv4Addr::new(224, 0, 0, 1)),
        IpAddr::V4(Ipv4Addr::new(240, 0, 0, 1)),
        IpAddr::V4(Ipv4Addr::BROADCAST),
        IpAddr::V4(Ipv4Addr::UNSPECIFIED),
        IpAddr::V6(Ipv6Addr::LOCALHOST),
        IpAddr::V6(Ipv6Addr::UNSPECIFIED),
        IpAddr::V6("ff02::1".parse().unwrap()),
        IpAddr::V6("2001:db8::1".parse().unwrap()),
        IpAddr::V6("fe80::1".parse().unwrap()),
        IpAddr::V6("fc00::1".parse().unwrap()),
        IpAddr::V6("::ffff:127.0.0.1".parse().unwrap()),
        IpAddr::V6(Ipv4Addr::new(10, 0, 0, 1).to_ipv6_mapped()),
    ] {
        assert!(is_non_public_ip(blocked), "expected blocked IP: {blocked}");
    }
    assert!(!is_non_public_ip(IpAddr::V4(Ipv4Addr::new(
        93, 184, 216, 34
    ))));
    assert!(!is_non_public_ip(IpAddr::V6(
        Ipv4Addr::new(93, 184, 216, 34).to_ipv6_mapped()
    )));
    assert!(!is_non_public_ip(IpAddr::V6(
        "2606:2800:220:1:248:1893:25c8:1946".parse().unwrap()
    )));
}

#[test]
fn ssrf_syntax_policy_and_error_display_cover_all_variants() {
    let default_http = HttpConfig::default();
    assert_eq!(HostPolicy::from_http(&default_http), HostPolicy::PublicOnly);
    let private_http = HttpConfig {
        allow_private_hosts: true,
        ..HttpConfig::default()
    };
    assert_eq!(
        HostPolicy::from_http(&private_http),
        HostPolicy::AllowPrivate
    );

    assert_eq!(
        SsrfError::InvalidScheme("ftp".to_owned()).to_string(),
        "unsupported URL scheme `ftp`; expected http or https"
    );
    assert_eq!(SsrfError::MissingHost.to_string(), "URL is missing a host");
    assert_eq!(
        SsrfError::BlockedHost {
            host: "localhost".to_owned(),
        }
        .to_string(),
        "blocked non-public host `localhost` (set `http.allow_private_hosts = true` to opt in)"
    );
    assert_eq!(
        SsrfError::DnsFailed {
            host: "missing.invalid".to_owned(),
            reason: "no records".to_owned(),
        }
        .to_string(),
        "failed to resolve host `missing.invalid`: no records"
    );

    let ftp = Url::parse("ftp://docs.example.test/file").unwrap();
    assert!(matches!(
        check_url_syntax(&ftp, HostPolicy::AllowPrivate),
        Err(SsrfError::InvalidScheme(_))
    ));

    let loopback_url = Url::parse("http://127.0.0.1:8080/").unwrap();
    check_url_syntax(&loopback_url, HostPolicy::AllowPrivate).unwrap();
    assert!(matches!(
        check_url_syntax(&loopback_url, HostPolicy::PublicOnly),
        Err(SsrfError::BlockedHost { host: _ })
    ));

    let v6_loopback = Url::parse("http://[::1]/").unwrap();
    assert!(matches!(
        check_url_syntax(&v6_loopback, HostPolicy::PublicOnly),
        Err(SsrfError::BlockedHost { host: _ })
    ));

    for local_name in ["http://localhost/", "https://api.localhost./v1"] {
        let parsed = Url::parse(local_name).unwrap();
        assert!(matches!(
            check_url_syntax(&parsed, HostPolicy::PublicOnly),
            Err(SsrfError::BlockedHost { host: _ })
        ));
    }

    let public_v4 = Url::parse(&format!("http://{}/", Ipv4Addr::new(93, 184, 216, 34))).unwrap();
    check_url_syntax(&public_v4, HostPolicy::PublicOnly).unwrap();
    let public_domain = Url::parse("https://docs.example.test/guide").unwrap();
    check_url_syntax(&public_domain, HostPolicy::PublicOnly).unwrap();
}

#[tokio::test]
async fn ssrf_public_url_and_dns_resolver_reject_invalid_domains_and_local_hosts() {
    let allow_url = Url::parse("http://127.0.0.1:9/").unwrap();
    check_public_url(&allow_url, HostPolicy::AllowPrivate)
        .await
        .unwrap();

    let invalid_domain = Url::parse("https://nonexistent.invalid/").unwrap();
    assert!(matches!(
        check_public_url(&invalid_domain, HostPolicy::PublicOnly).await,
        Err(SsrfError::DnsFailed { host: _, reason: _ })
    ));

    let guarded_client = Client::builder()
        .dns_resolver(Arc::new(PublicOnlyDnsResolver))
        .build()
        .unwrap();
    let local_err = guarded_client
        .get("http://localhost:9/")
        .send()
        .await
        .unwrap_err();
    assert!(local_err.is_connect());

    let dns_err = guarded_client
        .get("https://nonexistent.invalid/")
        .send()
        .await
        .unwrap_err();
    assert!(dns_err.is_connect());
}

#[tokio::test]
async fn lookup_client_rejects_private_hosts_by_default_and_allows_opt_in() {
    let server = MockServer::start().await;
    let body = indoc! {"
        # Core SDK

        Fetched through lookup_core::LookupClient with zero CLI or MCP dependencies.
    "};
    Mock::given(method("GET"))
        .and(path("/sdk"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(body.as_bytes().to_vec(), "text/markdown"),
        )
        .mount(&server)
        .await;

    let target = format!("{}/sdk", server.uri());
    let metadata_url = Url::parse("http://169.254.169.254/latest/meta-data/").unwrap();
    assert!(matches!(
        check_public_url(&metadata_url, HostPolicy::PublicOnly).await,
        Err(SsrfError::BlockedHost { host: _ })
    ));
    let public_ipv6 = Url::parse("https://[2606:2800:220:1:248:1893:25c8:1946]/").unwrap();
    check_public_url(&public_ipv6, HostPolicy::PublicOnly)
        .await
        .unwrap();

    // Default config blocks loopback targets.
    let strict_client = LookupClient::builder().without_cache().build().unwrap();
    let blocked = strict_client
        .fetch(&target, FetchCallOptions::default())
        .await
        .unwrap_err();
    assert!(blocked.to_string().contains("blocked non-public host"));

    // Opt-in `http.allow_private_hosts = true` permits the local test server.
    let dir = common::temp_dir();
    let mut cfg = Config::default();
    cfg.http.allow_private_hosts = true;
    let local_client = LookupClient::builder()
        .config(cfg)
        .cache_root(dir.path().to_path_buf())
        .build()
        .unwrap();
    let hit = local_client
        .fetch(&target, FetchCallOptions::default())
        .await
        .unwrap();
    assert_eq!(hit.method, "direct-markdown");
    assert_eq!(hit.body, body);
}
