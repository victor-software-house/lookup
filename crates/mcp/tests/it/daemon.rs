//! Integration tests for MCP fetch routing through the `unixd` daemon and
//! direct fallback / bypass behavior.

use std::path::{Path, PathBuf};
use std::time::Duration;

use indoc::indoc;
use lookup_core::cache::CACHE_SCHEMA_VERSION;
use lookup_core::client::LookupClient;
use lookup_core::config::{Config, HttpConfig};
use lookup_core::daemon::{DaemonBind, LookupRpcHandler, serve_with_handler};
use lookup_core::http::build_fetch_client_with;
use lookup_core::paid_fetch::{PaidEndpoints, PaidKeys};
use lookup_mcp::{FetchToolParams, LookupMcpServer};
use rstest::rstest;
use tempfile::Builder as TempDirBuilder;
use tokio::task::JoinHandle;
use tokio::time;
use unixd::cache::{Cache, Limits as CacheLimits};
use unixd::os::shutdown::Shutdown;
use unixd::protocol::Lifecycle;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

struct TestDaemon {
    socket_path: PathBuf,
    shutdown: Shutdown,
    task: Option<JoinHandle<Result<(), String>>>,
}

impl TestDaemon {
    async fn spawn(root: &Path, cfg: &Config) -> Result<Self, String> {
        let cache_dir = root.join("cache");
        let socket_path = root.join("lookup.sock");
        let cache = Cache::open(&cache_dir, CACHE_SCHEMA_VERSION, CacheLimits::default())
            .map_err(|err| err.to_string())?;
        let http_client = build_fetch_client_with(&cfg.http).map_err(|err| err.to_string())?;
        let handler = LookupRpcHandler::with_config(cache, http_client, cfg);
        let shutdown = Shutdown::new();
        let server_shutdown = shutdown.clone();
        let bind_socket = socket_path.clone();
        let daemon_task = tokio::spawn(async move {
            serve_with_handler(
                DaemonBind::Bound(bind_socket),
                handler,
                Lifecycle {
                    idle_timeout: Duration::ZERO,
                    drain_timeout: Duration::from_secs(2),
                    reclaim_on_idle: false,
                    reclaim_on_pressure: false,
                },
                &server_shutdown,
            )
            .await
            .map_err(|err| err.to_string())
        });
        let mut daemon = Self {
            socket_path,
            shutdown,
            task: Some(daemon_task),
        };
        for _ in 0..40 {
            if daemon.socket_path.exists() {
                break;
            }
            time::sleep(Duration::from_millis(10)).await;
        }
        if !daemon.socket_path.exists() {
            if daemon.task.as_ref().is_some_and(JoinHandle::is_finished)
                && let Some(task) = daemon.task.take()
            {
                return match task.await {
                    Ok(Err(err)) => Err(format!("daemon exited before socket appeared: {err}")),
                    Ok(Ok(())) => Err("daemon exited before socket appeared".to_owned()),
                    Err(join_err) => Err(join_err.to_string()),
                };
            }
            return Err("daemon socket failed to appear".to_owned());
        }
        Ok(daemon)
    }

    fn socket_path(&self) -> PathBuf {
        self.socket_path.clone()
    }

    async fn stop(mut self) -> Result<(), String> {
        self.shutdown.request();
        if let Some(task) = self.task.take() {
            let outcome = task
                .await
                .map_err(|err| format!("test daemon task panicked: {err}"))?;
            outcome.map_err(|err| format!("test daemon returned error: {err}"))?;
        }
        Ok(())
    }
}

impl Drop for TestDaemon {
    fn drop(&mut self) {
        self.shutdown.request();
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

#[tokio::test]
async fn mcp_fetch_routes_through_daemon_and_falls_back_when_unavailable() {
    let server = MockServer::start().await;
    let daemon_body = indoc! {"
        # Daemon Coalesced Page

        Fetched once through the local unixd daemon and shared across concurrent MCP calls with zero duplicate upstream hits.
    "};
    Mock::given(method("GET"))
        .and(path("/daemon-doc"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw(daemon_body.as_bytes().to_vec(), "text/markdown")
                .set_delay(Duration::from_millis(60)),
        )
        .expect(1)
        .mount(&server)
        .await;

    let fallback_body = indoc! {"
        # Direct Fallback Page

        Fetched directly when no unixd daemon listens on the configured socket path.
    "};
    Mock::given(method("GET"))
        .and(path("/fallback-doc"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw(fallback_body.as_bytes().to_vec(), "text/markdown"),
        )
        .expect(1)
        .mount(&server)
        .await;

    let tmp = TempDirBuilder::new()
        .prefix("lkp-mcp-")
        .tempdir_in("/tmp")
        .unwrap();
    let cfg = Config::default().with_http(HttpConfig::with_allow_private_hosts);
    let daemon = TestDaemon::spawn(tmp.path(), &cfg).await.unwrap();
    let socket_path = daemon.socket_path();

    let client_cache_dir = tmp.path().join("client-cache");
    let make_mcp = |sock: PathBuf| {
        let client = LookupClient::builder()
            .config(cfg.clone())
            .cache_root(client_cache_dir.clone())
            .daemon_socket(sock)
            .build()
            .unwrap();
        LookupMcpServer::new(client)
    };
    let mcp_a = make_mcp(socket_path.clone());
    let mcp_b = make_mcp(socket_path);
    let target_url = format!("{}/daemon-doc", server.uri());

    let (res_a, res_b) = tokio::join!(
        mcp_a.execute_fetch(FetchToolParams {
            url: Some(target_url.clone()),
            ..FetchToolParams::default()
        }),
        mcp_b.execute_fetch(FetchToolParams {
            url: Some(target_url.clone()),
            ..FetchToolParams::default()
        }),
    );
    assert_eq!(res_a.unwrap().is_error, Some(false));
    assert_eq!(res_b.unwrap().is_error, Some(false));

    // Subsequent call after completion also serves from daemon cache without
    // hitting upstream again (total upstream hits: 1).
    let res_c = mcp_a
        .execute_fetch(FetchToolParams {
            url: Some(target_url),
            ..FetchToolParams::default()
        })
        .await
        .unwrap();
    assert_eq!(res_c.is_error, Some(false));

    daemon.stop().await.unwrap();

    // With no daemon listening, MCP falls back cleanly to direct in-process
    // fetch.
    let mcp_fallback = make_mcp(tmp.path().join("missing.sock"));
    let fallback = mcp_fallback
        .execute_fetch(FetchToolParams {
            url: Some(format!("{}/fallback-doc", server.uri())),
            ..FetchToolParams::default()
        })
        .await
        .unwrap();
    assert_eq!(fallback.is_error, Some(false));
    assert_eq!(
        fallback.structured_content.unwrap()["method"],
        "direct-markdown"
    );
}

#[derive(Clone, Copy)]
enum BypassClientMode {
    WithoutCache,
    ExplicitKeys,
    CustomEndpoints,
}

#[rstest]
#[tokio::test]
async fn mcp_fetch_daemon_bypasses_without_cache_explicit_keys_and_custom_endpoints(
    #[values(
        BypassClientMode::WithoutCache,
        BypassClientMode::ExplicitKeys,
        BypassClientMode::CustomEndpoints
    )]
    mode: BypassClientMode,
) {
    let server = MockServer::start().await;
    let body = indoc! {"
        # Bypass Guard Page

        Each bypassed client fetches upstream directly.
    "};
    Mock::given(method("GET"))
        .and(path("/bypass-doc"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(body.as_bytes().to_vec(), "text/markdown"),
        )
        .expect(2)
        .mount(&server)
        .await;

    let tmp = TempDirBuilder::new()
        .prefix("lkp-byp-")
        .tempdir_in("/tmp")
        .unwrap();
    let cfg = Config::default().with_http(HttpConfig::with_allow_private_hosts);
    let daemon = TestDaemon::spawn(tmp.path(), &cfg).await.unwrap();
    let socket_path = daemon.socket_path();
    let url = format!("{}/bypass-doc", server.uri());

    // Warm the daemon cache through a routed default client first so the
    // bypass client under test can only trigger a second upstream hit if it
    // skips the daemon.
    let warmup = LookupClient::builder()
        .config(cfg.clone())
        .cache_root(tmp.path().join("c1"))
        .daemon_socket(socket_path.clone())
        .build()
        .unwrap();
    let warm_res = LookupMcpServer::new(warmup)
        .execute_fetch(FetchToolParams {
            url: Some(url.clone()),
            ..FetchToolParams::default()
        })
        .await
        .unwrap();
    assert_eq!(warm_res.is_error, Some(false));

    let client = match mode {
        BypassClientMode::WithoutCache => LookupClient::builder()
            .config(cfg)
            .without_cache()
            .daemon_socket(socket_path)
            .build()
            .unwrap(),
        BypassClientMode::ExplicitKeys => LookupClient::builder()
            .config(cfg)
            .cache_root(tmp.path().join("c3"))
            .keys(PaidKeys::default())
            .daemon_socket(socket_path)
            .build()
            .unwrap(),
        BypassClientMode::CustomEndpoints => LookupClient::builder()
            .config(cfg)
            .cache_root(tmp.path().join("c4"))
            .paid_endpoints(PaidEndpoints {
                exa: server.uri(),
                ..PaidEndpoints::default()
            })
            .daemon_socket(socket_path)
            .build()
            .unwrap(),
    };
    let res = LookupMcpServer::new(client)
        .execute_fetch(FetchToolParams {
            url: Some(url),
            ..FetchToolParams::default()
        })
        .await
        .unwrap();
    assert_eq!(res.is_error, Some(false));

    daemon.stop().await.unwrap();
    server.verify().await;
}
