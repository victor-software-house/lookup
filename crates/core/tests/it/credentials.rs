//! Integration tests for `LKP-013`: layered credential resolution,
//! single-flighted `secrets.command` coalescing and timeout,
//! `$CREDENTIALS_DIRECTORY`, pluggable `KeystoreBackend`, zeroized
//! `unixd-secrets` caching and invalidation, zero-leak status reporting, and
//! daemon RPC resolution without process env vars.

use std::collections::HashMap;
use std::fs;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use indoc::{formatdoc, indoc};
use lookup_core::cache::open_cache;
use lookup_core::config::{Config, HttpConfig, PaidFetchProvider, SecretsConfig};
use lookup_core::credentials::{
    CredentialError, KeystoreBackend, KeystoreRead, ProviderKey, SecretBroker, read_secret_line,
};
use lookup_core::daemon::{DaemonRequest, LookupRpcHandler};
use lookup_core::http::build_fetch_client_with;
use lookup_core::paid_fetch::PaidEndpoints;
use serde_json::json;
use unixd::secrets::SecretLimits;
use unixd::tokio::AsyncRpcHandler as _;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::common;

#[derive(Debug, Default)]
struct MemoryKeystore {
    entries: Mutex<HashMap<(String, String), String>>,
    reads: AtomicUsize,
}

impl MemoryKeystore {
    fn read_count(&self) -> usize {
        self.reads.load(Ordering::SeqCst)
    }
}

impl KeystoreBackend for MemoryKeystore {
    fn label(&self) -> &'static str {
        "memory-keystore"
    }

    fn get<'a>(
        &'a self,
        service: &'a str,
        account: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<Option<KeystoreRead>, CredentialError>> + Send + 'a>>
    {
        let service = service.to_owned();
        let account = account.to_owned();
        Box::pin(async move {
            self.reads.fetch_add(1, Ordering::SeqCst);
            let value = self
                .entries
                .lock()
                .map_err(|err| CredentialError::Backend(err.to_string()))?
                .get(&(service, account))
                .cloned();
            Ok(value.map(|secret| KeystoreRead {
                secret,
                backend: "memory-keystore",
            }))
        })
    }

    fn set<'a>(
        &'a self,
        service: &'a str,
        account: &'a str,
        secret: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<&'static str, CredentialError>> + Send + 'a>> {
        let service = service.to_owned();
        let account = account.to_owned();
        let secret = secret.to_owned();
        Box::pin(async move {
            self.entries
                .lock()
                .map_err(|err| CredentialError::Backend(err.to_string()))?
                .insert((service, account), secret);
            Ok("memory-keystore")
        })
    }

    fn delete<'a>(
        &'a self,
        service: &'a str,
        account: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<bool, CredentialError>> + Send + 'a>> {
        let service = service.to_owned();
        let account = account.to_owned();
        Box::pin(async move {
            let existed = self
                .entries
                .lock()
                .map_err(|err| CredentialError::Backend(err.to_string()))?
                .remove(&(service, account))
                .is_some();
            Ok(existed)
        })
    }
}

#[tokio::test]
async fn keystore_round_trip_status_redaction_and_unixd_secrets_caching() {
    let keystore = Arc::new(MemoryKeystore::default());
    let cfg = SecretsConfig {
        limits: SecretLimits {
            sweep_every: Duration::ZERO,
            ..SecretLimits::default()
        },
        ..SecretsConfig::default()
    };
    let backend_clone = Arc::clone(&keystore);
    let backend: Arc<dyn KeystoreBackend> = backend_clone;
    let broker = SecretBroker::with_backend(&cfg, backend).without_process_env();

    let secret_value = "sk-super-secret-exa-token-999";
    let backend_label = broker
        .set_secret_from_reader(ProviderKey::Exa, format!("  {secret_value}\n").as_bytes())
        .await
        .unwrap();
    assert_eq!(backend_label, "memory-keystore");

    // First resolve hits the in-memory `unixd-secrets` cache (0 keystore
    // reads).
    assert_eq!(
        broker.resolve_key(ProviderKey::Exa).await.as_deref(),
        Some(secret_value)
    );
    assert_eq!(keystore.read_count(), 0);

    // Status reports configured source without leaking a single byte of the
    // secret.
    let status = broker.status().await;
    let status_json = serde_json::to_string(&status).unwrap();
    assert!(!status_json.contains(secret_value));
    let exa_row = status
        .iter()
        .find(|row| row.provider == ProviderKey::Exa)
        .unwrap();
    assert!(exa_row.configured);
    assert_eq!(exa_row.source, "memory-keystore");

    // Debug formatting redacts KeystoreRead and SecretBroker cleanly.
    let dbg_read = format!(
        "{:?}",
        KeystoreRead {
            secret: secret_value.to_owned(),
            backend: "memory-keystore",
        }
    );
    assert_eq!(
        dbg_read,
        r#"KeystoreRead { backend: "memory-keystore", secret: "<redacted>" }"#
    );

    // Deleting removes both keystore entry and `unixd-secrets` RAM cache entry.
    assert!(broker.delete_secret(ProviderKey::Exa).await.unwrap());
    assert!(!broker.delete_secret(ProviderKey::Exa).await.unwrap());
    assert_eq!(broker.resolve_key(ProviderKey::Exa).await, None);

    // Blank and oversized stdin lines are rejected cleanly.
    assert!(matches!(
        read_secret_line(b"   \n".as_slice()),
        Err(CredentialError::EmptySecret)
    ));
    assert!(matches!(
        read_secret_line("x".repeat(9_000).as_bytes()),
        Err(CredentialError::Backend(_))
    ));
}

#[tokio::test]
async fn secrets_command_single_flights_concurrent_calls_and_precedes_credentials_dir() {
    let dir = common::temp_dir();
    let count_file = dir.path().join("invocations.log");
    let script = formatdoc! {
        r#"
            #!/bin/sh
            printf '1\n' >> '{count_file}'
            sleep 0.08
            if [ "$1" = "EXA_API_KEY" ]; then printf 'cmd-exa-secret\n'; fi
        "#,
        count_file = count_file.display(),
    };
    let script_path = common::write_executable_script(dir.path(), "fetch-secret.sh", &script);

    // Populate a `$CREDENTIALS_DIRECTORY` file for Perplexity as well as Exa
    // so we prove `secrets.command` beats `$CREDENTIALS_DIRECTORY` for Exa,
    // while Perplexity falls through to `$CREDENTIALS_DIRECTORY`.
    let cred_dir = common::populate_credentials_dir(
        dir.path(),
        &[
            ("EXA_API_KEY", "file-exa-fallback\n"),
            ("PERPLEXITY_API_KEY", "file-pplx-secret\n"),
        ],
    );

    let cfg = SecretsConfig {
        command: Some(vec![script_path.display().to_string()]),
        command_timeout: Duration::from_secs(5),
        limits: SecretLimits {
            sweep_every: Duration::ZERO,
            ..SecretLimits::default()
        },
    };
    let keystore: Arc<dyn KeystoreBackend> = Arc::new(MemoryKeystore::default());
    let broker = Arc::new(
        SecretBroker::with_backend(&cfg, keystore)
            .with_credentials_dir(cred_dir)
            .without_process_env(),
    );

    // 8 concurrent callers for EXA_API_KEY coalesce into 1 command execution.
    let mut handles = Vec::new();
    for _ in 0..8 {
        let b = Arc::clone(&broker);
        handles.push(tokio::spawn(async move {
            b.resolve_key(ProviderKey::Exa).await
        }));
    }
    for handle in handles {
        assert_eq!(handle.await.unwrap().as_deref(), Some("cmd-exa-secret"));
    }
    let runs = fs::read_to_string(&count_file).unwrap();
    assert_eq!(runs.lines().count(), 1, "expected 1 coalesced command run");

    // Perplexity was empty from command, so it resolves from
    // CREDENTIALS_DIRECTORY.
    assert_eq!(
        broker.resolve_key(ProviderKey::Perplexity).await.as_deref(),
        Some("file-pplx-secret")
    );

    // Negative caching skips re-invoking secrets.command for unconfigured
    // Firecrawl on repeated lookups.
    let runs_before = fs::read_to_string(&count_file).unwrap().lines().count();
    assert_eq!(broker.resolve_key(ProviderKey::Firecrawl).await, None);
    let runs_after_first = fs::read_to_string(&count_file).unwrap().lines().count();
    assert_eq!(runs_after_first, runs_before + 1);
    assert_eq!(broker.resolve_key(ProviderKey::Firecrawl).await, None);
    let runs_after_second = fs::read_to_string(&count_file).unwrap().lines().count();
    assert_eq!(
        runs_after_second, runs_after_first,
        "negative cache must skip repeated command invocations for missing providers"
    );

    // Status matches resolve_key precedence (command precedes credentials-dir).
    let status = broker.status().await;
    let exa_status = status
        .iter()
        .find(|row| row.provider == ProviderKey::Exa)
        .unwrap();
    assert_eq!(exa_status.source, "command");
}

#[tokio::test]
async fn daemon_handler_resolves_paid_key_from_broker_without_process_env() {
    let origin = MockServer::start().await;
    let exa = MockServer::start().await;

    // Origin returns a Cloudflare challenge barrier so paid failover triggers.
    let challenge = indoc! {"
        <!doctype html><html><head><title>Just a moment...</title></head><body>
        <div id='cf-browser-verification'>Verifying you are human. Enable JavaScript and cookies to continue.</div>
        </body></html>
    "};
    Mock::given(method("GET"))
        .and(path("/gated"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(challenge.as_bytes().to_vec(), "text/html"),
        )
        .mount(&origin)
        .await;

    let target = format!("{}/gated", origin.uri());
    let expected_key = "brokered-daemon-exa-key-42";
    let paid_body = "Full document fetched by the background daemon using a key brokered from the OS keystore with zero interactive shell environment variables.";
    Mock::given(method("POST"))
        .and(path("/contents"))
        .and(header("x-api-key", expected_key))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "requestId": "req-daemon-auth",
            "results": [{
                "id": target,
                "url": target,
                "title": "Daemon Auth",
                "text": paid_body,
            }]
        })))
        .mount(&exa)
        .await;

    let keystore: Arc<dyn KeystoreBackend> = Arc::new(MemoryKeystore::default());
    let cfg = Config::default()
        .with_http(HttpConfig::with_allow_private_hosts)
        .with_fetch(|f| f.with_paid([PaidFetchProvider::Exa]))
        .with_secrets(|s| s.with_sweep_every(Duration::ZERO));

    let broker = Arc::new(SecretBroker::with_backend(&cfg.secrets, keystore).without_process_env());
    broker
        .set_secret(ProviderKey::Exa, expected_key)
        .await
        .unwrap();

    let cache_dir = common::temp_dir();
    let cache = open_cache(cache_dir.path()).unwrap();
    let client = build_fetch_client_with(&cfg.http).unwrap();
    let endpoints = PaidEndpoints {
        exa: exa.uri(),
        ..PaidEndpoints::default()
    };
    let handler =
        LookupRpcHandler::with_secrets_and_endpoints(cache, client, &cfg, broker, endpoints);

    let result = handler
        .handle(DaemonRequest {
            url: target,
            timeout_ms: 10_000,
            no_paid: false,
            refresh: false,
            provider: None,
            paid_order: vec![PaidFetchProvider::Exa],
        })
        .await
        .unwrap();
    assert_eq!(result.method, "exa-contents");
    assert_eq!(result.body, paid_body);
    assert!(!result.body.contains(expected_key));
}
