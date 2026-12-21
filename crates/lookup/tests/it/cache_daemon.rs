//! Integration tests for `unixd-cache` disk caching, stale-if-error policy,
//! `lookup cache` CLI subcommands, and `unixd` async daemon coalescing.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use indoc::formatdoc;
use lookup::cache::{CACHE_SCHEMA_VERSION, CachePolicy, PaidMode, fetch_cached};
use lookup::config::{Config, HttpConfig};
use lookup::daemon::{
    DaemonBind, DaemonRequest, LookupRpcHandler, serve_with_handler, try_daemon_fetch,
};
use lookup::fetch::{FetchOptions, FetchResult};
use lookup::http::build_fetch_client_with;
use lookup::ssrf::HostPolicy;
use serde_json::Value;
use tokio::task::{JoinHandle, spawn_blocking};
use tokio::time;
use unixd::cache::{Cache, Limits as CacheLimits, ManualClock};
use unixd::os::shutdown::Shutdown;
use unixd::protocol::Lifecycle;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::common;

struct TestDaemon {
    socket_path: PathBuf,
    shutdown: Shutdown,
    task: Option<JoinHandle<()>>,
}

impl TestDaemon {
    async fn spawn(root: &Path) -> Self {
        let cache_dir = root.join("cache");
        let socket_path = root.join("lookup.sock");
        let cache = Cache::open(&cache_dir, CACHE_SCHEMA_VERSION, CacheLimits::default()).unwrap();
        let handler = local_daemon_handler(cache);
        let shutdown = Shutdown::new();
        let server_shutdown = shutdown.clone();
        let bind_socket = socket_path.clone();
        let task = tokio::spawn(async move {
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
            .unwrap();
        });
        let daemon = Self {
            socket_path,
            shutdown,
            task: Some(task),
        };
        for _ in 0..50 {
            if daemon.socket_path.exists() {
                break;
            }
            time::sleep(Duration::from_millis(10)).await;
        }
        assert!(
            daemon.socket_path.exists(),
            "test daemon socket failed to appear"
        );
        daemon
    }

    fn socket_path(&self) -> PathBuf {
        self.socket_path.clone()
    }

    async fn stop(mut self) -> Result<(), String> {
        self.shutdown.request();
        if let Some(task) = self.task.take() {
            task.await
                .map_err(|err| format!("test daemon task panicked: {err}"))?;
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

async fn daemon_fetch(socket_path: &Path, req: &DaemonRequest) -> FetchResult {
    let maybe_reply = try_daemon_fetch(socket_path, req).await.unwrap();
    maybe_reply.unwrap()
}

fn local_fetch_options() -> FetchOptions {
    FetchOptions {
        host_policy: HostPolicy::AllowPrivate,
        ..FetchOptions::default()
    }
}

fn local_daemon_handler(cache: Cache) -> LookupRpcHandler {
    let mut config = Config::default();
    config.http.allow_private_hosts = true;
    let client = build_fetch_client_with(&HttpConfig {
        allow_private_hosts: true,
        ..HttpConfig::default()
    })
    .unwrap();
    LookupRpcHandler::with_config(cache, client, &config)
}

fn short_tempdir() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix("lkp-")
        .tempdir_in("/tmp")
        .unwrap()
}

fn lookup_cmd(cache_dir: &Path, socket_path: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_lookup"));
    for var in [
        "CLICOLOR",
        "CLICOLOR_FORCE",
        "FORCE_COLOR",
        "NO_COLOR",
        "COLORTERM",
    ] {
        cmd.env_remove(var);
    }
    cmd.env("LOOKUP_CACHE_DIR", cache_dir);
    cmd.env("LOOKUP_SOCKET", socket_path);
    cmd
}

fn sample_markdown(label: &str) -> String {
    formatdoc! {"
        # {label}

        Complete technical documentation stored in unixd-cache and served without hitting the upstream server a second time.
    "}
}

#[tokio::test]
async fn second_identical_fetch_hits_cache_with_zero_extra_network_calls() {
    let server = MockServer::start().await;
    let body = sample_markdown("Cached Document");
    Mock::given(method("GET"))
        .and(path("/cached"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(body.as_bytes().to_vec(), "text/markdown"),
        )
        .expect(1)
        .mount(&server)
        .await;

    let tmp = short_tempdir();
    let cache = Cache::open(
        tmp.path().join("cache"),
        CACHE_SCHEMA_VERSION,
        CacheLimits::default(),
    )
    .unwrap();
    let url = format!("{}/cached", server.uri());

    let first = fetch_cached(
        &cache,
        &url,
        &local_fetch_options(),
        CachePolicy::Normal,
        PaidMode::Allowed,
    )
    .await
    .unwrap();
    let second = fetch_cached(
        &cache,
        &url,
        &local_fetch_options(),
        CachePolicy::Normal,
        PaidMode::Allowed,
    )
    .await
    .unwrap();

    assert_eq!(first.body, body);
    assert_eq!(second.body, body);
    server.verify().await;
}

#[tokio::test]
async fn stale_cache_serves_on_503_but_never_on_404() {
    let server = MockServer::start().await;
    let body = sample_markdown("Stale Eligible");
    Mock::given(method("GET"))
        .and(path("/flaky"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(body.as_bytes().to_vec(), "text/markdown"),
        )
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/flaky"))
        .respond_with(ResponseTemplate::new(503))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/flaky"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;

    let tmp = short_tempdir();
    let clock = Arc::new(ManualClock::new(1_000_000));
    let cache = Cache::with_clock(
        tmp.path().join("cache"),
        CACHE_SCHEMA_VERSION,
        CacheLimits::default(),
        Arc::clone(&clock),
    )
    .unwrap();
    let url = format!("{}/flaky", server.uri());

    let fresh = fetch_cached(
        &cache,
        &url,
        &local_fetch_options(),
        CachePolicy::Normal,
        PaidMode::Allowed,
    )
    .await
    .unwrap();
    assert_eq!(fresh.body, body);

    // Advance past the 1-day fresh window into the 7-day stale window.
    clock.advance(Duration::from_hours(36));

    // 503 serves stale with an explanatory note.
    let stale = fetch_cached(
        &cache,
        &url,
        &local_fetch_options(),
        CachePolicy::Normal,
        PaidMode::Allowed,
    )
    .await
    .unwrap();
    assert_eq!(stale.body, body);
    let stale_notes: Vec<String> = stale
        .notes
        .iter()
        .map(|n| n.replace(&server.uri(), "http://origin.test"))
        .collect();
    insta::assert_json_snapshot!("cache_stale_503_notes", stale_notes);

    // 404 is not transient and must NOT serve stale.
    let err = fetch_cached(
        &cache,
        &url,
        &local_fetch_options(),
        CachePolicy::Normal,
        PaidMode::Allowed,
    )
    .await
    .unwrap_err();
    insta::assert_snapshot!(
        "cache_stale_404_error",
        err.to_string().replace(&server.uri(), "http://origin.test")
    );
}

#[tokio::test]
async fn daemon_coalesces_eight_concurrent_fetches_into_one_upstream_request() {
    let server = MockServer::start().await;
    let body = sample_markdown("Coalesced Page");
    Mock::given(method("GET"))
        .and(path("/coalesce"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw(body.as_bytes().to_vec(), "text/markdown")
                .set_delay(Duration::from_millis(80)),
        )
        .expect(1)
        .mount(&server)
        .await;

    let tmp = short_tempdir();
    let daemon = TestDaemon::spawn(tmp.path()).await;
    let socket_path = daemon.socket_path();

    let target = format!("{}/coalesce", server.uri());
    let mut rpc_tasks = Vec::new();
    for _ in 0..8 {
        let sock = socket_path.clone();
        let req = DaemonRequest {
            url: target.clone(),
            timeout_ms: 10_000,
            no_paid: true,
            refresh: false,
            provider: None,
            paid_order: Vec::new(),
        };
        rpc_tasks.push(tokio::spawn(async move { daemon_fetch(&sock, &req).await }));
    }
    for task in rpc_tasks {
        let reply = task.await.unwrap();
        assert_eq!(reply.body, body);
    }
    server.verify().await;

    daemon.stop().await.unwrap();
}

#[tokio::test]
async fn daemon_does_not_coalesce_refresh_into_in_flight_normal_fetch() {
    let server = MockServer::start().await;
    let first_body = sample_markdown("First Response");
    let refreshed_body = sample_markdown("Refreshed Response");
    Mock::given(method("GET"))
        .and(path("/refresh-race"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw(first_body.as_bytes().to_vec(), "text/markdown")
                .set_delay(Duration::from_millis(250)),
        )
        .up_to_n_times(1)
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/refresh-race"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw(refreshed_body.as_bytes().to_vec(), "text/markdown"),
        )
        .expect(1)
        .mount(&server)
        .await;

    let tmp = short_tempdir();
    let daemon = TestDaemon::spawn(tmp.path()).await;
    let socket_path = daemon.socket_path();

    let target = format!("{}/refresh-race", server.uri());
    let sock_normal = socket_path.clone();
    let req_normal = DaemonRequest {
        url: target.clone(),
        timeout_ms: 10_000,
        no_paid: true,
        refresh: false,
        provider: None,
        paid_order: Vec::new(),
    };
    let sock_refresh = socket_path.clone();
    let req_refresh = DaemonRequest {
        url: target,
        timeout_ms: 10_000,
        no_paid: true,
        refresh: true,
        provider: None,
        paid_order: Vec::new(),
    };

    let t_normal = tokio::spawn(async move { daemon_fetch(&sock_normal, &req_normal).await });
    // Wait until the normal request has actually reached upstream (and holds
    // the per-key cache lock) before sending `--refresh`.
    for _ in 0..200 {
        if server
            .received_requests()
            .await
            .is_some_and(|reqs| !reqs.is_empty())
        {
            break;
        }
        time::sleep(Duration::from_millis(5)).await;
    }
    let t_refresh = tokio::spawn(async move { daemon_fetch(&sock_refresh, &req_refresh).await });

    assert_eq!(t_normal.await.unwrap().body, first_body);
    assert_eq!(t_refresh.await.unwrap().body, refreshed_body);
    server.verify().await;

    daemon.stop().await.unwrap();
}

#[tokio::test]
async fn cache_cli_path_prune_and_clear_work_without_running_daemon() {
    let server = MockServer::start().await;
    let body = sample_markdown("CLI Cache Entry");
    Mock::given(method("GET"))
        .and(path("/item"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(body.into_bytes(), "text/markdown"))
        .mount(&server)
        .await;

    let tmp = short_tempdir();
    let cache_dir = tmp.path().join("cache");
    let absent_sock = tmp.path().join("absent.sock");
    let cfg_path = common::write_private_hosts_config(tmp.path());
    let target = format!("{}/item", server.uri());

    let fetched = lookup_cmd(&cache_dir, &absent_sock)
        .env("LOOKUP_CONFIG", &cfg_path)
        .args(["fetch", &target, "--format", "json"])
        .output()
        .unwrap();
    assert!(
        fetched.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&fetched.stderr)
    );

    let path_out = lookup_cmd(&cache_dir, &absent_sock)
        .args(["cache", "path", "--format", "json"])
        .output()
        .unwrap();
    assert!(path_out.status.success());
    let path_json: Value = serde_json::from_slice(&path_out.stdout).unwrap();
    assert_eq!(path_json["entries"], 1);

    let prune_out = lookup_cmd(&cache_dir, &absent_sock)
        .args(["cache", "prune", "--format", "json"])
        .output()
        .unwrap();
    assert!(prune_out.status.success());

    let clear_out = lookup_cmd(&cache_dir, &absent_sock)
        .args(["cache", "clear", "--format", "json"])
        .output()
        .unwrap();
    assert!(clear_out.status.success());

    let after_clear = lookup_cmd(&cache_dir, &absent_sock)
        .args(["cache", "path", "--format", "json"])
        .output()
        .unwrap();
    let after_json: Value = serde_json::from_slice(&after_clear.stdout).unwrap();
    assert_eq!(after_json["entries"], 0);
}

#[tokio::test]
async fn daemon_cli_serve_managed_handles_rpc_and_idle_exit_and_activated_errors() {
    let server = MockServer::start().await;
    let body = sample_markdown("Managed CLI Daemon");
    Mock::given(method("GET"))
        .and(path("/managed"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(body.as_bytes().to_vec(), "text/markdown"),
        )
        .mount(&server)
        .await;

    let tmp = short_tempdir();
    let cache_dir = tmp.path().join("cache");
    let sock_path = tmp.path().join("run").join("lookup.sock");
    let cfg_path = common::write_file(
        tmp.path(),
        "daemon.toml",
        indoc::indoc! {r#"
            [http]
            allow_private_hosts = true

            [daemon]
            idle_timeout = "1s"
            drain_timeout = "1s"
        "#},
    );

    // 1. `--activated` without launchd/systemd activated socket exits cleanly
    //    with error.
    let activated_err = lookup_cmd(&cache_dir, &sock_path)
        .env("LOOKUP_CONFIG", &cfg_path)
        .args(["daemon", "serve", "--activated", "--format", "json"])
        .output()
        .unwrap();
    assert!(!activated_err.status.success());

    // 2. Managed `lookup daemon serve --socket ...` answers a live RPC fetch
    //    and exits 0 automatically when the 1s idle timeout elapses.
    let child = lookup_cmd(&cache_dir, &sock_path)
        .env("LOOKUP_CONFIG", &cfg_path)
        .args([
            "daemon",
            "serve",
            "--socket",
            sock_path.to_str().unwrap(),
            "--format",
            "json",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    for _ in 0..80 {
        if sock_path.exists() {
            break;
        }
        time::sleep(Duration::from_millis(25)).await;
    }
    assert!(sock_path.exists(), "CLI daemon socket did not appear");

    let rpc = try_daemon_fetch(
        &sock_path,
        &DaemonRequest {
            url: format!("{}/managed", server.uri()),
            timeout_ms: 5_000,
            no_paid: true,
            refresh: false,
            provider: None,
            paid_order: Vec::new(),
        },
    )
    .await
    .unwrap()
    .expect("daemon should respond over managed socket");
    assert_eq!(rpc.body, body);

    let joined = spawn_blocking(move || child.wait_with_output())
        .await
        .unwrap();
    let output = joined.unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stopped: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(stopped["status"], "stopped");
}
