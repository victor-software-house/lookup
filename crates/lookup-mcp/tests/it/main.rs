//! Integration tests for `lookup-mcp` (`LKP-011`): bounded LRU
//! `SessionPageStore`, UTF-8 pagination, `[mcp].tools` filtering, SSRF refusal,
//! `fetch`/`search`/`answer` tool calls, and `lookup-page://<id>` resources.

use lookup_core::client::LookupClient;
use lookup_core::config::Config;
use lookup_core::fetch::FetchResult;
use lookup_core::paid_fetch::PaidKeys;
use lookup_core::search::SearchEndpoints;
use lookup_mcp::{
    CrawlToolParams, FetchToolParams, LookupMcpServer, MapToolParams, SearchToolParams,
    SessionPageStore,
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
        truncated: false,
        notes: Vec::new(),
        etag: None,
        last_modified: None,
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
    let long_body = ["# Guide", "", &"rust ".repeat(60)].join("\n");
    Mock::given(method("GET"))
        .and(path("/doc"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(long_body.as_bytes().to_vec(), "text/markdown"),
        )
        .mount(&server)
        .await;

    let ddg_html = [
        r#"<html><body><div class="result">"#,
        r#"<a class="result__a" href="https://docs.rs/unixd">unixd docs</a>"#,
        r#"<a class="result__snippet">Bounded cache and daemon.</a>"#,
        "</div></body></html>",
    ]
    .join("");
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
            decisions: Vec::new(),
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
    let body = [
        "# MCP Crawl Seed",
        "",
        "Substantive seed page returned cleanly for bounded MCP map and crawl verification.",
    ]
    .join("\n");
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
    assert!(tool_names.contains(&"map".to_owned()));
    assert!(tool_names.contains(&"crawl".to_owned()));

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
