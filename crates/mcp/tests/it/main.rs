//! Integration tests for `lookup-mcp`: bounded LRU `SessionPageStore`, UTF-8
//! pagination, `[mcp].tools` filtering, SSRF refusal, `fetch`/`search`/`answer`
//! tool calls, and `lookup://pages/<id>` resources.

mod daemon;
mod decide;
mod protocol;

use std::collections::BTreeMap;
use std::time::Duration;

use indoc::{formatdoc, indoc};
use lookup_core::client::LookupClient;
use lookup_core::config::Config;
use lookup_core::fetch::FetchResult;
use lookup_core::paid_fetch::PaidKeys;
use lookup_core::search::SearchEndpoints;
use lookup_mcp::{
    CrawlToolParams, FetchToolParams, LookupMcpServer, MapToolParams, SearchToolParams,
    SessionPageStore, SynthesizeToolParams,
};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn sample_page(label: &str, body_len: usize) -> FetchResult {
    FetchResult {
        url: format!("https://example.com/{label}"),
        final_url: format!("https://example.com/{label}"),
        content_type: "text/markdown".to_owned(),
        method: "direct-markdown".to_owned(),
        body: "a".repeat(body_len),
        highlights: None,
        decisions: BTreeMap::new(),
        truncated: false,
        notes: Vec::new(),
        etag: None,
        last_modified: None,
        telemetry: None,
    }
}

#[test]
fn session_page_store_enforces_lru_page_and_byte_caps_and_utf8_pagination() {
    let store = SessionPageStore::new(2, 500);
    let p1 = store.insert(sample_page("one", 120));
    let p2 = store.insert(sample_page("two", 120));
    // Touch p1 so p2 becomes least-recently-used.
    assert!(store.get(&p1.id).is_some());
    let p3 = store.insert(sample_page("three", 120));
    assert!(store.get(&p1.uri).is_some());
    assert!(store.get(&p2.id).is_none(), "LRU page p2 should be evicted");
    assert!(store.get(&p3.id).is_some());
    assert!(store.total_bytes() <= 500);

    // Oversized page is returned with `retained == false` and does not enter
    // the store.
    let huge = store.insert(sample_page("huge", 2_000));
    assert!(!huge.retained);
    assert!(store.get(&huge.id).is_none());

    // UTF-8 safe pagination across multi-byte characters.
    let slice1 = SessionPageStore::slice_body("αβγδεζηθ", 0, 3);
    assert_eq!(slice1.text, "αβγ");
    assert_eq!(slice1.next_offset, Some(3));
    let slice2 = SessionPageStore::slice_body("αβγδεζηθ", 3, 10);
    assert_eq!(slice2.text, "δεζηθ");
    assert_eq!(slice2.next_offset, None);
}

#[tokio::test]
async fn mcp_server_filters_tools_and_enforces_default_deny_ssrf() {
    let server = MockServer::start().await;
    let mut cfg = Config::default();
    cfg.mcp.tools = vec!["fetch".to_owned()];
    let client = LookupClient::builder()
        .config(cfg)
        .without_cache()
        .build()
        .unwrap();
    let mcp = LookupMcpServer::new(client);

    let advertised: Vec<String> = mcp
        .advertised_tools()
        .into_iter()
        .map(|t| t.name.into_owned())
        .collect();
    assert_eq!(advertised, vec!["fetch"]);

    let ssrf_res = mcp
        .execute_fetch(FetchToolParams {
            url: Some(format!("{}/doc", server.uri())),
            ..FetchToolParams::default()
        })
        .await
        .unwrap();
    assert_eq!(ssrf_res.is_error, Some(true));
}

#[tokio::test]
async fn mcp_server_paginates_fetch_and_runs_search_with_structured_content() {
    let server = MockServer::start().await;
    let repeated = "rust ".repeat(60);
    let long_body = formatdoc! {"
        # Guide

        {repeated}
    "};
    Mock::given(method("GET"))
        .and(path("/doc"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(long_body.as_bytes().to_vec(), "text/markdown"),
        )
        .mount(&server)
        .await;

    let ddg_html = indoc! {r#"
        <html><body><div class="result">
        <a class="result__a" href="https://docs.acme.test/widget">widget docs</a>
        <a class="result__snippet">Bounded cache and daemon.</a>
        </div></body></html>
    "#};
    Mock::given(method("POST"))
        .and(path("/ddg/"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(ddg_html, "text/html"))
        .mount(&server)
        .await;

    let mut cfg = Config::default();
    cfg.http.allow_private_hosts = true;
    cfg.mcp.default_read_chars = 60;
    cfg.mcp.max_read_chars = 200;
    let client = LookupClient::builder()
        .config(cfg)
        .keys(PaidKeys::default())
        .without_cache()
        .search_endpoints(SearchEndpoints {
            exa: server.uri(),
            perplexity: server.uri(),
            duckduckgo: format!("{}/ddg/", server.uri()),
            ..SearchEndpoints::default()
        })
        .build()
        .unwrap();
    let mcp = LookupMcpServer::new(client);

    let first = mcp
        .execute_fetch(FetchToolParams {
            url: Some(format!("{}/doc", server.uri())),
            ..FetchToolParams::default()
        })
        .await
        .unwrap();
    assert_eq!(first.is_error, Some(false));
    let first_json = first.structured_content.unwrap();
    let page_id = first_json["page_id"].as_str().unwrap().to_owned();
    let next_offset = usize::try_from(first_json["next_offset"].as_u64().unwrap()).unwrap();
    assert_eq!(first_json["method"], "direct-markdown");
    assert!(mcp.pages().get(&page_id).is_some());

    let second = mcp
        .execute_fetch(FetchToolParams {
            page_id: Some(page_id),
            offset: Some(next_offset),
            length: Some(200),
            ..FetchToolParams::default()
        })
        .await
        .unwrap();
    assert_eq!(second.is_error, Some(false));
    assert_eq!(second.structured_content.unwrap()["offset"], next_offset);

    let search_res = mcp
        .execute_search(SearchToolParams {
            query: "unixd".to_owned(),
            limit: Some(5),
            include_domains: Vec::new(),
            exclude_domains: Vec::new(),
            since: None,
            search_type: None,
            additional_queries: Vec::new(),
            decisions: Vec::new(),
            decide: Vec::new(),
            decide_provider: None,
            provider: None,
            no_paid: true,
            refresh: false,
        })
        .await
        .unwrap();
    assert_eq!(search_res.is_error, Some(false));
    assert_eq!(
        search_res.structured_content.unwrap()["method"],
        "duckduckgo"
    );
}

#[tokio::test]
async fn mcp_map_and_crawl_tools_advertise_and_execute() {
    let server = MockServer::start().await;
    let body = indoc! {"
        # MCP Crawl Seed

        Substantive seed page returned cleanly for bounded MCP map and crawl verification.
    "};
    Mock::given(method("GET"))
        .and(path("/doc"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(body.as_bytes().to_vec(), "text/markdown"),
        )
        .mount(&server)
        .await;

    let mut cfg = Config::default();
    cfg.http.allow_private_hosts = true;
    let client = LookupClient::builder()
        .config(cfg)
        .keys(PaidKeys::default())
        .without_cache()
        .build()
        .unwrap();
    let mcp = LookupMcpServer::new(client);

    let tool_names: Vec<String> = mcp
        .advertised_tools()
        .into_iter()
        .map(|t| t.name.into_owned())
        .collect();
    assert_eq!(
        tool_names,
        vec![
            "fetch",
            "search",
            "synthesize",
            "answer",
            "map",
            "crawl",
            "decide"
        ]
    );

    let map_res = mcp
        .execute_map(MapToolParams {
            url: format!("{}/doc", server.uri()),
            search: None,
            include_paths: Vec::new(),
            exclude_paths: Vec::new(),
            include_subdomains: Some(false),
            ignore_query_params: Some(true),
            limit: Some(10),
            no_paid: true,
        })
        .await;
    assert_eq!(map_res.is_error, Some(false));

    let crawl_res = mcp
        .execute_crawl(CrawlToolParams {
            url: format!("{}/doc", server.uri()),
            max_pages: Some(2),
            max_depth: Some(1),
            concurrency: Some(2),
            child_prefix_only: Some(true),
            ignore_query_params: Some(true),
            include_subdomains: Some(false),
            no_paid: true,
            refresh: false,
        })
        .await;
    assert_eq!(crawl_res.is_error, Some(false));
    assert_eq!(
        crawl_res.structured_content.unwrap()["pages"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn mcp_fetch_supports_until_pagination_and_resource_links() {
    let server = MockServer::start().await;
    let body = indoc! {"
        # First Page

        Alpha body content here.
    "};
    Mock::given(method("GET"))
        .and(path("/first"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(body.as_bytes().to_vec(), "text/markdown"),
        )
        .mount(&server)
        .await;

    let mut cfg = Config::default();
    cfg.http.allow_private_hosts = true;
    let client = LookupClient::builder()
        .config(cfg)
        .keys(PaidKeys::default())
        .without_cache()
        .build()
        .unwrap();
    let mcp = LookupMcpServer::new(client);

    let single = mcp
        .execute_fetch(FetchToolParams {
            url: Some(format!("{}/first", server.uri())),
            offset: Some(2),
            until: Some(12),
            ..FetchToolParams::default()
        })
        .await
        .unwrap();
    assert_eq!(single.is_error, Some(false));
    let single_links: Vec<&str> = single
        .content
        .iter()
        .filter_map(|block| block.as_resource_link().map(|res| res.uri.as_str()))
        .collect();
    assert_eq!(single_links.len(), 2);
    assert!(
        single_links
            .iter()
            .any(|uri| uri.starts_with("lookup://pages/"))
    );
    assert!(
        single_links
            .iter()
            .any(|uri| uri.starts_with("lookup://artifacts/"))
    );
    assert_eq!(single.structured_content.unwrap()["body"], "First Page");

    let _conflict = mcp
        .execute_fetch(FetchToolParams {
            url: Some(format!("{}/first", server.uri())),
            length: Some(10),
            until: Some(20),
            ..FetchToolParams::default()
        })
        .await
        .unwrap_err();
    let _bad_range = mcp
        .execute_fetch(FetchToolParams {
            url: Some(format!("{}/first", server.uri())),
            offset: Some(10),
            until: Some(10),
            ..FetchToolParams::default()
        })
        .await
        .unwrap_err();
}

#[tokio::test]
async fn mcp_fetch_supports_batch_urls_preserving_order() {
    let server = MockServer::start().await;
    for (slug, body, delay_ms) in [
        (
            "/first",
            indoc! {"
                # First Page

                Alpha body content here.
            "},
            40_u64,
        ),
        (
            "/second",
            indoc! {"
                # Second Page

                Beta body content here.
            "},
            10_u64,
        ),
    ] {
        Mock::given(method("GET"))
            .and(path(slug))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_raw(body.as_bytes().to_vec(), "text/markdown")
                    .set_delay(Duration::from_millis(delay_ms)),
            )
            .mount(&server)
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
    let mcp = LookupMcpServer::new(client);

    let batch = mcp
        .execute_fetch(FetchToolParams {
            urls: vec![
                format!("{}/first", server.uri()),
                format!("{}/second", server.uri()),
            ],
            ..FetchToolParams::default()
        })
        .await
        .unwrap();
    assert_eq!(batch.is_error, Some(false));
    let batch_links: Vec<&str> = batch
        .content
        .iter()
        .filter_map(|block| block.as_resource_link().map(|res| res.uri.as_str()))
        .collect();
    assert_eq!(
        batch_links
            .iter()
            .filter(|uri| uri.starts_with("lookup://pages/"))
            .count(),
        2
    );
    assert_eq!(
        batch_links
            .iter()
            .filter(|uri| uri.starts_with("lookup://artifacts/"))
            .count(),
        1
    );
    let json = batch.structured_content.unwrap();
    assert_eq!(json["succeeded"], 2);
    assert_eq!(json["failed"], 0);
    let results = json["results"].as_array().unwrap();
    assert!(
        results[0]["final_url"]
            .as_str()
            .unwrap()
            .ends_with("/first")
    );
    assert!(
        results[1]["final_url"]
            .as_str()
            .unwrap()
            .ends_with("/second")
    );
}

/// Replaces variable wall-clock millisecond timings (`14ms`) on `telemetry:`
/// lines with `<DURATION>` so MCP Markdown snapshots are deterministic.
pub(crate) fn redact_telemetry_ms(markdown: &str) -> String {
    let mut out = String::with_capacity(markdown.len());
    for line in markdown.split_inclusive('\n') {
        if line.starts_with("telemetry:") {
            let mut rest = line;
            while let Some(idx) = rest.find("ms") {
                let prefix = &rest[..idx];
                let digit_start = prefix
                    .bytes()
                    .rposition(|b| !b.is_ascii_digit())
                    .map_or(0, |pos| pos + 1);
                if digit_start < idx
                    && prefix[..digit_start].ends_with(", ")
                    && rest[idx + 2..]
                        .chars()
                        .next()
                        .is_none_or(|ch| matches!(ch, ',' | '\n' | '\r'))
                {
                    out.push_str(&prefix[..digit_start]);
                    out.push_str("<DURATION>");
                    rest = &rest[idx + 2..];
                    continue;
                }
                out.push_str(&rest[..idx + 2]);
                rest = &rest[idx + 2..];
            }
            out.push_str(rest);
        } else {
            out.push_str(line);
        }
    }
    out
}

#[tokio::test]
async fn mcp_synthesize_renders_grounding_markdown_and_rejects_lite() {
    let exa = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/search"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            include_str!("fixtures/exa-synthesis.json"),
            "application/json",
        ))
        .expect(1)
        .mount(&exa)
        .await;

    let mut cfg = Config::default();
    cfg.http.allow_private_hosts = true;
    let client = LookupClient::builder()
        .config(cfg)
        .keys(PaidKeys {
            exa: Some("mcp-synth-key".to_owned()),
            ..PaidKeys::default()
        })
        .without_cache()
        .search_endpoints(SearchEndpoints {
            exa: exa.uri(),
            perplexity: exa.uri(),
            duckduckgo: exa.uri(),
            ..SearchEndpoints::default()
        })
        .build()
        .unwrap();
    let mcp = LookupMcpServer::new(client);

    let res = mcp
        .execute_synthesize(SynthesizeToolParams {
            query: "rust 1.100 workspace lints".to_owned(),
            limit: Some(5),
            include_domains: Vec::new(),
            exclude_domains: Vec::new(),
            since: None,
            search_type: Some("deep".to_owned()),
            additional_queries: Vec::new(),
            decisions: Vec::new(),
            no_paid: false,
            refresh: false,
        })
        .await
        .unwrap();
    assert_eq!(res.is_error, Some(false));
    let md = redact_telemetry_ms(res.content[0].as_text().unwrap().text.as_str());
    insta::assert_snapshot!("mcp_synthesize_markdown", md);
    let json = res.structured_content.unwrap();
    assert_eq!(json["method"], "exa-deep-synthesis");
    assert_eq!(json["synthesis"]["grounding"][0]["confidence"], "high");

    let lite = mcp
        .execute_synthesize(SynthesizeToolParams {
            query: "rust 1.100 workspace lints".to_owned(),
            limit: None,
            include_domains: Vec::new(),
            exclude_domains: Vec::new(),
            since: None,
            search_type: Some("lite".to_owned()),
            additional_queries: Vec::new(),
            decisions: Vec::new(),
            no_paid: false,
            refresh: false,
        })
        .await
        .unwrap();
    assert_eq!(lite.is_error, Some(true));
    exa.verify().await;
}
