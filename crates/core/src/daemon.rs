//! Optional per-user Unix-socket daemon built on `unixd` (`unixd-tokio`
//! + `unixd-service` + `unixd-os`) for cross-invocation request coalescing.

use std::{
    env,
    error::Error,
    ffi::OsString,
    fmt, fs, io,
    os::unix::net::UnixListener as StdUnixListener,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use reqwest::Client;
use serde::{Deserialize, Serialize};
use tokio::time;
use unixd::{
    cache::{Cache, Error as CacheError, Policy},
    os::{
        lock::{InstanceLock, LockError},
        private::{PathError, ensure_private_dir},
        runtime::RuntimeDir,
        shutdown::Shutdown,
        socket::{SocketProbe, bind_private_socket, probe_socket},
    },
    protocol::{Failure, Lifecycle, Limits, Protocol},
    service::{
        InstallError, InstallOptions, Service, adopt_activated_listener, install, uninstall,
    },
    tokio::{
        AsyncFlightError, AsyncRpcClient, AsyncRpcError, AsyncRpcHandler, AsyncRpcServer,
        AsyncSingleFlight,
    },
};

use crate::{
    cache::{
        CachePolicy, CacheStatus, CallTelemetry, MemoryHotCache, PaidMode,
        fetch_cache_key_for_options, fetch_cached_with_ttl_lazy, open_cache,
        open_cache_with_limits,
    },
    config::{Config, HttpConfig, PaidFetchProvider, TtlWindow},
    credentials::SecretBroker,
    fetch::{FetchError, FetchOptions, FetchResult, HostCapabilityCache, normalize_url},
    http::{HttpError, build_fetch_client, build_fetch_client_with},
    paid_fetch::{LazyPaidFetchOptions, LazyPaidKeys, PaidEndpoints},
    providers::firecrawl_search::KeylessPolicy,
    ssrf::{HostPolicy, check_url_syntax},
};

/// Wire protocol version spoken between `lookup` CLI and `lookup daemon`.
pub const LOOKUP_PROTOCOL: Protocol = Protocol::new(1);

/// Resolves the default Unix socket path for `lookup daemon`.
///
/// Respects `LOOKUP_SOCKET` when set and non-empty; otherwise uses the
/// service manager's socket path when available or `RuntimeDir::from_process`.
#[must_use]
pub fn default_socket_path() -> PathBuf {
    if let Some(override_path) = env::var_os("LOOKUP_SOCKET")
        && !override_path.is_empty()
    {
        return PathBuf::from(override_path);
    }
    let service = Service::new("lookup", LOOKUP_PROTOCOL);
    service.socket_path().unwrap_or_else(|_| {
        RuntimeDir::from_process("lookup").socket(&format!("{}.sock", service.label()))
    })
}

/// RPC request sent from the `lookup` CLI to `lookup daemon`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonRequest {
    /// Target URL to fetch.
    pub url: String,
    /// Timeout budget in milliseconds.
    pub timeout_ms: u64,
    /// Whether paid steps are disabled.
    pub no_paid: bool,
    /// Whether to bypass fresh cache reads and refresh from upstream.
    pub refresh: bool,
    /// Optional explicit paid provider override (`exa`, `perplexity`,
    /// `firecrawl`).
    #[serde(default)]
    pub provider: Option<String>,
    /// Ordered paid provider fallback list resolved by the caller's config.
    /// Empty means use the daemon's startup config order.
    #[serde(default)]
    pub paid_order: Vec<PaidFetchProvider>,
}

/// Wire error returned by [`LookupRpcHandler`] across `unixd`.
#[derive(Clone, Debug)]
pub struct DaemonFetchError {
    code: String,
    message: String,
    retryable: bool,
}

impl DaemonFetchError {
    /// Maps a [`FetchError`] and [`PaidMode`] into the canonical CLI/daemon
    /// error code, message, and retryability.
    #[must_use]
    pub fn from_fetch(error: &FetchError, paid: PaidMode) -> Self {
        match error {
            FetchError::InvalidUrl(url) => Self {
                code: "invalid_url".to_owned(),
                message: format!("invalid URL: {url}"),
                retryable: false,
            },
            FetchError::Http(HttpError::UnsupportedMedia { mime }) => {
                let message = match paid {
                    PaidMode::Disabled => format!(
                        "content type `{mime}` cannot be converted locally and `--no-paid` is set"
                    ),
                    PaidMode::Allowed => {
                        format!("content type `{mime}` cannot be converted locally")
                    }
                };
                Self {
                    code: "unsupported_content_type".to_owned(),
                    message,
                    retryable: false,
                }
            }
            FetchError::Http(HttpError::Timeout) => Self {
                code: "timeout".to_owned(),
                message: "request timed out".to_owned(),
                retryable: true,
            },
            FetchError::Http(HttpError::Transport(err)) => Self {
                code: "fetch_failed".to_owned(),
                message: err.to_string(),
                retryable: true,
            },
            FetchError::Http(HttpError::Status { status, url }) => Self {
                code: "fetch_failed".to_owned(),
                message: format!("HTTP {status} from {url}"),
                retryable: status.as_u16() == 429 || status.is_server_error(),
            },
            FetchError::ClientInit(err) => Self {
                code: "fetch_failed".to_owned(),
                message: err.to_string(),
                retryable: false,
            },
            FetchError::Barrier(barrier) => Self {
                code: "barrier_blocked".to_owned(),
                message: format!(
                    "blocked by {} {} barrier at {}",
                    barrier.vendor, barrier.category, barrier.url
                ),
                retryable: false,
            },
            FetchError::NoUsableContent => Self {
                code: "no_usable_content".to_owned(),
                message: FetchError::NoUsableContent.to_string(),
                retryable: false,
            },
            FetchError::PaidFailed(reason) => Self {
                code: "paid_step_failed".to_owned(),
                message: reason.clone(),
                retryable: false,
            },
            FetchError::Decision(reason) => Self {
                code: "decision_failed".to_owned(),
                message: reason.clone(),
                retryable: false,
            },
            FetchError::Daemon { code, message } => Self {
                code: code.clone(),
                message: message.clone(),
                retryable: false,
            },
        }
    }

    /// Consumes the error and returns `(code, message)`.
    #[must_use]
    pub fn into_parts(self) -> (String, String) {
        (self.code, self.message)
    }
}

impl fmt::Display for DaemonFetchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl Failure for DaemonFetchError {
    fn code(&self) -> &str {
        &self.code
    }

    fn retryable(&self) -> bool {
        self.retryable
    }
}

/// Async RPC handler coalescing concurrent `lookup fetch` requests for the
/// same cache key into one upstream fetch via
/// `unixd::tokio::AsyncSingleFlight`, backed by a bounded in-memory
/// [`MemoryHotCache`] and per-origin [`HostCapabilityCache`].
#[derive(Debug)]
pub struct LookupRpcHandler {
    cache: Cache,
    memory: Arc<MemoryHotCache>,
    host_cache: Arc<HostCapabilityCache>,
    secrets: Arc<SecretBroker>,
    endpoints: PaidEndpoints,
    client: Client,
    default_paid_order: Vec<PaidFetchProvider>,
    http: HttpConfig,
    fetch_ttl: TtlWindow,
    parallel_max_age_seconds: Option<u64>,
    firecrawl_keyless: KeylessPolicy,
    flights: Arc<AsyncSingleFlight<String, FetchResult, DaemonFetchError>>,
}

impl LookupRpcHandler {
    /// Creates a new handler sharing `cache` and `client` with compiled
    /// defaults.
    #[must_use]
    pub fn new(cache: Cache, client: Client) -> Self {
        Self::with_config(cache, client, &Config::default())
    }

    /// Creates a new handler sharing `cache`, `client`, and a startup-loaded
    /// paid fetch provider order.
    #[must_use]
    pub fn with_paid_order(
        cache: Cache,
        client: Client,
        default_paid_order: Vec<PaidFetchProvider>,
    ) -> Self {
        let config = Config::default().with_fetch(|f| f.with_paid(default_paid_order));
        Self::with_config(cache, client, &config)
    }

    /// Creates a new handler applying `config`'s paid order, HTTP bounds,
    /// memory hot tier, per-host capability cache, secret broker, and fetch
    /// cache TTL.
    #[must_use]
    pub fn with_config(cache: Cache, client: Client, config: &Config) -> Self {
        Self::with_secrets_and_endpoints(
            cache,
            client,
            config,
            Arc::new(SecretBroker::new(&config.secrets)),
            PaidEndpoints::default(),
        )
    }

    /// Creates a new handler with an explicit [`SecretBroker`] and
    /// [`PaidEndpoints`] (for tests and custom host embedding).
    #[must_use]
    pub fn with_secrets_and_endpoints(
        cache: Cache,
        client: Client,
        config: &Config,
        secrets: Arc<SecretBroker>,
        endpoints: PaidEndpoints,
    ) -> Self {
        Self {
            cache,
            memory: Arc::new(MemoryHotCache::new(config.cache.memory)),
            host_cache: Arc::new(HostCapabilityCache::new(config.http.host_cache_ttl)),
            secrets,
            endpoints,
            client,
            default_paid_order: config.fetch.paid.clone(),
            http: config.http.clone(),
            fetch_ttl: config.cache.ttl.fetch,
            parallel_max_age_seconds: config.parallel.max_age_seconds,
            firecrawl_keyless: KeylessPolicy::from_config(&config.firecrawl),
            flights: Arc::new(AsyncSingleFlight::new()),
        }
    }
}

struct ResolvedDaemonRequest {
    paid: PaidMode,
    only: Option<PaidFetchProvider>,
    order: Vec<PaidFetchProvider>,
    url: String,
    digest: String,
    refresh: bool,
    caller_timeout: Duration,
    options: FetchOptions,
}

impl LookupRpcHandler {
    fn resolve_request(
        &self,
        request: DaemonRequest,
    ) -> Result<ResolvedDaemonRequest, DaemonFetchError> {
        let paid = if request.no_paid { PaidMode::Disabled } else { PaidMode::Allowed };
        let only = match request.provider.as_deref() {
            Some(raw) => {
                Some(
                    raw.parse::<PaidFetchProvider>()
                        .map_err(|err| DaemonFetchError {
                            code: "invalid_provider".to_owned(),
                            message: err.to_string(),
                            retryable: false,
                        })?,
                )
            }
            None => None,
        };
        let order = if request.paid_order.is_empty() {
            self.default_paid_order.clone()
        } else {
            request.paid_order
        };
        let normalized =
            normalize_url(&request.url).map_err(|err| DaemonFetchError::from_fetch(&err, paid))?;
        let host_policy = HostPolicy::from_http(&self.http);
        check_url_syntax(&normalized, host_policy).map_err(|err| DaemonFetchError {
            code: "invalid_url".to_owned(),
            message: err.to_string(),
            retryable: false,
        })?;
        let max_timeout = self.http.timeout.max(Duration::from_secs(45));
        let caller_timeout = Duration::from_millis(request.timeout_ms.max(1)).min(max_timeout);
        let mut options =
            FetchOptions::from_http_config(&self.http, Some(Arc::clone(&self.host_cache)));
        options.timeout = caller_timeout.max(self.http.timeout);
        options.parallel_max_age_seconds = self.parallel_max_age_seconds;
        options.firecrawl_keyless = self.firecrawl_keyless;
        let digest = fetch_cache_key_for_options(&normalized, paid, only, &order, &options)
            .map_or_else(
                |_| normalized.as_str().to_owned(),
                |k| k.digest().to_owned(),
            );
        Ok(ResolvedDaemonRequest {
            paid,
            only,
            order,
            url: normalized.to_string(),
            digest,
            refresh: request.refresh,
            caller_timeout,
            options,
        })
    }
}

impl AsyncRpcHandler for LookupRpcHandler {
    type Request = DaemonRequest;
    type Response = FetchResult;
    type Error = DaemonFetchError;

    async fn handle(&self, request: DaemonRequest) -> Result<FetchResult, DaemonFetchError> {
        let resolved = self.resolve_request(request)?;
        if !resolved.refresh
            && let Some(mut hot_hit) = self.memory.get_fresh(&resolved.digest)
        {
            CallTelemetry::apply_cache_outcome(&mut hot_hit.telemetry, CacheStatus::Hit);
            return Ok(hot_hit);
        }
        let flight_key = format!("{}:refresh={}", resolved.digest, resolved.refresh);
        let policy = if resolved.refresh { CachePolicy::Refresh } else { CachePolicy::Normal };
        let ttl = Policy::new(self.fetch_ttl.fresh, self.fetch_ttl.stale);
        let client = self.client.clone();
        let cache = self.cache.clone();
        let memory = Arc::clone(&self.memory);
        let secrets = Arc::clone(&self.secrets);
        let endpoints = self.endpoints.clone();
        let caller_timeout = resolved.caller_timeout;
        let ResolvedDaemonRequest {
            paid,
            only,
            order,
            url,
            digest,
            refresh: _,
            caller_timeout: _,
            options,
        } = resolved;

        let Ok(outcome) = time::timeout(
            caller_timeout,
            self.flights.run(flight_key, move || async move {
                let paid_opts = LazyPaidFetchOptions {
                    order: &order,
                    only,
                    paid,
                    keys: LazyPaidKeys::Broker(&secrets),
                    endpoints: &endpoints,
                };
                let cached = fetch_cached_with_ttl_lazy(
                    &client, &cache, &url, &options, policy, ttl, &paid_opts,
                )
                .await
                .map_err(|err| DaemonFetchError::from_fetch(&err, paid))?;
                if let Some(remaining_fresh) = cached.remaining_fresh {
                    memory.insert(digest, cached.payload.clone(), remaining_fresh);
                }
                Ok(cached.payload)
            }),
        )
        .await
        else {
            return Err(DaemonFetchError {
                code: "timeout".to_owned(),
                message: "request timed out".to_owned(),
                retryable: true,
            });
        };

        match outcome {
            Ok(result) => Ok(result),
            Err(AsyncFlightError::Failed(error)) => Err((*error).clone()),
            Err(AsyncFlightError::Panicked) => Err(DaemonFetchError {
                code: "internal".to_owned(),
                message: "coalesced fetch task terminated unexpectedly".to_owned(),
                retryable: true,
            }),
        }
    }
}

/// How `lookup daemon serve` acquires its listening socket.
#[derive(Clone, Debug)]
pub enum DaemonBind {
    /// Adopt a verified socket activated by `launchd` / `systemd --user`.
    Activated,
    /// Bind a private `0600` socket at the given path under a verified
    /// instance lock, cleaning up the socket file on clean exit.
    Managed(PathBuf),
    /// Serve an already-bound listener (for tests).
    Bound(PathBuf),
}

/// Errors returned while running or managing `lookup daemon`.
#[derive(Debug)]
pub enum DaemonError {
    /// Service installation, uninstallation, or socket activation failed.
    Service(InstallError),
    /// Cache directory could not be opened safely.
    Cache(CacheError),
    /// HTTP client failed to initialize.
    Http(reqwest::Error),
    /// Underlying OS I/O or lock error.
    Io(io::Error),
    /// Another daemon instance already holds the socket or lock.
    AlreadyRunning,
    /// Socket directory or path is not private to the current user.
    UnsafePath,
}

impl fmt::Display for DaemonError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Service(err) => write!(f, "service manager error: {err}"),
            Self::Cache(err) => write!(f, "cache error: {err}"),
            Self::Http(err) => write!(f, "HTTP client error: {err}"),
            Self::Io(err) => write!(f, "daemon I/O error: {err}"),
            Self::AlreadyRunning => f.write_str("another lookup daemon is already running"),
            Self::UnsafePath => f.write_str("daemon socket directory is not private"),
        }
    }
}

impl Error for DaemonError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Service(err) => Some(err),
            Self::Cache(err) => Some(err),
            Self::Http(err) => Some(err),
            Self::Io(err) => Some(err),
            Self::AlreadyRunning | Self::UnsafePath => None,
        }
    }
}

/// Runs the async `unixd` RPC daemon until `SIGINT`, `SIGTERM`, `shutdown`, or
/// idle timeout.
///
/// # Errors
///
/// Returns [`DaemonError`] if socket acquisition, cache opening, or serving
/// fails.
pub async fn serve_daemon(
    bind: DaemonBind,
    cache_root: &Path,
    lifecycle: Lifecycle,
    shutdown: &Shutdown,
) -> Result<(), DaemonError> {
    serve_daemon_with_order(
        bind,
        cache_root,
        Config::default().fetch.paid,
        lifecycle,
        shutdown,
    )
    .await
}

/// Runs the async `unixd` RPC daemon using a startup-loaded paid fetch order.
///
/// # Errors
///
/// Returns [`DaemonError`] if socket acquisition, cache opening, or serving
/// fails.
pub async fn serve_daemon_with_order(
    bind: DaemonBind,
    cache_root: &Path,
    default_paid_order: Vec<PaidFetchProvider>,
    lifecycle: Lifecycle,
    shutdown: &Shutdown,
) -> Result<(), DaemonError> {
    let cache = open_cache(cache_root).map_err(DaemonError::Cache)?;
    let client = build_fetch_client().map_err(DaemonError::Http)?;
    let handler = LookupRpcHandler::with_paid_order(cache, client, default_paid_order);
    serve_with_handler_limits(bind, handler, lifecycle, Limits::default(), shutdown).await
}

/// Runs the async `unixd` RPC daemon applying every cache, paid-order,
/// lifecycle, and RPC limit from `config`.
///
/// # Errors
///
/// Returns [`DaemonError`] if socket acquisition, cache opening, or serving
/// fails.
pub async fn serve_daemon_with_config(
    bind: DaemonBind,
    cache_root: &Path,
    config: &Config,
    shutdown: &Shutdown,
) -> Result<(), DaemonError> {
    let cache =
        open_cache_with_limits(cache_root, config.cache.disk).map_err(DaemonError::Cache)?;
    let client = build_fetch_client_with(&config.http).map_err(DaemonError::Http)?;
    let handler = LookupRpcHandler::with_config(cache, client, config);
    serve_with_handler_limits(
        bind,
        handler,
        config.daemon.lifecycle(),
        config.daemon.limits(),
        shutdown,
    )
    .await
}

/// Serves an already-constructed [`LookupRpcHandler`] (used by tests with
/// injected clocks or clients).
///
/// # Errors
///
/// Returns [`DaemonError`] if acquiring or serving the socket fails.
pub async fn serve_with_handler(
    bind: DaemonBind,
    handler: LookupRpcHandler,
    lifecycle: Lifecycle,
    shutdown: &Shutdown,
) -> Result<(), DaemonError> {
    serve_with_handler_limits(bind, handler, lifecycle, Limits::default(), shutdown).await
}

async fn serve_with_handler_limits(
    bind: DaemonBind,
    handler: LookupRpcHandler,
    lifecycle: Lifecycle,
    limits: Limits,
    shutdown: &Shutdown,
) -> Result<(), DaemonError> {
    let (listener, _guard) = acquire_listener(bind)?;
    let server = AsyncRpcServer::new(handler, LOOKUP_PROTOCOL, limits);
    server
        .serve_std(listener, lifecycle, shutdown)
        .await
        .map_err(DaemonError::Io)
}

struct ManagedGuard {
    socket_path: Option<PathBuf>,
    _lock: Option<InstanceLock>,
}

impl Drop for ManagedGuard {
    fn drop(&mut self) {
        if let Some(path) = &self.socket_path {
            let _ = fs::remove_file(path);
        }
    }
}

fn map_path_err(error: PathError) -> DaemonError {
    match error {
        PathError::Io(io_err) => DaemonError::Io(io_err),
        PathError::UnsafePath | _ => DaemonError::UnsafePath,
    }
}

fn ensure_socket_dir(socket_path: &Path) -> Result<&Path, DaemonError> {
    let Some(dir) = socket_path.parent() else {
        return Err(DaemonError::UnsafePath);
    };
    ensure_private_dir(dir).map_err(map_path_err)?;
    Ok(dir)
}

fn acquire_listener(bind: DaemonBind) -> Result<(StdUnixListener, ManagedGuard), DaemonError> {
    match bind {
        DaemonBind::Activated => {
            let listener = adopt_activated_listener().map_err(map_path_err)?;
            Ok((
                listener,
                ManagedGuard {
                    socket_path: None,
                    _lock: None,
                },
            ))
        }
        DaemonBind::Managed(socket_path) => {
            let dir = ensure_socket_dir(&socket_path)?;
            let lock =
                InstanceLock::try_acquire(dir.join("daemon.lock")).map_err(|err| match err {
                    LockError::AlreadyHeld => DaemonError::AlreadyRunning,
                    LockError::Io(io_err) => DaemonError::Io(io_err),
                    LockError::UnsafePath | _ => DaemonError::UnsafePath,
                })?;
            match probe_socket(&socket_path).map_err(map_path_err)? {
                SocketProbe::Absent => {}
                SocketProbe::Stale => {
                    let _ = fs::remove_file(&socket_path);
                }
                SocketProbe::Live => return Err(DaemonError::AlreadyRunning),
            }
            let listener = bind_private_socket(&socket_path).map_err(map_path_err)?;
            Ok((
                listener,
                ManagedGuard {
                    socket_path: Some(socket_path),
                    _lock: Some(lock),
                },
            ))
        }
        DaemonBind::Bound(socket_path) => {
            ensure_socket_dir(&socket_path)?;
            let listener = bind_private_socket(&socket_path).map_err(map_path_err)?;
            Ok((
                listener,
                ManagedGuard {
                    socket_path: Some(socket_path),
                    _lock: None,
                },
            ))
        }
    }
}

/// Calls a running `lookup daemon` at `socket` when reachable; returns
/// `Ok(None)` when no daemon listens so callers fall back cleanly to in-process
/// `unixd-cache`.
///
/// # Errors
///
/// Returns a remote or transport error string when the daemon is listening and
/// reports a failure.
pub async fn try_daemon_fetch(
    socket: &Path,
    request: &DaemonRequest,
) -> Result<Option<FetchResult>, AsyncRpcError> {
    let client = AsyncRpcClient::new(socket, LOOKUP_PROTOCOL).with_deadline(
        Duration::from_millis(request.timeout_ms.max(1)).saturating_add(Duration::from_secs(5)),
    );
    match client.call::<DaemonRequest, FetchResult>(request).await {
        Ok(result) => Ok(Some(result)),
        Err(AsyncRpcError::Unavailable) => Ok(None),
        Err(error) => Err(error),
    }
}

/// Unit options without a process type, pressured exit, or transactions: the
/// daemon takes no activity transaction, so `launchd` must not treat it as idle
/// between them.
fn install_options() -> InstallOptions {
    let mut options = InstallOptions::new();
    options.process_type = None;
    options.pressured_exit = false;
    options
}

/// Installs the socket-activated `lookup` service unit (`launchd` on macOS,
/// `systemd --user` on Linux) pointing at the current executable.
///
/// # Errors
///
/// Returns [`DaemonError`] if locating the executable or installing the unit
/// fails.
pub fn install_service() -> Result<PathBuf, DaemonError> {
    let exe = env::current_exe().map_err(DaemonError::Io)?;
    let service = Service::new("lookup", LOOKUP_PROTOCOL);
    let args = [
        OsString::from("daemon"),
        OsString::from("serve"),
        OsString::from("--activated"),
    ];
    install(&service, &exe, &args, &install_options()).map_err(DaemonError::Service)?;
    service.socket_path().map_err(DaemonError::Service)
}

/// Uninstalls the socket-activated `lookup` service unit.
///
/// # Errors
///
/// Returns [`DaemonError::Service`] on unit removal failure.
pub fn uninstall_service() -> Result<(), DaemonError> {
    let service = Service::new("lookup", LOOKUP_PROTOCOL);
    uninstall(&service).map_err(DaemonError::Service)
}

#[cfg(test)]
mod tests {
    use super::install_options;

    #[test]
    fn install_options_keep_process_type_and_pressured_exit_off() {
        let options = install_options();
        assert_eq!(options.process_type, None);
        assert!(!options.pressured_exit);
    }
}
