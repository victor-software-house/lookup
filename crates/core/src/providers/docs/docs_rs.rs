//! `docs.rs` machine-readable rustdoc JSON adapter (`/crate/{name}/{ver}/json`)
//! with bounded pure-Rust `ruzstd` decompression for `application/zstd`
//! payloads.

use std::{collections::BTreeMap, io::Read as _, time::Instant};

use reqwest::header::{ACCEPT, CONTENT_TYPE};
use ruzstd::decoding::StreamingDecoder;
use serde::Deserialize;
use serde_json::Value;
use tokio::task;
use url::Url;

use super::{DocsHit, DocsQuery};
use crate::http::{build_index_client, read_bounded_bytes};

/// Maximum compressed response bytes read from `docs.rs` (16 MiB).
const MAX_COMPRESSED_BYTES: usize = 16 * 1024 * 1024;

/// Maximum decompressed rustdoc JSON bytes allowed (32 MiB zip-bomb guard).
const MAX_DECOMPRESSED_BYTES: usize = 32 * 1024 * 1024;
const MAX_DECOMPRESSED_BYTES_U64: u64 = 32 * 1024 * 1024;

/// Standard Zstandard frame magic bytes (`0xFD2FB528` little-endian).
const ZSTD_MAGIC: [u8; 4] = [0x28, 0xb5, 0x2f, 0xfd];

#[derive(Deserialize)]
struct RustdocCrate {
    #[serde(default)]
    crate_version: Option<String>,
    #[serde(default)]
    index: BTreeMap<String, RustdocSymbol>,
    #[serde(default)]
    paths: BTreeMap<String, RustdocPath>,
}

#[derive(Deserialize)]
struct RustdocPath {
    #[serde(default)]
    path: Vec<String>,
}

#[derive(Deserialize)]
struct RustdocSymbol {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    docs: Option<String>,
    #[serde(default)]
    inner: Value,
}

pub(super) async fn search_docs_rs(
    base_url: &str,
    user_agent: &str,
    query: &DocsQuery,
) -> Result<Vec<DocsHit>, String> {
    let crate_name = query.query.trim();
    is_valid_crate_name(crate_name)
        .then_some(())
        .ok_or_else(|| format!("`{crate_name}` is not a valid Rust crate name"))?;
    let version = query
        .version
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("latest");
    let trimmed = base_url.trim().trim_end_matches('/');
    let url = Url::parse(&format!("{trimmed}/crate/{crate_name}/{version}/json"))
        .map_err(|err| format!("invalid docs.rs URL: {err}"))?;

    let client = build_index_client(query.timeout, user_agent).map_err(|err| err.to_string())?;
    let deadline = Instant::now() + query.timeout;
    let response = client
        .get(url)
        .header(ACCEPT, "application/zstd, application/json")
        .send()
        .await
        .map_err(|err| format!("request failed: {err}"))?;
    let status = response.status();
    let content_type = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    let (raw, truncated) = read_bounded_bytes(response, deadline, MAX_COMPRESSED_BYTES)
        .await
        .map_err(|err| format!("response read failed: {err}"))?;
    status
        .is_success()
        .then_some(())
        .ok_or_else(|| format!("HTTP {}", status.as_u16()))?;
    (!truncated)
        .then_some(())
        .ok_or_else(|| "docs.rs rustdoc payload exceeded 16 MiB compressed cap".to_owned())?;

    let is_zstd = content_type.contains("zstd") || raw.starts_with(&ZSTD_MAGIC);
    let parsed: RustdocCrate = task::spawn_blocking(move || {
        let json_bytes = if is_zstd { decompress_zstd_bounded(&raw)? } else { raw };
        serde_json::from_slice(&json_bytes).map_err(|err| format!("invalid rustdoc JSON: {err}"))
    })
    .await
    .map_err(|err| format!("rustdoc decode worker failed: {err}"))??;
    let resolved_version = parsed
        .crate_version
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| version.to_owned());
    let limit = usize::try_from(query.limit).unwrap_or(10);
    let needle = query
        .topic
        .as_deref()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());

    Ok(rank_rustdoc_symbols(
        parsed.index,
        &parsed.paths,
        crate_name,
        &resolved_version,
        needle.as_deref(),
        limit,
    ))
}

fn rank_rustdoc_symbols(
    index: BTreeMap<String, RustdocSymbol>,
    paths: &BTreeMap<String, RustdocPath>,
    crate_name: &str,
    resolved_version: &str,
    needle: Option<&str>,
    limit: usize,
) -> Vec<DocsHit> {
    let mut ranked: Vec<(u8, String, DocsHit)> = Vec::new();
    let crate_ident = crate_name.replace('-', "_");
    for (id, item) in index {
        let Some(name) = item.name.filter(|s| !s.trim().is_empty()) else {
            continue;
        };
        let docs = item.docs.unwrap_or_default();
        let Some(priority) = score_rustdoc_symbol(&name, &docs, &crate_ident, needle) else {
            continue;
        };
        let category = extract_rustdoc_category(&item.inner);
        let snippet = summarize_docs(&docs, &name, category.as_deref());
        let item_path = paths.get(&id).map(|p| p.path.as_slice());
        let doc_url = build_docs_rs_item_url(
            crate_name,
            resolved_version,
            &crate_ident,
            &name,
            item_path,
            category.as_deref(),
        );
        let hit = DocsHit::new("docs-rs", crate_name, name.clone(), doc_url, snippet)
            .with_version(resolved_version.to_owned())
            .maybe_category(category);
        ranked.push((priority, name, hit));
    }
    ranked.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    ranked
        .into_iter()
        .take(limit)
        .map(|(_, _, hit)| hit)
        .collect()
}

fn score_rustdoc_symbol(
    name: &str,
    docs: &str,
    crate_ident: &str,
    needle: Option<&str>,
) -> Option<u8> {
    needle.map_or_else(
        || (!docs.trim().is_empty()).then(|| u8::from(name != crate_ident)),
        |term| {
            let lower_name = name.to_ascii_lowercase();
            if lower_name == term {
                Some(0)
            } else if lower_name.contains(term) {
                Some(1)
            } else if docs.to_ascii_lowercase().contains(term) {
                Some(2)
            } else {
                None
            }
        },
    )
}

fn decompress_zstd_bounded(raw: &[u8]) -> Result<Vec<u8>, String> {
    let decoder =
        StreamingDecoder::new(raw).map_err(|err| format!("invalid zstd rustdoc stream: {err}"))?;
    let mut out = Vec::new();
    let mut limited = decoder.take(MAX_DECOMPRESSED_BYTES_U64 + 1);
    limited
        .read_to_end(&mut out)
        .map_err(|err| format!("failed to decompress zstd rustdoc JSON: {err}"))?;
    if out.len() > MAX_DECOMPRESSED_BYTES {
        return Err("decompressed rustdoc JSON exceeded 32 MiB cap".to_owned());
    }
    Ok(out)
}

fn is_valid_crate_name(name: &str) -> bool {
    !name.is_empty()
        && !name.contains(['/', ' ', '?', '#'])
        && name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_')
}

fn extract_rustdoc_category(inner: &Value) -> Option<String> {
    inner
        .as_object()
        .and_then(|map| map.keys().next())
        .map(String::from)
}

fn summarize_docs(docs: &str, name: &str, kind: Option<&str>) -> String {
    let trimmed = docs.trim();
    if trimmed.is_empty() {
        return kind.map_or_else(|| name.to_owned(), |k| format!("{k} {name}"));
    }
    trimmed.lines().take(12).collect::<Vec<_>>().join("\n")
}

fn build_docs_rs_item_url(
    crate_name: &str,
    version: &str,
    crate_ident: &str,
    item_name: &str,
    item_path: Option<&[String]>,
    category: Option<&str>,
) -> String {
    let (module_prefix, leaf) = match item_path {
        Some(segments) if segments.len() >= 2 => {
            let parent = segments
                .get(..segments.len().saturating_sub(1))
                .map_or_else(|| crate_ident.to_owned(), |s| s.join("/"));
            let last = segments.last().map_or(item_name, String::as_str);
            (parent, last)
        }
        Some(segments) if segments.len() == 1 => {
            let only = segments.first().map_or(crate_ident, String::as_str);
            (only.to_owned(), item_name)
        }
        _ => (crate_ident.to_owned(), item_name),
    };
    match category {
        Some("struct") => {
            format!("https://docs.rs/{crate_name}/{version}/{module_prefix}/struct.{leaf}.html")
        }
        Some("enum") => {
            format!("https://docs.rs/{crate_name}/{version}/{module_prefix}/enum.{leaf}.html")
        }
        Some("trait") => {
            format!("https://docs.rs/{crate_name}/{version}/{module_prefix}/trait.{leaf}.html")
        }
        Some("function") => {
            format!("https://docs.rs/{crate_name}/{version}/{module_prefix}/fn.{leaf}.html")
        }
        Some("module") => match item_path {
            Some(segments) if !segments.is_empty() => {
                format!(
                    "https://docs.rs/{crate_name}/{version}/{}/index.html",
                    segments.join("/")
                )
            }
            _ if item_name == crate_ident => {
                format!("https://docs.rs/{crate_name}/{version}/{crate_ident}/index.html")
            }
            _ => {
                format!(
                    "https://docs.rs/{crate_name}/{version}/{crate_ident}/{item_name}/index.html"
                )
            }
        },
        _ => format!("https://docs.rs/{crate_name}/{version}/{crate_ident}/?search={item_name}"),
    }
}
