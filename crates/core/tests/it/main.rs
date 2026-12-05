//! Integration tests for `lookup-core`: pure Rust SDK `LookupClient` builder,
//! SSRF default-deny host validation, and opt-in `allow_private_hosts`.

#![expect(
    clippy::unwrap_used,
    reason = "integration test helpers panic on setup failure like tests do"
)]

mod common;
mod credentials;
mod decisions;
mod fast_fallback;
mod map_crawl;
mod sites;

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use indoc::indoc;
use lookup_core::client::{FetchCallOptions, LookupClient};
use lookup_core::config::Config;
use lookup_core::ssrf::{HostPolicy, SsrfError, check_public_url, is_non_public_ip};
use url::Url;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

#[test]
fn ssrf_ip_classifier_blocks_loopback_private_link_local_metadata_and_cgnat() {
    for blocked in [
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1)),
        IpAddr::V4(Ipv4Addr::new(172, 16, 0, 1)),
        IpAddr::V4(Ipv4Addr::new(192, 168, 1, 1)),
        IpAddr::V4(Ipv4Addr::new(169, 254, 169, 254)),
        IpAddr::V4(Ipv4Addr::new(100, 64, 0, 1)),
        IpAddr::V4(Ipv4Addr::UNSPECIFIED),
        IpAddr::V6(Ipv6Addr::LOCALHOST),
        IpAddr::V6("fe80::1".parse().unwrap()),
        IpAddr::V6("fc00::1".parse().unwrap()),
        IpAddr::V6("::ffff:127.0.0.1".parse().unwrap()),
    ] {
        assert!(is_non_public_ip(blocked), "expected blocked IP: {blocked}");
    }
    assert!(!is_non_public_ip(IpAddr::V4(Ipv4Addr::new(
        93, 184, 216, 34
    ))));
    assert!(!is_non_public_ip(IpAddr::V6(
        "2606:2800:220:1:248:1893:25c8:1946".parse().unwrap()
    )));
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
