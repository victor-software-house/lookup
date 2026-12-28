//! Isolated native OS keystore implementations behind [`KeystoreBackend`].
//!
//! This module contains no `lookup`-specific domain logic so it can be lifted
//! cleanly into a shared cross-repository crate:
//!
//! - **macOS**: tries Data Protection Keychain (`apple-native-keyring-store`
//!   `protected::Store`, for signed `.pkg`/helper bundles) first, falling back
//!   to the Login Keychain (`keychain::Store`) for unsigned local builds.
//! - **Linux**: tries pure-Rust D-Bus Secret Service (`oo7`, zero `libdbus`,
//!   static-musl safe) first, falling back to kernel `keyutils`
//!   (`linux-keyutils-keyring-store`) on headless hosts.
//! - **Other platforms**: clean unavailable fallback.

use std::pin::Pin;

#[cfg(any(target_os = "macos", target_os = "linux"))]
use tokio::task::spawn_blocking;

use super::{CredentialError, KeystoreBackend, KeystoreRead};

/// Platform-native OS keystore backend.
#[derive(Clone, Copy, Debug, Default)]
pub struct NativeKeystore;

impl KeystoreBackend for NativeKeystore {
    fn label(&self) -> &'static str {
        platform_label()
    }

    fn get<'a>(
        &'a self,
        service: &'a str,
        account: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<Option<KeystoreRead>, CredentialError>> + Send + 'a>>
    {
        Box::pin(platform_get(service, account))
    }

    fn set<'a>(
        &'a self,
        service: &'a str,
        account: &'a str,
        secret: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<&'static str, CredentialError>> + Send + 'a>> {
        Box::pin(platform_set(service, account, secret))
    }

    fn delete<'a>(
        &'a self,
        service: &'a str,
        account: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<bool, CredentialError>> + Send + 'a>> {
        Box::pin(platform_delete(service, account))
    }
}

#[cfg(target_os = "macos")]
const fn platform_label() -> &'static str {
    "macos-keychain"
}

#[cfg(target_os = "linux")]
const fn platform_label() -> &'static str {
    "linux-secret-service"
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
const fn platform_label() -> &'static str {
    "unavailable"
}

#[cfg(target_os = "macos")]
async fn platform_get(
    service: &str,
    account: &str,
) -> Result<Option<KeystoreRead>, CredentialError> {
    let service = service.to_owned();
    let account = account.to_owned();
    spawn_blocking(move || macos_get(&service, &account))
        .await
        .map_err(|err| CredentialError::WorkerFailed {
            detail: err.to_string(),
        })?
}

#[cfg(target_os = "macos")]
async fn platform_set(
    service: &str,
    account: &str,
    secret: &str,
) -> Result<&'static str, CredentialError> {
    let service = service.to_owned();
    let account = account.to_owned();
    let secret = secret.to_owned();
    spawn_blocking(move || macos_set(&service, &account, &secret))
        .await
        .map_err(|err| CredentialError::WorkerFailed {
            detail: err.to_string(),
        })?
}

#[cfg(target_os = "macos")]
async fn platform_delete(service: &str, account: &str) -> Result<bool, CredentialError> {
    let service = service.to_owned();
    let account = account.to_owned();
    spawn_blocking(move || macos_delete(&service, &account))
        .await
        .map_err(|err| CredentialError::WorkerFailed {
            detail: err.to_string(),
        })?
}

#[cfg(target_os = "macos")]
fn macos_get(service: &str, account: &str) -> Result<Option<KeystoreRead>, CredentialError> {
    use apple_native_keyring_store::keychain::Store as KeychainStore;
    use apple_native_keyring_store::protected::Store as ProtectedStore;
    use keyring_core::Error as KeyringError;
    use keyring_core::api::CredentialStoreApi as _;

    if let Ok(store) = ProtectedStore::new()
        && let Ok(entry) = store.build(service, account, None)
    {
        match entry.get_password() {
            Ok(secret) if !secret.trim().is_empty() => {
                return Ok(Some(KeystoreRead {
                    secret,
                    backend: "macos-data-protection",
                }));
            }
            Ok(_) | Err(_) => {}
        }
    }

    let store = KeychainStore::new().map_err(|err| CredentialError::KeystoreUnavailable {
        backend: "macOS Keychain",
        detail: err.to_string(),
    })?;
    let entry = store
        .build(service, account, None)
        .map_err(|err| CredentialError::KeystoreOp {
            backend: "macOS Keychain",
            operation: "entry",
            detail: err.to_string(),
        })?;
    match entry.get_password() {
        Ok(secret) if !secret.trim().is_empty() => Ok(Some(KeystoreRead {
            secret,
            backend: "macos-keychain",
        })),
        Ok(_) | Err(KeyringError::NoEntry) => Ok(None),
        Err(err) => Err(CredentialError::KeystoreOp {
            backend: "macOS Keychain",
            operation: "read",
            detail: err.to_string(),
        }),
    }
}

#[cfg(target_os = "macos")]
fn macos_set(service: &str, account: &str, secret: &str) -> Result<&'static str, CredentialError> {
    use apple_native_keyring_store::keychain::Store as KeychainStore;
    use apple_native_keyring_store::protected::Store as ProtectedStore;
    use keyring_core::api::CredentialStoreApi as _;

    if let Ok(store) = ProtectedStore::new()
        && let Ok(entry) = store.build(service, account, None)
    {
        if entry.set_password(secret).is_ok() {
            return Ok("macos-data-protection");
        }
        // Clear any stale Data Protection item so it cannot shadow the Login
        // Keychain fallback write.
        let _ = entry.delete_credential();
    }

    let store = KeychainStore::new().map_err(|err| CredentialError::KeystoreUnavailable {
        backend: "macOS Keychain",
        detail: err.to_string(),
    })?;
    let entry = store
        .build(service, account, None)
        .map_err(|err| CredentialError::KeystoreOp {
            backend: "macOS Keychain",
            operation: "entry",
            detail: err.to_string(),
        })?;
    entry
        .set_password(secret)
        .map_err(|err| CredentialError::KeystoreOp {
            backend: "macOS Keychain",
            operation: "write",
            detail: err.to_string(),
        })?;
    Ok("macos-keychain")
}

#[cfg(target_os = "macos")]
fn macos_delete(service: &str, account: &str) -> Result<bool, CredentialError> {
    use apple_native_keyring_store::keychain::Store as KeychainStore;
    use apple_native_keyring_store::protected::Store as ProtectedStore;
    use keyring_core::Error as KeyringError;
    use keyring_core::api::CredentialStoreApi as _;

    let mut deleted = false;
    if let Ok(store) = ProtectedStore::new()
        && let Ok(entry) = store.build(service, account, None)
        && entry.delete_credential().is_ok()
    {
        deleted = true;
    }

    let store = match KeychainStore::new() {
        Ok(store) => store,
        Err(_) if deleted => return Ok(true),
        Err(err) => {
            return Err(CredentialError::KeystoreUnavailable {
                backend: "macOS Keychain",
                detail: err.to_string(),
            });
        }
    };
    let entry = match store.build(service, account, None) {
        Ok(entry) => entry,
        Err(_) if deleted => return Ok(true),
        Err(err) => {
            return Err(CredentialError::KeystoreOp {
                backend: "macOS Keychain",
                operation: "entry",
                detail: err.to_string(),
            });
        }
    };
    match entry.delete_credential() {
        Ok(()) => Ok(true),
        Err(KeyringError::NoEntry) => Ok(deleted),
        Err(_) if deleted => Ok(true),
        Err(err) => Err(CredentialError::KeystoreOp {
            backend: "macOS Keychain",
            operation: "delete",
            detail: err.to_string(),
        }),
    }
}

#[cfg(target_os = "linux")]
async fn platform_get(
    service: &str,
    account: &str,
) -> Result<Option<KeystoreRead>, CredentialError> {
    if let Ok(Some(read)) = linux_oo7_get(service, account).await {
        return Ok(Some(read));
    }
    let service = service.to_owned();
    let account = account.to_owned();
    spawn_blocking(move || linux_keyutils_get(&service, &account))
        .await
        .map_err(|err| CredentialError::WorkerFailed {
            detail: err.to_string(),
        })?
}

#[cfg(target_os = "linux")]
async fn platform_set(
    service: &str,
    account: &str,
    secret: &str,
) -> Result<&'static str, CredentialError> {
    if linux_oo7_set(service, account, secret).await.is_ok() {
        return Ok("linux-secret-service");
    }
    // Clear any stale Secret Service item so it cannot shadow the keyutils
    // fallback write.
    let _ = linux_oo7_delete(service, account).await;
    let service = service.to_owned();
    let account = account.to_owned();
    let secret = secret.to_owned();
    spawn_blocking(move || linux_keyutils_set(&service, &account, &secret))
        .await
        .map_err(|err| CredentialError::WorkerFailed {
            detail: err.to_string(),
        })?
}

#[cfg(target_os = "linux")]
async fn platform_delete(service: &str, account: &str) -> Result<bool, CredentialError> {
    let oo7_deleted = linux_oo7_delete(service, account).await.unwrap_or(false);
    let service = service.to_owned();
    let account = account.to_owned();
    let keyutils_deleted = spawn_blocking(move || linux_keyutils_delete(&service, &account))
        .await
        .map_err(|err| CredentialError::WorkerFailed {
            detail: err.to_string(),
        })?
        .unwrap_or(false);
    Ok(oo7_deleted || keyutils_deleted)
}

#[cfg(target_os = "linux")]
async fn linux_oo7_get(
    service: &str,
    account: &str,
) -> Result<Option<KeystoreRead>, CredentialError> {
    use oo7::Keyring;

    let keyring = Keyring::new()
        .await
        .map_err(|err| CredentialError::KeystoreUnavailable {
            backend: "Secret Service",
            detail: err.to_string(),
        })?;
    let attrs = [("service", service), ("account", account)];
    let items = keyring
        .search_items(&attrs)
        .await
        .map_err(|err| CredentialError::KeystoreOp {
            backend: "Secret Service",
            operation: "search",
            detail: err.to_string(),
        })?;
    let Some(item) = items.into_iter().next() else {
        return Ok(None);
    };
    let secret = item
        .secret()
        .await
        .map_err(|err| CredentialError::KeystoreOp {
            backend: "Secret Service",
            operation: "read",
            detail: err.to_string(),
        })?;
    let text = String::from_utf8(secret.as_bytes().to_vec())
        .map_err(|source| CredentialError::InvalidUtf8 { source })?;
    Ok((!text.trim().is_empty()).then_some(KeystoreRead {
        secret: text,
        backend: "linux-secret-service",
    }))
}

#[cfg(target_os = "linux")]
async fn linux_oo7_set(service: &str, account: &str, secret: &str) -> Result<(), CredentialError> {
    use oo7::{Keyring, Secret};

    let keyring = Keyring::new()
        .await
        .map_err(|err| CredentialError::KeystoreUnavailable {
            backend: "Secret Service",
            detail: err.to_string(),
        })?;
    let attrs = [("service", service), ("account", account)];
    let label = format!("{service} {account}");
    keyring
        .create_item(&label, &attrs, Secret::text(secret), true)
        .await
        .map_err(|err| CredentialError::KeystoreOp {
            backend: "Secret Service",
            operation: "write",
            detail: err.to_string(),
        })
}

#[cfg(target_os = "linux")]
async fn linux_oo7_delete(service: &str, account: &str) -> Result<bool, CredentialError> {
    use oo7::Keyring;

    let keyring = Keyring::new()
        .await
        .map_err(|err| CredentialError::KeystoreUnavailable {
            backend: "Secret Service",
            detail: err.to_string(),
        })?;
    let attrs = [("service", service), ("account", account)];
    let items = keyring
        .search_items(&attrs)
        .await
        .map_err(|err| CredentialError::KeystoreOp {
            backend: "Secret Service",
            operation: "search",
            detail: err.to_string(),
        })?;
    if items.is_empty() {
        return Ok(false);
    }
    keyring
        .delete(&attrs)
        .await
        .map_err(|err| CredentialError::KeystoreOp {
            backend: "Secret Service",
            operation: "delete",
            detail: err.to_string(),
        })?;
    Ok(true)
}

#[cfg(target_os = "linux")]
fn linux_keyutils_get(
    service: &str,
    account: &str,
) -> Result<Option<KeystoreRead>, CredentialError> {
    use keyring_core::Error as KeyringError;
    use keyring_core::api::CredentialStoreApi as _;
    use linux_keyutils_keyring_store::Store;

    let store = Store::new().map_err(|err| CredentialError::KeystoreUnavailable {
        backend: "keyutils",
        detail: err.to_string(),
    })?;
    let entry = store
        .build(service, account, None)
        .map_err(|err| CredentialError::KeystoreOp {
            backend: "keyutils",
            operation: "entry",
            detail: err.to_string(),
        })?;
    match entry.get_password() {
        Ok(secret) if !secret.trim().is_empty() => Ok(Some(KeystoreRead {
            secret,
            backend: "linux-keyutils",
        })),
        Ok(_) | Err(KeyringError::NoEntry) => Ok(None),
        Err(err) => Err(CredentialError::KeystoreOp {
            backend: "keyutils",
            operation: "read",
            detail: err.to_string(),
        }),
    }
}

#[cfg(target_os = "linux")]
fn linux_keyutils_set(
    service: &str,
    account: &str,
    secret: &str,
) -> Result<&'static str, CredentialError> {
    use keyring_core::api::CredentialStoreApi as _;
    use linux_keyutils_keyring_store::Store;

    let store = Store::new().map_err(|err| CredentialError::KeystoreUnavailable {
        backend: "keyutils",
        detail: err.to_string(),
    })?;
    let entry = store
        .build(service, account, None)
        .map_err(|err| CredentialError::KeystoreOp {
            backend: "keyutils",
            operation: "entry",
            detail: err.to_string(),
        })?;
    entry
        .set_password(secret)
        .map_err(|err| CredentialError::KeystoreOp {
            backend: "keyutils",
            operation: "write",
            detail: err.to_string(),
        })?;
    Ok("linux-keyutils")
}

#[cfg(target_os = "linux")]
fn linux_keyutils_delete(service: &str, account: &str) -> Result<bool, CredentialError> {
    use keyring_core::Error as KeyringError;
    use keyring_core::api::CredentialStoreApi as _;
    use linux_keyutils_keyring_store::Store;

    let store = Store::new().map_err(|err| CredentialError::KeystoreUnavailable {
        backend: "keyutils",
        detail: err.to_string(),
    })?;
    let entry = store
        .build(service, account, None)
        .map_err(|err| CredentialError::KeystoreOp {
            backend: "keyutils",
            operation: "entry",
            detail: err.to_string(),
        })?;
    match entry.delete_credential() {
        Ok(()) => Ok(true),
        Err(KeyringError::NoEntry) => Ok(false),
        Err(err) => Err(CredentialError::KeystoreOp {
            backend: "keyutils",
            operation: "delete",
            detail: err.to_string(),
        }),
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
async fn platform_get(
    _service: &str,
    _account: &str,
) -> Result<Option<KeystoreRead>, CredentialError> {
    Ok(None)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
async fn platform_set(
    _service: &str,
    _account: &str,
    _secret: &str,
) -> Result<&'static str, CredentialError> {
    Err(CredentialError::Unavailable(
        "native OS keystore is not supported on this platform".to_owned(),
    ))
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
async fn platform_delete(_service: &str, _account: &str) -> Result<bool, CredentialError> {
    Ok(false)
}
