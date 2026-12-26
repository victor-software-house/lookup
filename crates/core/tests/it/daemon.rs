//! Integration tests covering `lookup_core::daemon`: `DaemonFetchError`
//! mapping, `DaemonError` diagnostics, `LookupRpcHandler` hot cache and fault
//! paths, `DaemonBind::Managed` locking and stale socket cleanup, and
//! `try_daemon_fetch` fallback behavior.

use std::error::Error as _;
use std::io::Error as IoError;
use std::path::PathBuf;
use std::time::Duration;

use indoc::indoc;
use lookup_core::cache::{CACHE_SCHEMA_VERSION, CacheStatus, PaidMode};
use lookup_core::config::{Config, HttpConfig, PaidFetchProvider};
use lookup_core::daemon::{
    DaemonBind, DaemonError, DaemonFetchError, DaemonRequest, LookupRpcHandler,
    default_socket_path, serve_daemon, serve_daemon_with_config, serve_daemon_with_order,
    try_daemon_fetch,
};
use lookup_core::fetch::{BarrierError, FetchError};
use lookup_core::http::{HttpError, build_fetch_client_with};
use reqwest::StatusCode;
use rstest::rstest;
use tokio::time;
use unixd::cache::{Cache, Limits as CacheLimits};
use unixd::os::shutdown::Shutdown;
use unixd::protocol::{Failure as _, Lifecycle};
use unixd::tokio::AsyncRpcHandler as _;
use url::Url;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::common;

#[derive(Clone, Copy)]
enum Retryability {
    Retryable,
    NonRetryable,
}

impl Retryability {
    fn is_retryable(self) -> bool {
        matches!(self, Self::Retryable)
    }
}

fn target_url() -> Url {
    Url::parse("https://docs.example.test/page").unwrap()
}

#[rstest]
#[case::invalid_url(
    &FetchError::InvalidUrl("ftp://bad.test".to_owned()),
    PaidMode::Allowed,
    "invalid_url",
    Retryability::NonRetryable,
)]
#[case::unsupported_content_type_no_paid(
    &FetchError::Http(HttpError::UnsupportedMedia {
        mime: "application/pdf".to_owned(),
    }),
    PaidMode::Disabled,
    "unsupported_content_type",
    Retryability::NonRetryable,
)]
#[case::unsupported_content_type_paid(
    &FetchError::Http(HttpError::UnsupportedMedia {
        mime: "application/pdf".to_owned(),
    }),
    PaidMode::Allowed,
    "unsupported_content_type",
    Retryability::NonRetryable,
)]
#[case::timeout(
    &FetchError::Http(HttpError::Timeout),
    PaidMode::Allowed,
    "timeout",
    Retryability::Retryable,
)]
#[case::too_many_requests(
    &FetchError::Http(HttpError::Status {
        status: StatusCode::TOO_MANY_REQUESTS,
        url: target_url(),
    }),
    PaidMode::Allowed,
    "fetch_failed",
    Retryability::Retryable,
)]
#[case::service_unavailable(
    &FetchError::Http(HttpError::Status {
        status: StatusCode::SERVICE_UNAVAILABLE,
        url: target_url(),
    }),
    PaidMode::Allowed,
    "fetch_failed",
    Retryability::Retryable,
)]
#[case::not_found(
    &FetchError::Http(HttpError::Status {
        status: StatusCode::NOT_FOUND,
        url: target_url(),
    }),
    PaidMode::Allowed,
    "fetch_failed",
    Retryability::NonRetryable,
)]
fn daemon_fetch_error_maps_http_and_invalid_url_variants(
    #[case] err: &FetchError,
    #[case] paid: PaidMode,
    #[case] expected_code: &str,
    #[case] retryability: Retryability,
) {
    let mapped = DaemonFetchError::from_fetch(err, paid);
    assert_eq!(mapped.code(), expected_code);
    assert_eq!(mapped.retryable(), retryability.is_retryable());
    assert_ne!(mapped.to_string(), "");
    let (code, message) = mapped.into_parts();
    assert_eq!(code, expected_code);
    assert_ne!(message, "");
}

#[rstest]
#[case::barrier(
    &FetchError::Barrier(Box::new(BarrierError {
        vendor: "cloudflare".to_owned(),
        category: "challenge".to_owned(),
        url: target_url(),
    })),
    "barrier_blocked",
    Retryability::NonRetryable,
)]
#[case::no_usable_content(
    &FetchError::NoUsableContent,
    "no_usable_content",
    Retryability::NonRetryable,
)]
#[case::paid_failed(
    &FetchError::PaidFailed("missing key".to_owned()),
    "paid_step_failed",
    Retryability::NonRetryable,
)]
#[case::decision(
    &FetchError::Decision("invalid decision".to_owned()),
    "decision_failed",
    Retryability::NonRetryable,
)]
#[case::daemon(
    &FetchError::Daemon {
        code: "remote_err".to_owned(),
        message: "remote failure".to_owned(),
    },
    "remote_err",
    Retryability::NonRetryable,
)]
fn daemon_fetch_error_maps_barrier_paid_decision_and_daemon_variants(
    #[case] err: &FetchError,
    #[case] expected_code: &str,
    #[case] retryability: Retryability,
) {
    let mapped = DaemonFetchError::from_fetch(err, PaidMode::Allowed);
    assert_eq!(mapped.code(), expected_code);
    assert_eq!(mapped.retryable(), retryability.is_retryable());
    assert_ne!(mapped.to_string(), "");
    let (code, message) = mapped.into_parts();
    assert_eq!(code, expected_code);
    assert_ne!(message, "");
}

#[test]
fn daemon_error_display_and_source_cover_variants() {
    let io_err = DaemonError::Io(IoError::other("disk full"));
    assert_eq!(io_err.to_string(), "daemon I/O error: disk full");
    assert!(io_err.source().is_some());

    let running = DaemonError::AlreadyRunning;
    assert_eq!(
        running.to_string(),
        "another lookup daemon is already running"
    );
    assert!(running.source().is_none());

    let unsafe_path = DaemonError::UnsafePath;
    assert_eq!(
        unsafe_path.to_string(),
        "daemon socket directory is not private"
    );
    assert!(unsafe_path.source().is_none());

    assert_ne!(default_socket_path().as_os_str(), "");
}

#[tokio::test]
async fn rpc_handler_rejects_ssrf_and_unknown_provider() {
    let server = MockServer::start().await;
    let tmp = common::short_temp_dir();
    let cache = Cache::open(
        tmp.path().join("cache"),
        CACHE_SCHEMA_VERSION,
        CacheLimits::default(),
    )
    .unwrap();

    let default_client = build_fetch_client_with(&HttpConfig::default()).unwrap();
    let strict_handler = LookupRpcHandler::new(cache.clone(), default_client.clone());
    let ssrf_err = strict_handler
        .handle(DaemonRequest {
            url: format!("{}/hot", server.uri()),
            timeout_ms: 5_000,
            no_paid: true,
            refresh: false,
            provider: None,
            paid_order: Vec::new(),
        })
        .await
        .unwrap_err();
    assert_eq!(ssrf_err.code(), "invalid_url");
    assert!(!ssrf_err.retryable());

    let ordered_handler =
        LookupRpcHandler::with_paid_order(cache, default_client, vec![PaidFetchProvider::Exa]);
    let bad_provider = ordered_handler
        .handle(DaemonRequest {
            url: format!("{}/hot", server.uri()),
            timeout_ms: 5_000,
            no_paid: true,
            refresh: false,
            provider: Some("unknown-provider".to_owned()),
            paid_order: Vec::new(),
        })
        .await
        .unwrap_err();
    assert_eq!(bad_provider.code(), "invalid_provider");
    assert!(!bad_provider.retryable());
}

#[tokio::test]
async fn rpc_handler_serves_hot_memory_hits_and_maps_timeout_and_upstream_404() {
    let server = MockServer::start().await;
    let body = indoc! {"
        # Hot Tier Document

        Markdown content served once from upstream and subsequently returned from the daemon in-memory hot cache.
    "};
    Mock::given(method("GET"))
        .and(path("/hot"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(body.as_bytes().to_vec(), "text/markdown"),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/slow"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw(body.as_bytes().to_vec(), "text/markdown")
                .set_delay(Duration::from_millis(250)),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/missing"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;

    let tmp = common::short_temp_dir();
    let cache = Cache::open(
        tmp.path().join("cache"),
        CACHE_SCHEMA_VERSION,
        CacheLimits::default(),
    )
    .unwrap();
    let cfg = Config::default().with_http(HttpConfig::with_allow_private_hosts);
    let local_client = build_fetch_client_with(&cfg.http).unwrap();
    let handler = LookupRpcHandler::with_config(cache, local_client, &cfg);

    let req = DaemonRequest {
        url: format!("{}/hot", server.uri()),
        timeout_ms: 5_000,
        no_paid: true,
        refresh: false,
        provider: None,
        paid_order: vec![PaidFetchProvider::Exa],
    };
    let first = handler.handle(req.clone()).await.unwrap();
    assert_eq!(first.body, body);

    let second = handler.handle(req).await.unwrap();
    assert_eq!(second.body, body);
    assert_eq!(
        second.telemetry.as_ref().map(|t| t.cache_status),
        Some(CacheStatus::Hit)
    );
    server.verify().await;

    let timed_out = handler
        .handle(DaemonRequest {
            url: format!("{}/slow", server.uri()),
            timeout_ms: 20,
            no_paid: true,
            refresh: false,
            provider: None,
            paid_order: Vec::new(),
        })
        .await
        .unwrap_err();
    assert_eq!(timed_out.code(), "timeout");
    assert!(timed_out.retryable());

    let missing = handler
        .handle(DaemonRequest {
            url: format!("{}/missing", server.uri()),
            timeout_ms: 5_000,
            no_paid: true,
            refresh: false,
            provider: None,
            paid_order: Vec::new(),
        })
        .await
        .unwrap_err();
    assert_eq!(missing.code(), "fetch_failed");
    assert!(!missing.retryable());
}

#[tokio::test]
async fn managed_daemon_rejects_unsafe_paths_and_returns_none_when_absent() {
    let tmp = common::short_temp_dir();
    let cache_dir = tmp.path().join("cache");

    let absent = tmp.path().join("absent.sock");
    let probe = try_daemon_fetch(
        &absent,
        &DaemonRequest {
            url: "https://docs.example.test/page".to_owned(),
            timeout_ms: 2_000,
            no_paid: true,
            refresh: false,
            provider: None,
            paid_order: Vec::new(),
        },
    )
    .await
    .unwrap();
    assert!(probe.is_none());

    let unsafe_dir = common::create_symlink_dir(tmp.path(), "link-dir");
    let shutdown = Shutdown::new();
    let unsafe_err = serve_daemon(
        DaemonBind::Managed(unsafe_dir.join("lookup.sock")),
        &cache_dir,
        Lifecycle::default(),
        &shutdown,
    )
    .await
    .unwrap_err();
    assert!(matches!(unsafe_err, DaemonError::UnsafePath));

    let root_err = serve_daemon_with_order(
        DaemonBind::Managed(PathBuf::from("/")),
        &cache_dir,
        vec![PaidFetchProvider::Exa],
        Lifecycle::default(),
        &shutdown,
    )
    .await
    .unwrap_err();
    assert!(matches!(root_err, DaemonError::UnsafePath));
}

#[tokio::test]
async fn managed_daemon_blocks_duplicates_propagates_rpc_errors_and_cleans_stale_socket() {
    let tmp = common::short_temp_dir();
    let cache_dir = tmp.path().join("cache");
    let run_dir = tmp.path().join("run");
    let sock_path = run_dir.join("lookup.sock");
    let cfg = Config::default()
        .with_http(HttpConfig::with_allow_private_hosts)
        .with_daemon(|d| {
            d.with_idle_timeout(Duration::ZERO)
                .with_drain_timeout(Duration::from_secs(2))
        });

    let live_shutdown = Shutdown::new();
    let server_shutdown = live_shutdown.clone();
    let server_sock = sock_path.clone();
    let server_cache = cache_dir.clone();
    let server_cfg = cfg.clone();
    let task = tokio::spawn(async move {
        serve_daemon_with_config(
            DaemonBind::Managed(server_sock),
            &server_cache,
            &server_cfg,
            &server_shutdown,
        )
        .await
    });

    for _ in 0..50 {
        if sock_path.exists() {
            break;
        }
        time::sleep(Duration::from_millis(10)).await;
    }
    assert!(sock_path.exists(), "managed daemon socket failed to appear");

    let dup_shutdown = Shutdown::new();
    let dup_err = serve_daemon_with_config(
        DaemonBind::Managed(sock_path.clone()),
        &cache_dir,
        &cfg,
        &dup_shutdown,
    )
    .await
    .unwrap_err();
    assert!(matches!(dup_err, DaemonError::AlreadyRunning));

    let rpc_err = try_daemon_fetch(
        &sock_path,
        &DaemonRequest {
            url: "https://docs.example.test/page".to_owned(),
            timeout_ms: 2_000,
            no_paid: true,
            refresh: false,
            provider: Some("bad-provider".to_owned()),
            paid_order: Vec::new(),
        },
    )
    .await
    .unwrap_err();
    assert_ne!(rpc_err.to_string(), "");

    live_shutdown.request();
    let served = task.await.unwrap();
    served.unwrap();
    assert!(!sock_path.exists(), "ManagedGuard must remove socket file");

    common::create_stale_socket(&sock_path);
    let restart_shutdown = Shutdown::new();
    let restart_flag = restart_shutdown.clone();
    let restart_sock = sock_path.clone();
    let restart_task = tokio::spawn(async move {
        serve_daemon_with_config(
            DaemonBind::Managed(restart_sock),
            &cache_dir,
            &cfg,
            &restart_flag,
        )
        .await
    });
    for _ in 0..50 {
        if run_dir.join("daemon.lock").exists() {
            break;
        }
        time::sleep(Duration::from_millis(10)).await;
    }
    restart_shutdown.request();
    let restarted = restart_task.await.unwrap();
    restarted.unwrap();
}
