//! Bounded secret I/O helpers: subprocess `secrets.command` execution,
//! zeroized line/file readers, and non-empty environment lookups.

use std::{env, fs, io::BufRead, path::Path, process::Stdio, time::Duration};

use tokio::{io::AsyncReadExt as _, process::Command, time};
use unixd::secrets::Zeroize as _;

use super::CredentialError;

/// Maximum secret byte length accepted from `secrets.command` or
/// `$CREDENTIALS_DIRECTORY` files (8 KiB).
const MAX_SECRET_BYTES: usize = 8 * 1024;
const MAX_SECRET_BYTES_U64: u64 = 8 * 1024;

pub(super) async fn run_secret_command(
    argv: &[String],
    account: &str,
    timeout: Duration,
) -> Result<Option<String>, String> {
    let Some((program, rest)) = argv.split_first() else {
        return Ok(None);
    };
    let mut cmd = Command::new(program);
    cmd.args(rest)
        .arg(account)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let mut child = cmd
        .spawn()
        .map_err(|err| format!("failed to spawn secrets.command: {err}"))?;
    let Some(stdout) = child.stdout.take() else {
        return Err("secrets.command stdout pipe unavailable".to_owned());
    };

    let read_and_wait = async move {
        let mut buf = Vec::with_capacity(MAX_SECRET_BYTES + 1);
        let mut limited = stdout.take(MAX_SECRET_BYTES_U64 + 1);
        let outcome = async {
            limited
                .read_to_end(&mut buf)
                .await
                .map_err(|err| format!("secrets.command I/O error: {err}"))?;
            if buf.len() > MAX_SECRET_BYTES {
                let _ = child.kill().await;
                return Err("secrets.command output exceeded 8 KiB limit".to_owned());
            }
            let status = child
                .wait()
                .await
                .map_err(|err| format!("secrets.command wait error: {err}"))?;
            status
                .success()
                .then_some(())
                .ok_or_else(|| format!("secrets.command exited with status {status}"))?;
            let text = str::from_utf8(&buf)
                .map_err(|err| format!("secrets.command produced non-UTF-8 output: {err}"))?
                .trim();
            Ok((!text.is_empty()).then(|| text.to_owned()))
        }
        .await;
        buf.zeroize();
        outcome
    };

    if timeout.is_zero() {
        read_and_wait.await
    } else {
        time::timeout(timeout, read_and_wait)
            .await
            .map_err(|_elapsed| "secrets.command timed out".to_owned())?
    }
}

/// Reads a single trimmed, non-empty secret line from `reader` (for example
/// stdin during `lookup auth set`), zeroizing the raw line buffer before
/// returning.
///
/// # Errors
///
/// Returns [`CredentialError::Io`] on read failure,
/// [`CredentialError::EmptySecret`] when blank, or [`CredentialError::Backend`]
/// if the input exceeds 8 KiB.
pub fn read_secret_line(mut reader: impl BufRead) -> Result<String, CredentialError> {
    let mut raw = String::new();
    let outcome = reader
        .read_line(&mut raw)
        .map_err(CredentialError::Io)
        .and_then(|_| {
            if raw.len() > MAX_SECRET_BYTES {
                Err(CredentialError::Backend(
                    "API key input exceeded 8 KiB limit".to_owned(),
                ))
            } else {
                let trimmed = raw.trim();
                (!trimmed.is_empty())
                    .then(|| trimmed.to_owned())
                    .ok_or(CredentialError::EmptySecret)
            }
        });
    raw.zeroize();
    outcome
}

pub(super) fn read_secret_file(path: &Path) -> Option<String> {
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_SECRET_BYTES_U64 {
        return None;
    }
    let mut raw = fs::read_to_string(path).ok()?;
    let trimmed = raw.trim().to_owned();
    raw.zeroize();
    (!trimmed.is_empty()).then_some(trimmed)
}

pub(crate) fn non_empty_env(name: &str) -> Option<String> {
    env::var(name).ok().filter(|val| !val.trim().is_empty())
}
