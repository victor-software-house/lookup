//! Integration tests for `lookup-core`: pure Rust SDK `LookupClient` builder,
//! SSRF default-deny host validation, and opt-in `allow_private_hosts`.

#![expect(
    clippy::unwrap_used,
    reason = "integration test helpers panic on setup failure like tests do"
)]

mod alexandria_and_filters;
mod code_search;
mod common;
mod credentials;
mod daemon;
mod decisions;
mod decisions_serde;
mod dev_indexes;
mod fast_fallback;
mod firecrawl_search;
mod github_auth;
mod kody_fixes;
mod map_crawl;
mod parallel_findall_glab;
mod provider_parity;
mod research_and_parallel;
mod sites;

use std::{
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    sync::Arc,
};

use indoc::indoc;
use insta::assert_snapshot;
use lookup_core::{
    client::{FetchCallOptions, LookupClient},
    config::{
        AnswerProvider, Config, ConfigError, DecideProvider, ExaSearchMode, HttpConfig,
        PaidFetchProvider, ParallelSearchMode, SearchProvider, parse_config,
    },
    credentials::ProviderKey,
    ssrf::{
        HostPolicy, PublicOnlyDnsResolver, SsrfError, check_public_url, check_url_syntax,
        is_non_public_ip,
    },
};
use reqwest::Client;
use rstest::rstest;
use url::Url;
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{method, path},
};

#[rstest]
#[case::v4_localhost(IpAddr::V4(Ipv4Addr::LOCALHOST))]
#[case::v4_zero(IpAddr::V4(Ipv4Addr::new(0, 1, 2, 3)))]
#[case::v4_private_10(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1)))]
#[case::v4_private_172(IpAddr::V4(Ipv4Addr::new(172, 16, 0, 1)))]
#[case::v4_private_192(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 1)))]
#[case::v4_link_local(IpAddr::V4(Ipv4Addr::new(169, 254, 169, 254)))]
#[case::v4_cgnat(IpAddr::V4(Ipv4Addr::new(100, 64, 0, 1)))]
#[case::v4_benchmark(IpAddr::V4(Ipv4Addr::new(198, 18, 0, 1)))]
#[case::v4_doc(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1)))]
#[case::v4_multicast(IpAddr::V4(Ipv4Addr::new(224, 0, 0, 1)))]
#[case::v4_reserved(IpAddr::V4(Ipv4Addr::new(240, 0, 0, 1)))]
#[case::v4_broadcast(IpAddr::V4(Ipv4Addr::BROADCAST))]
#[case::v4_unspecified(IpAddr::V4(Ipv4Addr::UNSPECIFIED))]
#[case::v6_localhost(IpAddr::V6(Ipv6Addr::LOCALHOST))]
#[case::v6_unspecified(IpAddr::V6(Ipv6Addr::UNSPECIFIED))]
#[case::v6_multicast(IpAddr::V6("ff02::1".parse().unwrap()))]
#[case::v6_doc(IpAddr::V6("2001:db8::1".parse().unwrap()))]
#[case::v6_link_local(IpAddr::V6("fe80::1".parse().unwrap()))]
#[case::v6_unique_local(IpAddr::V6("fc00::1".parse().unwrap()))]
#[case::v6_mapped_loopback(IpAddr::V6("::ffff:127.0.0.1".parse().unwrap()))]
#[case::v6_mapped_private(IpAddr::V6(Ipv4Addr::new(10, 0, 0, 1).to_ipv6_mapped()))]
fn ssrf_ip_classifier_blocks_loopback_private_link_local_metadata_and_cgnat(
    #[case] blocked: IpAddr,
) {
    assert!(is_non_public_ip(blocked), "expected blocked IP: {blocked}");
}

#[rstest]
#[case::v4_public(IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34)))]
#[case::v6_mapped_public(IpAddr::V6(Ipv4Addr::new(93, 184, 216, 34).to_ipv6_mapped()))]
#[case::v6_public(IpAddr::V6("2606:2800:220:1:248:1893:25c8:1946".parse().unwrap()))]
fn ssrf_ip_classifier_allows_public_ips(#[case] public_ip: IpAddr) {
    assert!(
        !is_non_public_ip(public_ip),
        "expected public IP: {public_ip}"
    );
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

    let public_v4 = Url::parse(&format!("http://{}/", Ipv4Addr::new(93, 184, 216, 34))).unwrap();
    check_url_syntax(&public_v4, HostPolicy::PublicOnly).unwrap();
    let public_domain = Url::parse("https://docs.example.test/guide").unwrap();
    check_url_syntax(&public_domain, HostPolicy::PublicOnly).unwrap();
}

#[rstest]
#[case::root("http://localhost/")]
#[case::sub_dot("https://api.localhost./v1")]
fn ssrf_syntax_policy_blocks_localhost_names(#[case] local_name: &str) {
    let parsed = Url::parse(local_name).unwrap();
    assert!(matches!(
        check_url_syntax(&parsed, HostPolicy::PublicOnly),
        Err(SsrfError::BlockedHost { host: _ })
    ));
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
    let local_client = LookupClient::builder()
        .config(Config::default().with_http(HttpConfig::with_allow_private_hosts))
        .cache_root(dir.path().to_path_buf())
        .build()
        .unwrap();
    let hit = local_client
        .fetch(&target, FetchCallOptions::default())
        .await
        .unwrap();
    assert_eq!(hit.method, "direct-markdown");
    assert_eq!(hit.body, body);

    let uncached_client = LookupClient::builder()
        .config(Config::default().with_http(HttpConfig::with_allow_private_hosts))
        .without_cache()
        .build()
        .unwrap();
    let uncached_hit = uncached_client
        .fetch(&target, FetchCallOptions::default())
        .await
        .unwrap();
    assert_eq!(uncached_hit.method, "direct-markdown");
    assert_eq!(uncached_hit.body, body);
}

#[rstest]
#[case::zero_long_context("decide.long_context_bytes = 0", "decide.long_context_bytes")]
#[case::inverted_noul_band(
    "decide = { noul_unsettled_low = 0.7, noul_unsettled_high = 0.5 }",
    "decide.noul_unsettled_low"
)]
#[case::confidence_above_one("decide.min_confidence = 1.5", "decide.min_confidence")]
#[case::zero_exa_dilution("decide.exa_dilution_limit = 0", "decide.exa_dilution_limit")]
#[case::blank_typesafe_model(r#"decide.typesafe_model = "   ""#, "decide.typesafe_model")]
fn parse_config_rejects_invalid_decide_limits(#[case] toml_text: &str, #[case] expected_key: &str) {
    let err = parse_config(toml_text).unwrap_err();
    let key = match err {
        ConfigError::Invalid { key, message: _ } => Some(key),
        ConfigError::Io { path: _, source: _ } | ConfigError::Parse(_) => None,
    };
    assert_eq!(key, Some(expected_key), "unexpected error: {err:?}");
}

#[test]
fn enum_from_str_trims_case_insensitively_and_formats_errors() {
    assert_eq!(
        "  ExA ".parse::<PaidFetchProvider>().unwrap(),
        PaidFetchProvider::Exa
    );
    assert_eq!(
        " DuckDuckGo ".parse::<SearchProvider>().unwrap(),
        SearchProvider::DuckDuckGo
    );
    assert_eq!(
        " Perplexity ".parse::<AnswerProvider>().unwrap(),
        AnswerProvider::Perplexity
    );
    assert_eq!(
        " TYPESAFE ".parse::<DecideProvider>().unwrap(),
        DecideProvider::Typesafe
    );
    assert_eq!(
        " Deep ".parse::<ExaSearchMode>().unwrap(),
        ExaSearchMode::Deep
    );
    assert_eq!(
        " Advanced ".parse::<ParallelSearchMode>().unwrap(),
        ParallelSearchMode::Advanced
    );
    assert_eq!(
        " Parallel ".parse::<ProviderKey>().unwrap(),
        ProviderKey::Parallel
    );
    assert_eq!(
        " GitHub ".parse::<ProviderKey>().unwrap(),
        ProviderKey::GitHub
    );

    let errors = [
        "  Bogus "
            .parse::<PaidFetchProvider>()
            .unwrap_err()
            .to_string(),
        "  Bogus "
            .parse::<SearchProvider>()
            .unwrap_err()
            .to_string(),
        "  Bogus "
            .parse::<AnswerProvider>()
            .unwrap_err()
            .to_string(),
        "  Bogus "
            .parse::<DecideProvider>()
            .unwrap_err()
            .to_string(),
        "  Bogus ".parse::<ExaSearchMode>().unwrap_err().to_string(),
        "  Bogus "
            .parse::<ParallelSearchMode>()
            .unwrap_err()
            .to_string(),
        "  Bogus ".parse::<ProviderKey>().unwrap_err(),
    ]
    .join("\n");
    assert_snapshot!(errors, @"
    unknown fetch provider `bogus` (expected one of: exa, perplexity, firecrawl, parallel)
    unknown search provider `bogus` (expected one of: exa, perplexity, parallel, firecrawl, duckduckgo)
    unknown answer provider `bogus` (expected one of: perplexity, exa, parallel)
    unknown decide provider `bogus` (expected one of: typesafe, perplexity, parallel)
    unknown exa.search provider `bogus` (expected one of: instant, fast, lite, auto, deep-lite, deep, deep-reasoning)
    unknown parallel.search provider `bogus` (expected one of: turbo, fast, basic, advanced)
    unknown provider `bogus` (expected one of: exa, perplexity, firecrawl, typesafe, parallel, github, sourcegraph, gitlab, context7)
    ");
}
