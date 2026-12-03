//! Integration tests for `LKP-014`: free-first `lookup map` (`llms.txt`,
//! nested `sitemap.xml` index, 1-hop HTML links, query-param dedup, path &
//! search filters, and Firecrawl `/v2/map` paid fallback) and strictly bounded
//! `lookup crawl` (`max_pages`, `max_depth`, `child_prefix_only`, concurrency,
//! query-param dedup, and SSRF host bounds).

use lookup_core::cache::{CachePolicy, PaidMode};
use lookup_core::client::{CrawlCallOptions, LookupClient, MapCallOptions};
use lookup_core::config::Config;
use lookup_core::crawl::CrawlError;
use lookup_core::map::MapError;
use lookup_core::paid_fetch::{PaidEndpoints, PaidKeys};
use serde_json::json;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

#[tokio::test]
async fn map_discovers_and_filters_from_llms_txt_nested_sitemap_and_html_links() {
    let origin = MockServer::start().await;
    let base = origin.uri();

    // 1. llms.txt lists one guide page and one duplicate with query params.
    let llms_body = [
        "# Docs",
        &format!("- [Getting Started]({base}/docs/start?ref=nav)"),
        "- [External](https://other.example.com/offsite)",
    ]
    .join("\n");
    Mock::given(method("GET"))
        .and(path("/llms.txt"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(llms_body.into_bytes(), "text/plain"))
        .mount(&origin)
        .await;

    // 2. /sitemap.xml is a nested <sitemapindex> pointing to /sitemap-docs.xml.
    let index_xml = format!(
        r#"<?xml version="1.0"?><sitemapindex><sitemap><loc>{base}/sitemap-docs.xml</loc></sitemap></sitemapindex>"#
    );
    let child_xml = format!(
        r#"<?xml version="1.0"?><urlset><url><loc>{base}/docs/start?utm=1</loc></url><url><loc>{base}/docs/api</loc></url><url><loc>{base}/blog/release</loc></url></urlset>"#
    );
    Mock::given(method("GET"))
        .and(path("/sitemap.xml"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(index_xml.into_bytes(), "application/xml"),
        )
        .mount(&origin)
        .await;
    Mock::given(method("GET"))
        .and(path("/sitemap-docs.xml"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(child_xml.into_bytes(), "application/xml"),
        )
        .mount(&origin)
        .await;

    // 3. Seed HTML page adds /docs/cli and a blocked private metadata link.
    let html = [
        "<!doctype html><html><body>",
        r#"<a href="/docs/cli">CLI Guide</a>"#,
        r#"<a href="http://169.254.169.254/latest/meta-data/">Metadata</a>"#,
        "</body></html>",
    ]
    .join("\n");
    Mock::given(method("GET"))
        .and(path("/"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(html.into_bytes(), "text/html"))
        .mount(&origin)
        .await;

    let mut cfg = Config::default();
    cfg.http.allow_private_hosts = true;
    let client = LookupClient::builder()
        .config(cfg)
        .keys(PaidKeys::default())
        .without_cache()
        .build()
        .unwrap();

    // Include `/docs/`, exclude `/docs/cli`, collapse query params.
    let res = client
        .map(
            &format!("{base}/"),
            MapCallOptions {
                include_paths: vec!["/docs/".to_owned()],
                exclude_paths: vec!["/docs/cli".to_owned()],
                ignore_query_params: true,
                paid: PaidMode::Disabled,
                ..MapCallOptions::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(res.method, "free-map");
    let urls: Vec<&str> = res.links.iter().map(|l| l.url.as_str()).collect();
    assert_eq!(
        urls,
        vec![format!("{base}/docs/start"), format!("{base}/docs/api")]
    );

    // Relevance search narrows to matching URLs/titles.
    let searched = client
        .map(
            &format!("{base}/"),
            MapCallOptions {
                search: Some("cli".to_owned()),
                paid: PaidMode::Disabled,
                ..MapCallOptions::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(searched.links.len(), 1);
    assert_eq!(searched.links[0].url, format!("{base}/docs/cli"));
    assert_eq!(searched.links[0].source, "html-links");
}

#[tokio::test]
async fn map_falls_back_to_firecrawl_when_free_sources_are_empty() {
    let origin = MockServer::start().await;
    let firecrawl = MockServer::start().await;
    let base = origin.uri();

    // Origin returns 404 for llms.txt, sitemap.xml, and seed HTML.
    Mock::given(method("POST"))
        .and(path("/map"))
        .and(header("authorization", "Bearer fc-map-key"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "success": true,
            "links": [
                { "url": format!("{base}/docs/a"), "title": "Page A" },
                { "url": format!("{base}/docs/b"), "title": "Page B" },
                { "url": "https://offsite.example.com/nope", "title": "Offsite" }
            ]
        })))
        .mount(&firecrawl)
        .await;

    let mut cfg = Config::default();
    cfg.http.allow_private_hosts = true;
    let client = LookupClient::builder()
        .config(cfg)
        .keys(PaidKeys {
            firecrawl: Some("fc-map-key".to_owned()),
            ..PaidKeys::default()
        })
        .paid_endpoints(PaidEndpoints {
            firecrawl: firecrawl.uri(),
            ..PaidEndpoints::default()
        })
        .without_cache()
        .build()
        .unwrap();

    let res = client
        .map(&format!("{base}/"), MapCallOptions::default())
        .await
        .unwrap();
    assert_eq!(res.method, "firecrawl-map");
    assert_eq!(res.links.len(), 2);
    assert_eq!(res.links[0].source, "firecrawl-map");
    assert_eq!(res.links[0].url, format!("{base}/docs/a"));
}

#[tokio::test]
async fn crawl_enforces_depth_max_pages_child_prefix_and_query_dedup() {
    let origin = MockServer::start().await;
    let base = origin.uri();

    let seed_md = [
        "# Docs Home",
        "",
        "Seed guide linking to child pages, duplicate query variants, an out-of-prefix blog page, and a deep grandchild chain.",
        &format!("- [Child One]({base}/docs/one?tab=a)"),
        &format!("- [Child One Dup]({base}/docs/one?tab=b)"),
        &format!("- [Child Two]({base}/docs/two)"),
        &format!("- [Out Of Prefix]({base}/blog/outside)"),
    ]
    .join("\n");
    let one_md = [
        "# Child One",
        "",
        "Depth 1 page linking deeper to a depth 2 grandchild page that should be stopped when max_depth is 1.",
        &format!("- [Deep Grandchild]({base}/docs/one/deep)"),
    ]
    .join("\n");
    let two_md = [
        "# Child Two",
        "",
        "Second child page under the /docs/ prefix fetched concurrently within the bounded crawl budget.",
    ]
    .join("\n");
    let deep_md = [
        "# Deep Grandchild",
        "",
        "Depth 2 page that must only be visited when max_depth allows depth 2.",
    ]
    .join("\n");
    let blog_md = [
        "# Outside Blog",
        "",
        "Out-of-prefix blog post that must be skipped when child_prefix_only is true.",
    ]
    .join("\n");

    for (route, body) in [
        ("/docs/", seed_md),
        ("/docs/one", one_md),
        ("/docs/two", two_md),
        ("/docs/one/deep", deep_md),
        ("/blog/outside", blog_md),
    ] {
        Mock::given(method("GET"))
            .and(path(route))
            .respond_with(
                ResponseTemplate::new(200).set_body_raw(body.into_bytes(), "text/markdown"),
            )
            .mount(&origin)
            .await;
    }

    let mut cfg = Config::default();
    cfg.http.allow_private_hosts = true;
    let client = LookupClient::builder()
        .config(cfg)
        .keys(PaidKeys::default())
        .without_cache()
        .build()
        .unwrap();

    // Depth 1, child_prefix_only=true, max_pages=10 -> seed + one + two (3
    // pages, skips /blog/outside, skips /docs/one/deep, dedups ?tab=a/?tab=b).
    let depth1 = client
        .crawl(
            &format!("{base}/docs/"),
            CrawlCallOptions {
                max_pages: Some(10),
                max_depth: Some(1),
                concurrency: Some(4),
                child_prefix_only: Some(true),
                ignore_query_params: Some(true),
                paid: PaidMode::Disabled,
                cache_policy: CachePolicy::Bypass,
                ..CrawlCallOptions::default()
            },
        )
        .await
        .unwrap();
    let visited: Vec<&str> = depth1.pages.iter().map(|p| p.url.as_str()).collect();
    assert_eq!(
        visited,
        vec![
            format!("{base}/docs/"),
            format!("{base}/docs/one"),
            format!("{base}/docs/two"),
        ]
    );

    // max_pages=2 strictly caps fetched pages even when more links exist.
    let capped = client
        .crawl(
            &format!("{base}/docs/"),
            CrawlCallOptions {
                max_pages: Some(2),
                max_depth: Some(2),
                paid: PaidMode::Disabled,
                cache_policy: CachePolicy::Bypass,
                ..CrawlCallOptions::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(capped.pages.len(), 2);
}

#[tokio::test]
async fn map_and_crawl_reject_non_public_hosts_by_default() {
    let origin = MockServer::start().await;
    let base = origin.uri();
    let strict = LookupClient::builder().without_cache().build().unwrap();
    assert!(matches!(
        strict
            .map(&format!("{base}/"), MapCallOptions::default())
            .await,
        Err(MapError::InvalidUrl(_))
    ));
    assert!(matches!(
        strict
            .crawl(&format!("{base}/docs/"), CrawlCallOptions::default())
            .await,
        Err(CrawlError::InvalidUrl(_))
    ));
}
