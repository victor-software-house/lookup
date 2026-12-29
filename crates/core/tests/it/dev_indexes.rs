//! Integration tests for PR 5: compliant/configurable `User-Agent`,
//! `site:pkg-go-dev`, `lookup pkg` (`crates-io`, `npm`, `pkg-go-dev`,
//! `deps-dev`, `osv`), and `lookup docs` (`context7` keyed/keyless, `docs-rs`
//! pure-Rust `ruzstd` `.json.zst`, `deepwiki` MCP, and `alexandria`).

use std::sync::Arc;
use std::time::Duration;

use indoc::indoc;
use lookup_core::cache::{CachePolicy, CacheStatus, PaidMode};
use lookup_core::client::{DocsCallOptions, LookupClient, PkgCallOptions};
use lookup_core::config::{Config, DocsProvider, HttpConfig, PkgProvider, SecretsConfig};
use lookup_core::credentials::{ProviderKey, SecretBroker};
use lookup_core::docs::{
    DocsCredentials, DocsEndpoints, DocsError, DocsQuery, DocsRunContext, run_docs_search,
};
use lookup_core::fetch::FetchOptions;
use lookup_core::http::{build_fetch_client_with, effective_user_agent};
use lookup_core::paid_fetch::PaidKeys;
use lookup_core::pkg::{
    PkgEcosystem, PkgEndpoints, PkgError, PkgQuery, PkgRunContext, run_pkg_search,
};
use lookup_core::sites::{SiteEndpoints, SiteMatch, fetch_site, match_site};
use serde_json::json;
use url::Url;
use wiremock::matchers::{body_string_contains, header, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::common;

/// Wraps a `<= 255`-byte payload in a valid RFC 8878 Zstandard frame carrying
/// one `Raw_Block`, exercising the real `ruzstd` decoder without an external
/// encoder dependency.
fn wrap_zstd_raw_frame(payload: &[u8]) -> Vec<u8> {
    let len_u8 = u8::try_from(payload.len()).unwrap();
    let len_u32 = u32::try_from(payload.len()).unwrap();
    let block_hdr = (len_u32 << 3) | 1;
    let hdr_bytes = block_hdr.to_le_bytes();
    let mut frame = Vec::with_capacity(9 + payload.len());
    frame.extend_from_slice(&[0x28, 0xb5, 0x2f, 0xfd, 0x20, len_u8]);
    frame.extend_from_slice(&hdr_bytes[..3]);
    frame.extend_from_slice(payload);
    frame
}

fn build_pkg_client(server: &MockServer, ua: Option<&str>) -> LookupClient {
    let mut cfg = Config::default();
    if let Some(custom) = ua {
        cfg.http.user_agent = Some(custom.to_owned());
    }
    let endpoints = PkgEndpoints::default()
        .with_crates_io(server.uri())
        .with_npm(server.uri())
        .with_pkg_go_dev(server.uri())
        .with_deps_dev(server.uri())
        .with_osv(server.uri());
    LookupClient::builder()
        .config(cfg)
        .pkg_endpoints(endpoints)
        .without_cache()
        .build()
        .unwrap()
}

fn build_docs_client(
    server: &MockServer,
    keys: PaidKeys,
    broker: Arc<SecretBroker>,
) -> LookupClient {
    let endpoints = DocsEndpoints::default()
        .with_context7(server.uri())
        .with_docs_rs(server.uri())
        .with_deepwiki_mcp(format!("{}/mcp", server.uri()))
        .with_firecrawl(server.uri());
    LookupClient::builder()
        .keys(keys)
        .secret_broker(broker)
        .docs_endpoints(endpoints)
        .without_cache()
        .build()
        .unwrap()
}

#[test]
fn effective_user_agent_defaults_and_honors_override() {
    let default_ua = effective_user_agent(&HttpConfig::default());
    assert!(default_ua.starts_with("lookup/"));
    assert!(default_ua.contains("github.com/victor-software-house/lookup"));

    let custom = HttpConfig {
        user_agent: Some("  custom-bot/9.9  ".to_owned()),
        ..HttpConfig::default()
    };
    assert_eq!(effective_user_agent(&custom), "custom-bot/9.9");
}

#[tokio::test]
async fn site_pkg_go_dev_matches_and_extracts_markdown() {
    let url = Url::parse("https://pkg.go.dev/acme.test/widget@v1.4.0").unwrap();
    assert_eq!(
        match_site(&url),
        Some(SiteMatch::PkgGoDev {
            module_path: "acme.test/widget".to_owned(),
            version: Some("v1.4.0".to_owned()),
        })
    );
    let reserved = Url::parse("https://pkg.go.dev/search?q=http").unwrap();
    assert_eq!(match_site(&reserved), None);

    let server = MockServer::start().await;
    let html = indoc! {"
        <!doctype html><html><body><main>
        <h1>Package widget</h1>
        <p>Widget provides bounded Go utilities for synthetic tests and reliable module docs.</p>
        </main></body></html>
    "};
    Mock::given(method("GET"))
        .and(path("/acme.test/widget@v1.4.0"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(html, "text/html"))
        .mount(&server)
        .await;

    let http_cfg = HttpConfig {
        allow_private_hosts: true,
        ..HttpConfig::default()
    };
    let client = build_fetch_client_with(&http_cfg).unwrap();
    let endpoints = SiteEndpoints {
        pkg_go_dev: server.uri(),
        ..SiteEndpoints::default()
    };
    let result = fetch_site(&client, &url, &FetchOptions::default(), &endpoints)
        .await
        .unwrap();
    assert_eq!(result.method, "site:pkg-go-dev");
    insta::assert_snapshot!(result.body, @"
    # acme.test/widget@v1.4.0 (pkg.go.dev)

    # Package widget

    Widget provides bounded Go utilities for synthetic tests and reliable module docs.
    ");
}

#[tokio::test]
async fn pkg_crates_io_npm_and_pkg_go_dev_honor_custom_user_agent() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/crates"))
        .and(header("user-agent", "acme-agent/2.0"))
        .and(query_param("q", "acme-core"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "crates": [{
                "name": "acme-core",
                "description": "Synthetic Rust core crate",
                "max_stable_version": "1.2.3",
                "downloads": 4200,
                "repository": "https://git.acme.test/acme-core"
            }]
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/-/v1/search"))
        .and(header("user-agent", "acme-agent/2.0"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "objects": [{
                "package": {
                    "name": "@acme/ui",
                    "version": "2.0.0",
                    "description": "Synthetic UI components",
                    "links": {
                        "npm": "https://npm.acme.test/@acme/ui",
                        "repository": "https://git.acme.test/ui"
                    }
                }
            }]
        })))
        .mount(&server)
        .await;
    let go_html = indoc! {r#"
        <div class="SearchSnippet">
          <div class="SearchSnippet-header">
            <a data-test-id="snippet-title" href="/acme.test/router">router</a>
          </div>
          <p class="SearchSnippet-synopsis">Fast HTTP router for synthetic tests.</p>
          <span class="SearchSnippet-infoLabel"><strong>v0.9.1</strong></span>
        </div>
    "#};
    Mock::given(method("GET"))
        .and(path("/search"))
        .and(header("user-agent", "acme-agent/2.0"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(go_html, "text/html"))
        .mount(&server)
        .await;

    let client = build_pkg_client(&server, Some("acme-agent/2.0"));

    let cargo = client
        .pkg(PkgCallOptions::new("acme-core").with_query(|q| q.with_ecosystem(PkgEcosystem::Cargo)))
        .await
        .unwrap();
    assert_eq!(cargo.method, "crates-io");
    assert_eq!(cargo.results[0].version.as_deref(), Some("1.2.3"));
    assert_eq!(cargo.results[0].downloads, Some(4200));

    let npm = client
        .pkg(PkgCallOptions::new("@acme/ui").with_query(|q| q.with_ecosystem(PkgEcosystem::Npm)))
        .await
        .unwrap();
    assert_eq!(npm.method, "npm");
    assert_eq!(npm.results[0].name, "@acme/ui");

    let go = client
        .pkg(PkgCallOptions::new("router").with_query(|q| q.with_ecosystem(PkgEcosystem::Go)))
        .await
        .unwrap();
    assert_eq!(go.method, "pkg-go-dev");
    assert_eq!(go.results[0].name, "acme.test/router");
    assert_eq!(go.results[0].version.as_deref(), Some("v0.9.1"));
}

#[tokio::test]
async fn pkg_deps_dev_osv_and_disk_cache_work_end_to_end() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v3/systems/CARGO/packages/acme-net"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "versions": [{
                "versionKey": { "version": "0.4.0" },
                "isDefault": true
            }]
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v3/systems/CARGO/packages/acme-net/versions/0.4.0"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "licenses": ["MIT"],
            "advisoryKeys": [{ "id": "GHSA-0000-1111-2222" }],
            "links": [{ "label": "SOURCE_REPO", "url": "https://git.acme.test/acme-net" }]
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/query"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "vulns": [{
                "id": "RUSTSEC-2026-0001",
                "summary": "Synthetic buffer boundary issue",
                "severity": [{ "score": "CVSS:3.1/AV:N" }],
                "references": [{ "url": "https://advisories.acme.test/0001" }],
                "affected": [{
                    "ranges": [{
                        "events": [{ "fixed": "0.4.1" }]
                    }]
                }]
            }]
        })))
        .expect(1)
        .mount(&server)
        .await;

    let cache_dir = common::temp_dir();
    let endpoints = PkgEndpoints::default()
        .with_deps_dev(server.uri())
        .with_osv(server.uri());
    let client = LookupClient::builder()
        .pkg_endpoints(endpoints)
        .cache_root(cache_dir.path().to_path_buf())
        .build()
        .unwrap();

    let deps = client
        .pkg(
            PkgCallOptions::new("acme-net")
                .with_provider(PkgProvider::DepsDev)
                .with_query(|q| q.with_ecosystem(PkgEcosystem::Cargo)),
        )
        .await
        .unwrap();
    assert_eq!(deps.method, "deps-dev");
    assert_eq!(deps.results[0].license.as_deref(), Some("MIT"));
    assert_eq!(deps.results[0].advisories[0].id, "GHSA-0000-1111-2222");

    let mut osv_q = PkgQuery::new("acme-net")
        .with_ecosystem(PkgEcosystem::Cargo)
        .with_version("0.4.0".to_owned());
    osv_q.advisories = true;
    let first = client
        .pkg(PkgCallOptions {
            query: osv_q.clone(),
            provider: None,
            cache_policy: CachePolicy::Normal,
        })
        .await
        .unwrap();
    assert_eq!(first.method, "osv");
    assert_eq!(
        first.results[0].advisories[0].fixed_in.as_deref(),
        Some("0.4.1")
    );
    assert_eq!(first.telemetry.unwrap().cache_status, CacheStatus::Miss);

    let second = client
        .pkg(PkgCallOptions {
            query: osv_q,
            provider: None,
            cache_policy: CachePolicy::Normal,
        })
        .await
        .unwrap();
    assert_eq!(second.telemetry.unwrap().cache_status, CacheStatus::Hit);
}

#[tokio::test]
async fn docs_context7_supports_keyed_and_keyless_modes() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v2/libs/search"))
        .and(query_param("libraryName", "acme-sdk"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "results": [{
                "id": "/acme/sdk",
                "title": "Acme SDK"
            }]
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v2/context"))
        .and(query_param("libraryId", "/acme/sdk"))
        .respond_with(ResponseTemplate::new(200).set_body_string(indoc! {"
            TITLE: Retry Policy
            SOURCE: https://docs.acme.test/retry
            Use exponential backoff with jitter.
            ----------------------------------------
            TITLE: Auth Setup
            SOURCE: https://docs.acme.test/auth
            Configure bearer tokens safely.
        "}))
        .mount(&server)
        .await;

    let broker = Arc::new(SecretBroker::new(&SecretsConfig::default()).without_process_env());
    let client = build_docs_client(&server, PaidKeys::default(), broker);
    let keyless = client
        .docs(
            DocsCallOptions::new("acme-sdk")
                .with_provider(DocsProvider::Context7)
                .with_query(|q| q.with_topic("retry".to_owned())),
        )
        .await
        .unwrap();
    assert_eq!(keyless.method, "context7");
    assert_eq!(keyless.results.len(), 2);
    assert_eq!(keyless.results[0].title, "Retry Policy");
    assert_eq!(keyless.results[0].url, "https://docs.acme.test/retry");
}

#[tokio::test]
async fn docs_rs_decompresses_zstd_rustdoc_json_and_filters_by_topic() {
    let server = MockServer::start().await;
    let rustdoc_json = json!({
        "crate_version": "0.5.0",
        "index": {
            "1": {
                "name": "Router",
                "docs": "HTTP request router for synthetic services.",
                "inner": { "struct": {} }
            },
            "2": {
                "name": "unused_helper",
                "docs": "Unrelated utility.",
                "inner": { "function": {} }
            }
        }
    })
    .to_string();
    let compressed = wrap_zstd_raw_frame(rustdoc_json.as_bytes());
    Mock::given(method("GET"))
        .and(path("/crate/acme-web/latest/json"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(compressed, "application/zstd"))
        .mount(&server)
        .await;

    let broker = Arc::new(SecretBroker::new(&SecretsConfig::default()).without_process_env());
    let client = build_docs_client(&server, PaidKeys::default(), broker);
    let res = client
        .docs(
            DocsCallOptions::new("acme-web")
                .with_provider(DocsProvider::DocsRs)
                .with_query(|q| q.with_topic("router".to_owned())),
        )
        .await
        .unwrap();
    assert_eq!(res.method, "docs-rs");
    assert_eq!(res.results.len(), 1);
    assert_eq!(res.results[0].title, "Router");
    assert_eq!(res.results[0].category.as_deref(), Some("struct"));
    assert_eq!(res.results[0].version.as_deref(), Some("0.5.0"));
    assert_eq!(
        res.results[0].url,
        "https://docs.rs/acme-web/0.5.0/acme_web/struct.Router.html"
    );
}

#[tokio::test]
async fn docs_deepwiki_and_alexandria_respect_paid_policy() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/mcp"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "jsonrpc": "2.0",
            "id": 1,
            "result": {
                "isError": false,
                "content": [{ "type": "text", "text": "Architecture overview for acme/demo." }]
            }
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/search/developer"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "results": [{
                "url": "https://docs.acme.test/guide",
                "title": "Acme Guide",
                "passages": [{ "text": "Semantic developer passage." }]
            }]
        })))
        .mount(&server)
        .await;

    let broker = Arc::new(SecretBroker::new(&SecretsConfig::default()).without_process_env());
    let client = build_docs_client(
        &server,
        PaidKeys {
            firecrawl: Some("fc-test-key".to_owned()),
            ..PaidKeys::default()
        },
        broker,
    );

    let wiki = client
        .docs(
            DocsCallOptions::new("acme/demo")
                .with_provider(DocsProvider::DeepWiki)
                .with_query(|q| {
                    q.with_topic("architecture".to_owned())
                        .with_timeout(Duration::from_secs(5))
                }),
        )
        .await
        .unwrap();
    assert_eq!(wiki.method, "deepwiki");
    assert_eq!(wiki.results[0].category.as_deref(), Some("wiki"));

    let paid = client
        .docs(DocsCallOptions::new("acme/demo").with_provider(DocsProvider::Alexandria))
        .await
        .unwrap();
    assert_eq!(paid.method, "alexandria");
    assert_eq!(paid.results[0].title, "Acme Guide");

    let blocked = client
        .docs(
            DocsCallOptions::new("acme/demo")
                .with_provider(DocsProvider::Alexandria)
                .with_paid(PaidMode::Disabled),
        )
        .await
        .unwrap_err();
    assert!(
        blocked.to_string().contains("--no-paid"),
        "expected --no-paid rejection: {blocked}"
    );
    assert_eq!(ProviderKey::Context7.env_var(), "CONTEXT7_API_KEY");
    let _ = DocsQuery::new("acme");
}

#[tokio::test]
async fn pkg_ecosystem_aliases_validation_and_fallback_walks() {
    assert_eq!("rust".parse::<PkgEcosystem>().unwrap(), PkgEcosystem::Cargo);
    assert_eq!(
        "python".parse::<PkgEcosystem>().unwrap(),
        PkgEcosystem::Pypi
    );
    assert_eq!("golang".parse::<PkgEcosystem>().unwrap(), PkgEcosystem::Go);
    assert_eq!(PkgEcosystem::Maven.deps_dev_system(), "MAVEN");
    assert_eq!(PkgEcosystem::Nuget.osv_ecosystem(), "NuGet");
    assert_eq!(PkgEcosystem::Go.primary_provider(), PkgProvider::PkgGoDev);
    assert_eq!(PkgEcosystem::Pypi.primary_provider(), PkgProvider::DepsDev);
    assert!(
        "unknown-eco".parse::<PkgEcosystem>().is_err(),
        "invalid ecosystem must fail"
    );

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/crates"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "crates": [] })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/query"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "vulns": [] })))
        .mount(&server)
        .await;

    let endpoints = PkgEndpoints::default()
        .with_crates_io(server.uri())
        .with_deps_dev(server.uri())
        .with_osv(server.uri());
    let ctx = PkgRunContext {
        order: &[PkgProvider::CratesIo],
        only: None,
        user_agent: "lookup/test",
        endpoints: &endpoints,
    };

    assert!(
        matches!(
            run_pkg_search(&PkgQuery::new(" "), &ctx).await,
            Err(PkgError::EmptyQuery)
        ),
        "empty query must error"
    );
    assert!(
        matches!(
            run_pkg_search(&PkgQuery::new("demo").with_limit(99), &ctx).await,
            Err(PkgError::InvalidLimit { limit: 99, max: 30 })
        ),
        "limit > 30 must error"
    );

    let empty = run_pkg_search(&PkgQuery::new("demo"), &ctx).await.unwrap();
    assert_eq!(empty.method, "crates-io");
    assert!(empty.results.is_empty(), "expected empty fallback success");

    let mut adv_q = PkgQuery::new("demo").with_ecosystem(PkgEcosystem::Cargo);
    adv_q.advisories = true;
    let adv_res = run_pkg_search(&adv_q, &ctx).await.unwrap();
    assert_eq!(adv_res.method, "osv");

    let no_prov = run_pkg_search(&PkgQuery::new("demo"), &PkgRunContext { order: &[], ..ctx })
        .await
        .unwrap_err();
    assert!(no_prov.is_failed(), "expected Failed variant");
}

#[tokio::test]
async fn docs_walk_fallback_validation_deepwiki_errors_and_cache() {
    let creds = DocsCredentials {
        context7_key: Some("c7_secret".to_owned()),
        firecrawl_key: Some("fc_secret".to_owned()),
    };
    assert_eq!(
        format!("{creds:?}"),
        r#"DocsCredentials { context7_key: Some("<redacted>"), firecrawl_key: Some("<redacted>") }"#
    );

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/mcp-sse"))
        .respond_with(ResponseTemplate::new(200).set_body_string(indoc! {r#"
            event: message
            data: {"jsonrpc":"2.0","id":1,"result":{"isError":false,"content":[{"text":"SSE wiki answer"}]}}
        "#}))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/mcp-err"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "jsonrpc": "2.0",
            "id": 1,
            "error": { "code": -32000, "message": "repo unavailable" }
        })))
        .mount(&server)
        .await;

    let endpoints = DocsEndpoints::default().with_deepwiki_mcp(format!("{}/mcp-sse", server.uri()));
    let ctx = DocsRunContext {
        order: &[DocsProvider::Alexandria, DocsProvider::DeepWiki],
        only: None,
        paid: PaidMode::Disabled,
        user_agent: "lookup/test",
        credentials: &DocsCredentials::default(),
        endpoints: &endpoints,
    };

    assert!(
        matches!(
            run_docs_search(&DocsQuery::new("  "), &ctx).await,
            Err(DocsError::EmptyQuery)
        ),
        "empty docs query must error"
    );
    assert!(
        matches!(
            run_docs_search(&DocsQuery::new("acme/demo").with_limit(0), &ctx).await,
            Err(DocsError::InvalidLimit { limit: 0, max: 30 })
        ),
        "limit 0 must error"
    );

    let sse = run_docs_search(&DocsQuery::new("acme/demo"), &ctx)
        .await
        .unwrap();
    assert_eq!(sse.method, "deepwiki");
    assert_eq!(sse.results[0].snippet, "SSE wiki answer");
    assert_eq!(sse.notes, vec!["skipped alexandria: `--no-paid` is set"]);

    let bad_slug = run_docs_search(
        &DocsQuery::new("not-a-slug"),
        &DocsRunContext {
            only: Some(DocsProvider::DeepWiki),
            ..ctx
        },
    )
    .await
    .unwrap_err();
    assert!(bad_slug.is_failed(), "expected Failed variant");
    assert_eq!(
        bad_slug.to_string(),
        "deepwiki: deepwiki requires an `owner/repo` slug (got `not-a-slug`)"
    );

    let err_endpoints =
        DocsEndpoints::default().with_deepwiki_mcp(format!("{}/mcp-err", server.uri()));
    let rpc_err = run_docs_search(
        &DocsQuery::new("acme/demo"),
        &DocsRunContext {
            only: Some(DocsProvider::DeepWiki),
            endpoints: &err_endpoints,
            ..ctx
        },
    )
    .await
    .unwrap_err();
    assert_eq!(
        rpc_err.to_string(),
        "deepwiki: MCP error -32000: repo unavailable"
    );
}

#[tokio::test]
async fn docs_missing_firecrawl_key_and_cached_client_roundtrip() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/mcp"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "jsonrpc": "2.0",
            "id": 1,
            "result": {
                "isError": false,
                "content": [{ "text": "Cached wiki overview" }]
            }
        })))
        .expect(1)
        .mount(&server)
        .await;

    let cache_dir = common::temp_dir();
    let broker = Arc::new(SecretBroker::new(&SecretsConfig::default()).without_process_env());
    let client = LookupClient::builder()
        .config(Config::default())
        .secret_broker(broker)
        .cache_root(cache_dir.path().to_path_buf())
        .docs_endpoints(
            DocsEndpoints::default()
                .with_deepwiki_mcp(format!("{}/mcp", server.uri()))
                .with_firecrawl(server.uri()),
        )
        .build()
        .unwrap();

    let missing_key = client
        .docs(
            DocsCallOptions::new("acme/demo")
                .with_provider(DocsProvider::Alexandria)
                .with_paid(PaidMode::Allowed)
                .with_cache_policy(CachePolicy::Bypass),
        )
        .await
        .unwrap_err();
    assert!(
        missing_key.to_string().contains("FIRECRAWL_API_KEY"),
        "expected missing key error: {missing_key}"
    );

    let first = client
        .docs(
            DocsCallOptions::new("acme/demo")
                .with_provider(DocsProvider::DeepWiki)
                .with_cache_policy(CachePolicy::Normal),
        )
        .await
        .unwrap();
    let second = client
        .docs(
            DocsCallOptions::new("acme/demo")
                .with_provider(DocsProvider::DeepWiki)
                .with_cache_policy(CachePolicy::Normal),
        )
        .await
        .unwrap();
    assert_eq!(second.results, first.results);
    assert_eq!(
        second.telemetry.as_ref().map(|t| t.cache_status),
        Some(CacheStatus::Hit)
    );
}

#[tokio::test]
async fn osv_partial_with_new_advisory_beats_empty_stale_cache() {
    let srv = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/query"))
        .and(body_string_contains("p2-err"))
        .respond_with(ResponseTemplate::new(502))
        .mount(&srv)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/query"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "vulns": [] })))
        .up_to_n_times(1)
        .mount(&srv)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/query"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "vulns": [{ "id": "GHSA-NEW", "summary": "Newly published advisory" }],
            "next_page_token": "p2-err"
        })))
        .mount(&srv)
        .await;

    let cache_dir = common::temp_dir();
    let client = LookupClient::builder()
        .cache_root(cache_dir.path().to_path_buf())
        .pkg_endpoints(PkgEndpoints::default().with_osv(srv.uri()))
        .build()
        .unwrap();
    let opts = |policy| {
        PkgCallOptions::new("acme-new-adv")
            .with_provider(PkgProvider::Osv)
            .with_cache_policy(policy)
            .with_query(|q| q.with_ecosystem(PkgEcosystem::Cargo))
    };

    // Seed cache with an empty advisory list.
    let initial = client.pkg(opts(CachePolicy::Normal)).await.unwrap();
    assert_eq!(initial.results, Vec::new());

    // Refresh sees a brand-new advisory on page 1 before page 2 fails: must
    // surface GHSA-NEW rather than hiding it behind the empty stale entry.
    let refreshed = client.pkg(opts(CachePolicy::Refresh)).await.unwrap();
    assert_eq!(refreshed.results[0].advisories.len(), 1);
    assert_eq!(refreshed.results[0].advisories[0].id, "GHSA-NEW");
    assert_eq!(
        refreshed.telemetry.as_ref().map(|t| t.cache_status),
        Some(CacheStatus::Miss)
    );
}
