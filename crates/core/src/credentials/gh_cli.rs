//! GitHub CLI (`gh`) `hosts.yml` parsing and bounded `gh auth token`
//! subprocess fallback for host-scoped GitHub authentication.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use std::{env, fs};

use tokio::io::AsyncReadExt as _;
use tokio::process::Command;
use tokio::time;
use unixd::secrets::Zeroize as _;

use crate::config::normalize_github_host;

/// Maximum stdout bytes read from `gh auth token` (8 KiB).
const MAX_GH_TOKEN_BYTES: usize = 8 * 1024;
const MAX_GH_TOKEN_BYTES_U64: u64 = 8 * 1024;

/// Reads `oauth_token` for `normalized_host` from `override_path` or the
/// default `gh` CLI `hosts.yml` location.
pub(super) fn read_gh_hosts_token(
    override_path: Option<&Path>,
    normalized_host: &str,
) -> Option<String> {
    let path = override_path
        .map(Path::to_path_buf)
        .or_else(default_gh_hosts_path)?;
    let content = fs::read_to_string(path).ok()?;
    parse_gh_hosts_yml(&content, normalized_host)
}

/// Parses `oauth_token` for `host` from a GitHub CLI `hosts.yml` document,
/// supporting both top-level `oauth_token:` and active-user nested `users:`
/// blocks without requiring a full YAML dependency.
#[must_use]
pub fn parse_gh_hosts_yml(content: &str, host: &str) -> Option<String> {
    let target = normalize_github_host(host);
    let mut in_target = false;
    let mut active_user: Option<String> = None;
    let mut in_users = false;
    let mut current_user: Option<String> = None;
    let mut top_level_token: Option<String> = None;
    let mut user_tokens: BTreeMap<String, String> = BTreeMap::new();

    for raw_line in content.lines() {
        let trimmed_end = raw_line.trim_end();
        let trimmed = trimmed_end.trim_start();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let indent = trimmed_end.len().saturating_sub(trimmed.len());
        if indent == 0 {
            if in_target {
                break;
            }
            let key = trimmed.trim_end_matches(':');
            in_target = normalize_github_host(unquote_yaml_scalar(key)) == target;
            continue;
        }
        if !in_target {
            continue;
        }
        if indent <= 4
            && let Some((key, val)) = trimmed.split_once(':')
        {
            let key = key.trim();
            let cleaned = strip_yaml_scalar(val);
            match key {
                "oauth_token" if !cleaned.is_empty() => {
                    in_users = false;
                    top_level_token = Some(cleaned);
                }
                "user" if !cleaned.is_empty() => {
                    in_users = false;
                    active_user = Some(cleaned);
                }
                "users" => {
                    in_users = true;
                    current_user = None;
                }
                _ if !in_users => {}
                _ => {
                    current_user = Some(unquote_yaml_scalar(key).to_owned());
                }
            }
        } else if in_users && let Some((key, val)) = trimmed.split_once(':') {
            let key = key.trim();
            let cleaned = strip_yaml_scalar(val);
            if key == "oauth_token"
                && !cleaned.is_empty()
                && let Some(user) = current_user.as_ref()
            {
                user_tokens.insert(user.clone(), cleaned);
            } else if cleaned.is_empty() {
                current_user = Some(unquote_yaml_scalar(key).to_owned());
            }
        }
    }

    top_level_token.or_else(|| {
        active_user
            .as_ref()
            .and_then(|user| user_tokens.get(user).cloned())
            .or_else(|| {
                (user_tokens.len() == 1)
                    .then(|| user_tokens.into_values().next())
                    .flatten()
            })
    })
}

fn strip_yaml_scalar(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return String::new();
    }
    if (trimmed.starts_with('"') && trimmed.ends_with('"') && trimmed.len() >= 2)
        || (trimmed.starts_with('\'') && trimmed.ends_with('\'') && trimmed.len() >= 2)
    {
        return unquote_yaml_scalar(trimmed).to_owned();
    }
    trimmed
        .split(" #")
        .next()
        .map_or_else(String::new, |val| val.trim().to_owned())
}

fn unquote_yaml_scalar(raw: &str) -> &str {
    raw.strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .or_else(|| raw.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))
        .unwrap_or(raw)
}

fn default_gh_hosts_path() -> Option<PathBuf> {
    if let Some(dir) = env::var_os("GH_CONFIG_DIR").filter(|val| !val.is_empty()) {
        return Some(PathBuf::from(dir).join("hosts.yml"));
    }
    if let Some(xdg) = env::var_os("XDG_CONFIG_HOME").filter(|val| !val.is_empty()) {
        return Some(PathBuf::from(xdg).join("gh").join("hosts.yml"));
    }
    env::var_os("HOME")
        .filter(|val| !val.is_empty())
        .map(|home| Path::new(&home).join(".config/gh/hosts.yml"))
}

/// Executes `<program> auth token --hostname <host>` with non-interactive
/// flags, 8 KiB stdout cap, `kill_on_drop`, and a hard timeout.
pub(super) async fn run_gh_auth_token(
    program: &OsString,
    host: &str,
    timeout: Duration,
) -> Option<String> {
    let mut cmd = Command::new(program);
    cmd.args(["auth", "token", "--hostname", host])
        .env("GH_PROMPT_DISABLED", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let mut child = cmd.spawn().ok()?;
    let stdout = child.stdout.take()?;

    let read_and_wait = async move {
        let mut buf = Vec::with_capacity(MAX_GH_TOKEN_BYTES + 1);
        let mut limited = stdout.take(MAX_GH_TOKEN_BYTES_U64 + 1);
        if limited.read_to_end(&mut buf).await.is_err() {
            buf.zeroize();
            return None;
        }
        if buf.len() > MAX_GH_TOKEN_BYTES {
            buf.zeroize();
            let _ = child.kill().await;
            return None;
        }
        let status = child.wait().await.ok()?;
        if !status.success() {
            buf.zeroize();
            return None;
        }
        let mut text = String::from_utf8(buf).ok()?;
        let trimmed = text.trim().to_owned();
        text.zeroize();
        (!trimmed.is_empty()).then_some(trimmed)
    };

    if timeout.is_zero() {
        read_and_wait.await
    } else {
        time::timeout(timeout, read_and_wait).await.ok().flatten()
    }
}
