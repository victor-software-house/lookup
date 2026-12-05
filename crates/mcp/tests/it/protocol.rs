//! MCP `2026-07-28` wire protocol, tool metadata/annotations/outputSchema,
//! unified `lookup://pages/{id}` & `lookup://artifacts/{id}` resources and
//! templates, real upstream telemetry, and `notifications/progress` tests.

use std::time::Duration;

use indoc::indoc;
use lookup_core::client::LookupClient;
use lookup_core::config::Config;
use lookup_core::paid_fetch::{PaidEndpoints, PaidKeys};
use lookup_core::search::SearchEndpoints;
use lookup_mcp::{
    ARTIFACT_URI_PREFIX, FetchToolParams, LEGACY_PAGE_URI_PREFIX, LookupMcpServer, PAGE_URI_PREFIX,
    SearchToolParams, SessionArtifactStore,
};
use rmcp::ServiceExt as _;
use serde_json::{Value, json};
use tempfile::Builder as TempDirBuilder;
use tokio::io::{
    AsyncBufReadExt as _, AsyncWriteExt as _, BufReader, DuplexStream, ReadHalf, WriteHalf, duplex,
    split,
};
use tokio::task::JoinHandle;
use wiremock::matchers::{body_partial_json, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

struct DuplexMcpClient {
    reader: BufReader<ReadHalf<DuplexStream>>,
    writer: WriteHalf<DuplexStream>,
    next_id: u64,
    server_task: JoinHandle<()>,
}

impl DuplexMcpClient {
    fn spawn(mcp: LookupMcpServer) -> Self {
        let (client_io, server_io) = duplex(64 * 1024);
        let server_task = tokio::spawn(async move {
            if let Ok(service) = mcp.serve(server_io).await {
                let _ = service.waiting().await;
            }
        });
        let (read_half, write_half) = split(client_io);
        Self {
            reader: BufReader::new(read_half),
            writer: write_half,
            next_id: 1,
            server_task,
        }
    }

    async fn send_message(&mut self, msg: &Value) -> Result<(), String> {
        let mut line = serde_json::to_string(msg).map_err(|err| err.to_string())?;
        line.push('\n');
        self.writer
            .write_all(line.as_bytes())
            .await
            .map_err(|err| err.to_string())?;
        self.writer.flush().await.map_err(|err| err.to_string())
    }

    async fn initialize(&mut self) -> Result<Value, String> {
        let (resp, _) = self
            .request(
                "initialize",
                json!({
                    "protocolVersion": "2025-11-25",
                    "capabilities": {},
                    "clientInfo": { "name": "lookup-test-client", "version": "0.1.0" }
                }),
            )
            .await?;
        self.send_message(&json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        }))
        .await?;
        Ok(resp)
    }

    async fn request(
        &mut self,
        method_name: &str,
        params: Value,
    ) -> Result<(Value, Vec<Value>), String> {
        let id = self.next_id;
        self.next_id += 1;
        self.send_message(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method_name,
            "params": params,
        }))
        .await?;

        let mut notifications = Vec::new();
        loop {
            let mut line = String::new();
            let read = self
                .reader
                .read_line(&mut line)
                .await
                .map_err(|err| err.to_string())?;
            if read == 0 {
                return Err(format!("MCP server closed stream before response {id}"));
            }
            let msg: Value = serde_json::from_str(line.trim()).map_err(|err| err.to_string())?;
            if msg.get("id").and_then(Value::as_u64) == Some(id) {
                return Ok((msg, notifications));
            }
            notifications.push(msg);
        }
    }

    async fn close(self) {
        drop(self.writer);
        drop(self.reader);
        let _ = self.server_task.await;
    }
}

#[test]
fn session_artifact_store_enforces_lru_count_byte_caps_and_disabled_mode() {
    let disabled = SessionArtifactStore::disabled();
    assert!(!disabled.is_enabled());
    assert!(
        disabled
            .insert("search", "disabled".to_owned(), &json!({ "ok": true }))
            .is_none()
    );

    let store = SessionArtifactStore::new(2, 180);
    let a1 = store
        .insert(
            "search",
            "first".to_owned(),
            &json!({ "k": "a".repeat(30) }),
        )
        .unwrap();
    let a2 = store
        .insert(
            "search",
            "second".to_owned(),
            &json!({ "k": "b".repeat(30) }),
        )
        .unwrap();
    assert!(a1.retained && a1.uri.starts_with(ARTIFACT_URI_PREFIX));
    assert!(a2.retained && a2.uri.starts_with(ARTIFACT_URI_PREFIX));
    // Touch a1 so a2 becomes LRU.
    assert!(store.get(&a1.uri).is_some());
    let a3 = store
        .insert(
            "search",
            "third".to_owned(),
            &json!({ "k": "c".repeat(30) }),
        )
        .unwrap();
    assert!(store.get(&a1.uri).is_some());
    assert!(
        store.get(&a2.uri).is_none(),
        "LRU artifact a2 must be evicted"
    );
    assert!(store.get(&a3.id).is_some());
    assert!(store.total_bytes() <= 180);

    let huge = store
        .insert(
            "fetch",
            "oversized".to_owned(),
            &json!({ "k": "z".repeat(400) }),
        )
        .unwrap();
    assert!(!huge.retained);
    assert!(store.get(&huge.uri).is_none());
}

#[tokio::test]
async fn mcp_metadata_annotations_output_schemas_and_templates() {
    let client = LookupClient::builder()
        .config(Config::default())
        .without_cache()
        .build()
        .unwrap();
    let mut rpc = DuplexMcpClient::spawn(LookupMcpServer::new(client));
    let init = rpc.initialize().await.unwrap();
    let server_info = &init["result"]["serverInfo"];
    assert_eq!(server_info["name"], "lookup");
    assert_eq!(server_info["title"], "lookup");
    assert!(
        server_info["description"]
            .as_str()
            .is_some_and(|desc| !desc.is_empty())
    );
    assert_eq!(server_info["websiteUrl"], env!("CARGO_PKG_REPOSITORY"));

    let (tools_resp, _) = rpc.request("tools/list", json!({})).await.unwrap();
    let tools = tools_resp["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 7);
    for tool in tools {
        let name = tool["name"].as_str().unwrap();
        assert!(
            tool["title"].as_str().is_some_and(|t| !t.is_empty()),
            "tool {name} must carry title"
        );
        let ann = &tool["annotations"];
        assert_eq!(ann["readOnlyHint"], true, "tool {name} readOnlyHint");
        assert_eq!(ann["destructiveHint"], false, "tool {name} destructiveHint");
        let expected_idempotent = matches!(name, "fetch" | "search" | "map" | "crawl");
        assert_eq!(
            ann["idempotentHint"], expected_idempotent,
            "tool {name} idempotentHint"
        );
        let expected_open_world = name != "decide";
        assert_eq!(
            ann["openWorldHint"], expected_open_world,
            "tool {name} openWorldHint"
        );
        let output_schema = &tool["outputSchema"];
        assert_eq!(
            output_schema["type"], "object",
            "tool {name} outputSchema root must be type=object"
        );
    }

    let (tpl_resp, _) = rpc
        .request("resources/templates/list", json!({}))
        .await
        .unwrap();
    let templates = tpl_resp["result"]["resourceTemplates"].as_array().unwrap();
    let uris: Vec<&str> = templates
        .iter()
        .filter_map(|tpl| tpl["uriTemplate"].as_str())
        .collect();
    assert_eq!(uris, vec!["lookup://pages/{id}", "lookup://artifacts/{id}"]);
    rpc.close().await;

    // With retain_artifacts = false, only the page template is advertised.
    let mut no_art_cfg = Config::default();
    no_art_cfg.mcp.retain_artifacts = false;
    let no_art_client = LookupClient::builder()
        .config(no_art_cfg)
        .without_cache()
        .build()
        .unwrap();
    let mut rpc_no_art = DuplexMcpClient::spawn(LookupMcpServer::new(no_art_client));
    let _ = rpc_no_art.initialize().await.unwrap();
    let (tpl_resp2, _) = rpc_no_art
        .request("resources/templates/list", json!({}))
        .await
        .unwrap();
    let uris2: Vec<&str> = tpl_resp2["result"]["resourceTemplates"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|tpl| tpl["uriTemplate"].as_str())
        .collect();
    assert_eq!(uris2, vec!["lookup://pages/{id}"]);
    rpc_no_art.close().await;
}

#[tokio::test]
async fn mcp_resources_accept_canonical_and_legacy_uris_with_annotations() {
    let server = MockServer::start().await;
    let body = indoc! {"
        # Resource Guide

        Canonical lookup://pages/{id} and lookup://artifacts/{id} payload.
    "};
    Mock::given(method("GET"))
        .and(path("/guide"))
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
    let mut rpc = DuplexMcpClient::spawn(LookupMcpServer::new(client));
    let _ = rpc.initialize().await.unwrap();

    let (call_resp, _) = rpc
        .request(
            "tools/call",
            json!({
                "name": "fetch",
                "arguments": { "url": format!("{}/guide", server.uri()), "no_paid": true }
            }),
        )
        .await
        .unwrap();
    let structured = &call_resp["result"]["structuredContent"];
    let page_id = structured["page_id"].as_str().unwrap();
    let page_uri = structured["resource_uri"].as_str().unwrap();
    let artifact_uri = structured["artifact_uri"].as_str().unwrap();
    assert!(page_uri.starts_with(PAGE_URI_PREFIX));
    assert!(artifact_uri.starts_with(ARTIFACT_URI_PREFIX));

    let (list_resp, _) = rpc.request("resources/list", json!({})).await.unwrap();
    let resources = list_resp["result"]["resources"].as_array().unwrap();
    assert_eq!(resources.len(), 2);
    let page_entry = resources.iter().find(|e| e["uri"] == page_uri).unwrap();
    assert_eq!(
        page_entry["annotations"]["audience"],
        json!(["user", "assistant"])
    );
    assert!(page_entry["annotations"]["lastModified"].as_str().is_some());
    let art_entry = resources.iter().find(|e| e["uri"] == artifact_uri).unwrap();
    assert_eq!(art_entry["annotations"]["audience"], json!(["assistant"]));
    assert!(art_entry["annotations"]["lastModified"].as_str().is_some());

    let (read_canonical, _) = rpc
        .request("resources/read", json!({ "uri": page_uri }))
        .await
        .unwrap();
    let text_canonical = read_canonical["result"]["contents"][0]["text"]
        .as_str()
        .unwrap();
    assert!(text_canonical.contains("# Resource Guide"));

    let legacy_uri = format!("{LEGACY_PAGE_URI_PREFIX}{page_id}");
    let (read_legacy, _) = rpc
        .request("resources/read", json!({ "uri": legacy_uri }))
        .await
        .unwrap();
    assert_eq!(
        read_legacy["result"]["contents"][0]["text"]
            .as_str()
            .unwrap(),
        text_canonical
    );

    let (read_artifact, _) = rpc
        .request("resources/read", json!({ "uri": artifact_uri }))
        .await
        .unwrap();
    let art_json: Value = serde_json::from_str(
        read_artifact["result"]["contents"][0]["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(art_json["method"], "direct-markdown");
    rpc.close().await;
}

fn exa_search_params(query: &str) -> SearchToolParams {
    SearchToolParams {
        query: query.to_owned(),
        limit: Some(5),
        include_domains: Vec::new(),
        exclude_domains: Vec::new(),
        since: None,
        search_type: Some("auto".to_owned()),
        additional_queries: Vec::new(),
        decisions: Vec::new(),
        decide: Vec::new(),
        decide_provider: None,
        provider: Some("exa".to_owned()),
        no_paid: false,
        refresh: false,
    }
}

fn free_search_params(query: &str) -> SearchToolParams {
    SearchToolParams {
        query: query.to_owned(),
        limit: Some(5),
        include_domains: Vec::new(),
        exclude_domains: Vec::new(),
        since: None,
        search_type: None,
        additional_queries: Vec::new(),
        decisions: Vec::new(),
        decide: Vec::new(),
        decide_provider: None,
        provider: Some("duckduckgo".to_owned()),
        no_paid: true,
        refresh: false,
    }
}

#[tokio::test]
async fn mcp_telemetry_bubbles_real_upstream_cost_and_avoided_cost_on_cache_hit() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/search"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "requestId": "req-telemetry-1",
            "costDollars": { "total": 0.004 },
            "results": [{
                "url": "https://docs.acme.test/telemetry",
                "title": "Telemetry Spec",
                "text": "Real upstream cost reported by Exa."
            }]
        })))
        .expect(1)
        .mount(&server)
        .await;

    let ddg_html = indoc! {r#"
        <html><body><div class="result">
        <a class="result__a" href="https://docs.acme.test/free">free docs</a>
        <a class="result__snippet">Free DuckDuckGo result.</a>
        </div></body></html>
    "#};
    Mock::given(method("POST"))
        .and(path("/ddg/"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(ddg_html, "text/html"))
        .mount(&server)
        .await;

    let tmp = TempDirBuilder::new()
        .prefix("lkp-tel-")
        .tempdir_in("/tmp")
        .unwrap();
    let mut cfg = Config::default();
    cfg.http.allow_private_hosts = true;
    let client = LookupClient::builder()
        .config(cfg)
        .cache_root(tmp.path().join("cache"))
        .keys(PaidKeys {
            exa: Some("mcp-telemetry-key".to_owned()),
            ..PaidKeys::default()
        })
        .search_endpoints(SearchEndpoints {
            exa: server.uri(),
            perplexity: server.uri(),
            duckduckgo: format!("{}/ddg/", server.uri()),
            ..SearchEndpoints::default()
        })
        .build()
        .unwrap();
    let mcp = LookupMcpServer::new(client);

    let params = exa_search_params("real upstream cost telemetry");
    let miss = mcp.execute_search(params.clone()).await.unwrap();
    assert_eq!(miss.is_error, Some(false));
    assert!(
        miss.content[0]
            .as_text()
            .unwrap()
            .text
            .contains("telemetry: cache=miss")
    );
    let miss_tel = &miss.structured_content.unwrap()["telemetry"];
    assert_eq!(miss_tel["cache_status"], "miss");
    assert!((miss_tel["cost_usd"].as_f64().unwrap() - 0.004).abs() < 1e-6);
    assert!(miss_tel.get("avoided_cost_usd").is_none());

    let hit = mcp.execute_search(params).await.unwrap();
    assert_eq!(hit.is_error, Some(false));
    let hit_tel = &hit.structured_content.unwrap()["telemetry"];
    assert_eq!(hit_tel["cache_status"], "hit");
    assert!((hit_tel["cost_usd"].as_f64().unwrap() - 0.0).abs() < 1e-9);
    assert!((hit_tel["avoided_cost_usd"].as_f64().unwrap() - 0.004).abs() < 1e-6);

    let free = mcp
        .execute_search(free_search_params("free search telemetry"))
        .await
        .unwrap();
    assert_eq!(free.is_error, Some(false));
    let free_tel = &free.structured_content.unwrap()["telemetry"];
    assert!(free_tel.get("cost_usd").is_none());
    assert!(free_tel.get("avoided_cost_usd").is_none());
    server.verify().await;
}

#[tokio::test]
async fn mcp_page_id_continuation_does_not_double_count_paid_cost() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/contents"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "requestId": "req-contents-1",
            "costDollars": { "total": 0.002 },
            "results": [{
                "url": "https://docs.acme.test/paged",
                "title": "Paged Guide",
                "text": "Section one content followed by section two content for pagination."
            }]
        })))
        .expect(1)
        .mount(&server)
        .await;

    let mut cfg = Config::default();
    cfg.http.allow_private_hosts = true;
    let client = LookupClient::builder()
        .config(cfg)
        .without_cache()
        .keys(PaidKeys {
            exa: Some("mcp-page-key".to_owned()),
            ..PaidKeys::default()
        })
        .paid_endpoints(PaidEndpoints {
            exa: server.uri(),
            ..PaidEndpoints::default()
        })
        .build()
        .unwrap();
    let mcp = LookupMcpServer::new(client);

    let first = mcp
        .execute_fetch(FetchToolParams {
            url: Some("https://docs.acme.test/paged".to_owned()),
            provider: Some("exa".to_owned()),
            offset: Some(0),
            length: Some(24),
            ..FetchToolParams::default()
        })
        .await
        .unwrap();
    assert_eq!(first.is_error, Some(false));
    let first_json = first.structured_content.unwrap();
    let page_id = first_json["page_id"].as_str().unwrap().to_owned();
    assert!((first_json["telemetry"]["cost_usd"].as_f64().unwrap() - 0.002).abs() < 1e-6);

    let next = mcp
        .execute_fetch(FetchToolParams {
            page_id: Some(page_id),
            offset: Some(24),
            length: Some(32),
            ..FetchToolParams::default()
        })
        .await
        .unwrap();
    assert_eq!(next.is_error, Some(false));
    let next_tel = &next.structured_content.unwrap()["telemetry"];
    assert_eq!(next_tel["cache_status"], "hit");
    assert_eq!(next_tel["duration_ms"], 0);
    assert!((next_tel["cost_usd"].as_f64().unwrap() - 0.0).abs() < 1e-9);
    assert!((next_tel["avoided_cost_usd"].as_f64().unwrap() - 0.002).abs() < 1e-6);
    server.verify().await;
}

async fn mount_progress_fixture_server() -> MockServer {
    let server = MockServer::start().await;
    let seed_html = indoc! {r#"
        <html><body>
        <h1>Docs Index</h1>
        <p>Main guide linking to child reference page with substantive text.</p>
        <a href="/docs/child">Child Guide</a>
        </body></html>
    "#};
    let child_html = indoc! {"
        <html><body>
        <h1>Child Guide</h1>
        <p>Detailed child reference content returned cleanly for crawl progress verification.</p>
        </body></html>
    "};
    Mock::given(method("GET"))
        .and(path("/docs"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw(seed_html, "text/html")
                .set_delay(Duration::from_millis(15)),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/docs/child"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw(child_html, "text/html")
                .set_delay(Duration::from_millis(15)),
        )
        .mount(&server)
        .await;
    server
}

#[tokio::test]
async fn mcp_progress_notifications_fire_on_batch_fetch() {
    let server = mount_progress_fixture_server().await;
    let mut cfg = Config::default();
    cfg.http.allow_private_hosts = true;
    let client = LookupClient::builder()
        .config(cfg)
        .keys(PaidKeys::default())
        .without_cache()
        .build()
        .unwrap();
    let mut rpc = DuplexMcpClient::spawn(LookupMcpServer::new(client));
    let _ = rpc.initialize().await.unwrap();

    let (batch_resp, batch_notifs) = rpc
        .request(
            "tools/call",
            json!({
                "name": "fetch",
                "arguments": {
                    "urls": [
                        format!("{}/docs", server.uri()),
                        format!("{}/docs/child", server.uri())
                    ],
                    "no_paid": true
                },
                "_meta": { "progressToken": "batch-tok-1" }
            }),
        )
        .await
        .unwrap();
    assert_eq!(batch_resp["result"]["isError"], false);
    let batch_progress: Vec<&Value> = batch_notifs
        .iter()
        .filter(|msg| msg["method"] == "notifications/progress")
        .collect();
    assert_eq!(batch_progress.len(), 2);
    assert_eq!(batch_progress[0]["params"]["progressToken"], "batch-tok-1");
    assert_eq!(batch_progress[0]["params"]["progress"], 1.0);
    assert_eq!(batch_progress[0]["params"]["total"], 2.0);
    assert_eq!(batch_progress[1]["params"]["progress"], 2.0);
    assert_eq!(batch_progress[1]["params"]["total"], 2.0);
    rpc.close().await;
}

#[tokio::test]
async fn mcp_progress_notifications_fire_on_crawl() {
    let server = mount_progress_fixture_server().await;
    let mut cfg = Config::default();
    cfg.http.allow_private_hosts = true;
    let client = LookupClient::builder()
        .config(cfg)
        .keys(PaidKeys::default())
        .without_cache()
        .build()
        .unwrap();
    let mut rpc = DuplexMcpClient::spawn(LookupMcpServer::new(client));
    let _ = rpc.initialize().await.unwrap();

    let (crawl_resp, crawl_notifs) = rpc
        .request(
            "tools/call",
            json!({
                "name": "crawl",
                "arguments": {
                    "url": format!("{}/docs", server.uri()),
                    "max_pages": 4,
                    "max_depth": 1,
                    "no_paid": true
                },
                "_meta": { "progressToken": "crawl-tok-1" }
            }),
        )
        .await
        .unwrap();
    assert_eq!(crawl_resp["result"]["isError"], false);
    let crawl_progress: Vec<&Value> = crawl_notifs
        .iter()
        .filter(|msg| msg["method"] == "notifications/progress")
        .collect();
    assert!(
        !crawl_progress.is_empty(),
        "crawl must emit at least one notifications/progress frame"
    );
    assert!(
        crawl_progress
            .iter()
            .all(|msg| msg["params"]["progressToken"] == "crawl-tok-1")
    );
    let last_progress = crawl_progress
        .last()
        .and_then(|msg| msg["params"]["progress"].as_f64())
        .unwrap();
    assert!(last_progress >= 2.0);
    rpc.close().await;
}

#[tokio::test]
async fn mcp_search_forwards_additional_queries_to_exa_deep() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/search"))
        .and(body_partial_json(json!({
            "query": "rust runtime survey",
            "type": "deep",
            "additionalQueries": ["tokio vs smol", "compio io_uring"]
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "requestId": "req-extra-q-1",
            "results": [{
                "url": "https://docs.acme.test/runtimes",
                "title": "Async Runtimes",
                "text": "Deep search comparison across runtimes."
            }]
        })))
        .expect(1)
        .mount(&server)
        .await;

    let client = LookupClient::builder()
        .config(Config::default())
        .keys(PaidKeys {
            exa: Some("exa-additional-queries-mcp-test-key".to_owned()),
            ..PaidKeys::default()
        })
        .search_endpoints(SearchEndpoints {
            exa: server.uri(),
            ..SearchEndpoints::default()
        })
        .without_cache()
        .build()
        .unwrap();
    let mcp = LookupMcpServer::new(client);
    let mut params = exa_search_params("rust runtime survey");
    params.search_type = None;
    params.additional_queries = vec!["tokio vs smol".to_owned(), "compio io_uring".to_owned()];

    let res = mcp.execute_search(params).await.unwrap();
    assert_eq!(res.is_error, Some(false));
    let sc = res.structured_content.unwrap();
    assert_eq!(sc["method"], "exa-deep");
    let notes: Vec<&str> = sc["notes"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(
        notes
            .iter()
            .any(|n| n.contains("routed Exa search to type=deep for additionalQueries"))
    );
    server.verify().await;
}
