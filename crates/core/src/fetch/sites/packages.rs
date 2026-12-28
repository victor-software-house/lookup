//! Package registry and rustdoc site handlers (`docs-rs`, `crates-io`, `npm`,
//! and `pypi`).

use std::collections::BTreeMap;

use serde::Deserialize;
use serde_json::Value;
use url::Url;

use super::{SiteContext, SiteMatch, SiteOutput, is_safe_segment, join_base, push_paragraph};
use crate::fetch::FetchResult;
use crate::fetch::extract::inspect_html;

pub(super) fn match_package_site(host: &str, segments: &[&str]) -> Option<SiteMatch> {
    match host {
        "docs.rs" => {
            let crate_name = *segments.first()?;
            if !is_safe_segment(crate_name)
                || matches!(
                    crate_name,
                    "about" | "releases" | "crate" | "static" | "sitemap.xml" | "robots.txt"
                )
            {
                return None;
            }
            Some(SiteMatch::DocsRs {
                crate_name: crate_name.to_owned(),
            })
        }
        "crates.io" | "www.crates.io" => {
            if segments.first().copied() != Some("crates") {
                return None;
            }
            let crate_name = *segments.get(1)?;
            if !is_safe_segment(crate_name) {
                return None;
            }
            let version = segments
                .get(2)
                .copied()
                .filter(|v| is_safe_segment(v))
                .map(ToOwned::to_owned);
            Some(SiteMatch::CratesIo {
                crate_name: crate_name.to_owned(),
                version,
            })
        }
        "npmjs.com" | "www.npmjs.com" => {
            if segments.first().copied() != Some("package") {
                return None;
            }
            let first = *segments.get(1)?;
            if !is_safe_segment(first) {
                return None;
            }
            if first.starts_with('@') {
                let second = *segments.get(2)?;
                if !is_safe_segment(second) {
                    return None;
                }
                let version = (segments.get(3).copied() == Some("v"))
                    .then(|| {
                        segments
                            .get(4)
                            .copied()
                            .filter(|v| is_safe_segment(v))
                            .map(ToOwned::to_owned)
                    })
                    .flatten();
                Some(SiteMatch::Npm {
                    package: format!("{first}/{second}"),
                    version,
                })
            } else {
                let version = (segments.get(2).copied() == Some("v"))
                    .then(|| {
                        segments
                            .get(3)
                            .copied()
                            .filter(|v| is_safe_segment(v))
                            .map(ToOwned::to_owned)
                    })
                    .flatten();
                Some(SiteMatch::Npm {
                    package: first.to_owned(),
                    version,
                })
            }
        }
        "pypi.org" | "www.pypi.org" => {
            if segments.first().copied() != Some("project") {
                return None;
            }
            let package = *segments.get(1)?;
            if !is_safe_segment(package) {
                return None;
            }
            let version = segments
                .get(2)
                .copied()
                .filter(|v| is_safe_segment(v))
                .map(ToOwned::to_owned);
            Some(SiteMatch::PyPi {
                package: package.to_owned(),
                version,
            })
        }
        "pkg.go.dev" => match_pkg_go_dev(segments),
        _ => None,
    }
}

fn match_pkg_go_dev(segments: &[&str]) -> Option<SiteMatch> {
    let first = *segments.first()?;
    if matches!(
        first,
        "search" | "about" | "license-policy" | "static" | "C" | "robots.txt" | "sitemap.xml"
    ) || !segments.iter().all(|seg| is_safe_segment(seg))
    {
        return None;
    }
    let joined = segments.join("/");
    let (module_path, version) = match joined.split_once('@') {
        Some((path_part, ver)) if !path_part.is_empty() && !ver.is_empty() => {
            (path_part.to_owned(), Some(ver.to_owned()))
        }
        _ => (joined, None),
    };
    Some(SiteMatch::PkgGoDev {
        module_path,
        version,
    })
}

pub(super) async fn fetch_docs_rs(ctx: &SiteContext<'_>, crate_name: &str) -> Option<FetchResult> {
    let target = ctx.endpoints.docs_rs.as_deref().map_or_else(
        || Some(ctx.requested.clone()),
        |base| join_base(base, ctx.requested.path()),
    )?;
    let payload = ctx
        .fetch_text(&target, "text/html, application/xhtml+xml;q=0.9")
        .await?;
    let inspection = inspect_html(&payload.body, &payload.final_url, payload.status.as_u16());
    let markdown = inspection.markdown?;
    let mut out = String::new();
    if let Some(title) = inspection.title.as_deref() {
        push_paragraph(&mut out, &format!("# {title} (docs.rs/{crate_name})"));
    }
    push_paragraph(&mut out, &markdown);
    Some(ctx.build_result(SiteOutput {
        final_url: payload.final_url,
        mime: "text/markdown",
        method: "site:docs-rs",
        body: out,
        truncated: payload.truncated,
    }))
}

#[derive(Deserialize)]
struct CratesIoEnvelope {
    #[serde(rename = "crate")]
    krate: CratesIoCrate,
    #[serde(default)]
    versions: Vec<CratesIoVersion>,
}

#[derive(Deserialize)]
struct CratesIoCrate {
    name: String,
    description: Option<String>,
    max_stable_version: Option<String>,
    max_version: Option<String>,
    downloads: Option<u64>,
    homepage: Option<String>,
    repository: Option<String>,
    documentation: Option<String>,
    #[serde(default)]
    keywords: Vec<String>,
    #[serde(default)]
    categories: Vec<String>,
}

#[derive(Deserialize)]
struct CratesIoVersion {
    num: String,
    license: Option<String>,
    rust_version: Option<String>,
}

pub(super) async fn fetch_crates_io(
    ctx: &SiteContext<'_>,
    crate_name: &str,
    requested_version: Option<&str>,
) -> Option<FetchResult> {
    let api_url = join_base(
        &ctx.endpoints.crates_io,
        &format!("/api/v1/crates/{crate_name}"),
    )?;
    let payload = ctx.fetch_text(&api_url, "application/json").await?;
    let env: CratesIoEnvelope = serde_json::from_str(&payload.body).ok()?;
    let active_version = requested_version
        .and_then(|req| env.versions.iter().find(|v| v.num == req))
        .or_else(|| {
            let preferred = env
                .krate
                .max_stable_version
                .as_deref()
                .or(env.krate.max_version.as_deref());
            preferred.and_then(|ver| env.versions.iter().find(|v| v.num == ver))
        })
        .or_else(|| env.versions.first());

    let ver_label = active_version
        .map(|v| v.num.as_str())
        .or(env.krate.max_stable_version.as_deref())
        .or(env.krate.max_version.as_deref())
        .unwrap_or("unknown");

    let mut out = format!("# {} {ver_label} (crates.io)", env.krate.name);
    if let Some(desc) = env.krate.description.as_deref() {
        push_paragraph(&mut out, desc);
    }
    let mut meta = Vec::new();
    if let Some(lic) = active_version.and_then(|v| v.license.as_deref()) {
        meta.push(format!("- License: {lic}"));
    }
    if let Some(msrv) = active_version.and_then(|v| v.rust_version.as_deref()) {
        meta.push(format!("- Rust MSRV: {msrv}"));
    }
    if let Some(dl) = env.krate.downloads {
        meta.push(format!("- Downloads: {dl}"));
    }
    if let Some(repo) = env
        .krate
        .repository
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        meta.push(format!("- Repository: {repo}"));
    }
    if let Some(docs) = env
        .krate
        .documentation
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        meta.push(format!("- Documentation: {docs}"));
    }
    if let Some(home) = env
        .krate
        .homepage
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        meta.push(format!("- Homepage: {home}"));
    }
    if !env.krate.keywords.is_empty() {
        meta.push(format!("- Keywords: {}", env.krate.keywords.join(", ")));
    }
    if !env.krate.categories.is_empty() {
        meta.push(format!("- Categories: {}", env.krate.categories.join(", ")));
    }
    push_paragraph(&mut out, &meta.join("\n"));
    Some(ctx.build_result(SiteOutput {
        final_url: api_url,
        mime: "text/markdown",
        method: "site:crates-io",
        body: out,
        truncated: payload.truncated,
    }))
}

#[derive(Deserialize)]
struct NpmPackage {
    name: String,
    description: Option<String>,
    #[serde(rename = "dist-tags", default)]
    dist_tags: BTreeMap<String, String>,
    license: Option<Value>,
    homepage: Option<String>,
    repository: Option<Value>,
    #[serde(default)]
    keywords: Vec<String>,
    readme: Option<String>,
}

pub(super) async fn fetch_npm(
    ctx: &SiteContext<'_>,
    package: &str,
    requested_version: Option<&str>,
) -> Option<FetchResult> {
    let encoded = package.replace('/', "%2F");
    let suffix =
        requested_version.map_or_else(|| format!("/{encoded}"), |ver| format!("/{encoded}/{ver}"));
    let api_url = join_base(&ctx.endpoints.npm, &suffix)?;
    let payload = ctx.fetch_text(&api_url, "application/json").await?;
    let pkg: NpmPackage = serde_json::from_str(&payload.body).ok()?;

    let version = requested_version
        .or_else(|| pkg.dist_tags.get("latest").map(String::as_str))
        .unwrap_or("latest");
    let mut out = format!("# {} {version} (npm)", pkg.name);
    if let Some(desc) = pkg.description.as_deref() {
        push_paragraph(&mut out, desc);
    }
    let mut meta = Vec::new();
    if let Some(lic) = extract_npm_license(pkg.license.as_ref()) {
        meta.push(format!("- License: {lic}"));
    }
    if let Some(repo) = extract_npm_repo(pkg.repository.as_ref()) {
        meta.push(format!("- Repository: {repo}"));
    }
    super::push_homepage(&mut meta, pkg.homepage.as_deref());
    if !pkg.keywords.is_empty() {
        meta.push(format!("- Keywords: {}", pkg.keywords.join(", ")));
    }
    if !meta.is_empty() {
        push_paragraph(&mut out, &meta.join("\n"));
    }
    if let Some(readme) = pkg.readme.as_deref().filter(|r| !r.trim().is_empty()) {
        push_paragraph(&mut out, readme);
    }
    Some(ctx.build_result(SiteOutput {
        final_url: api_url,
        mime: "text/markdown",
        method: "site:npm",
        body: out,
        truncated: payload.truncated,
    }))
}

fn extract_npm_string_field(value: Option<&Value>, key: &str) -> Option<String> {
    let val = value?;
    if let Some(text) = val.as_str() {
        let trimmed = text.trim();
        return (!trimmed.is_empty()).then(|| trimmed.to_owned());
    }
    val.get(key).and_then(Value::as_str).map(ToOwned::to_owned)
}

fn extract_npm_license(value: Option<&Value>) -> Option<String> {
    extract_npm_string_field(value, "type")
}

fn extract_npm_repo(value: Option<&Value>) -> Option<String> {
    extract_npm_string_field(value, "url").map(|raw| raw.trim_start_matches("git+").to_owned())
}

#[derive(Deserialize)]
struct PyPiEnvelope {
    #[serde(rename = "info")]
    metadata: PyPiMetadata,
}

#[derive(Deserialize)]
struct PyPiMetadata {
    name: String,
    version: String,
    summary: Option<String>,
    author: Option<String>,
    license: Option<String>,
    requires_python: Option<String>,
    home_page: Option<String>,
    #[serde(default)]
    project_urls: BTreeMap<String, String>,
    description: Option<String>,
}

pub(super) async fn fetch_pypi(
    ctx: &SiteContext<'_>,
    package: &str,
    requested_version: Option<&str>,
) -> Option<FetchResult> {
    let suffix = requested_version.map_or_else(
        || format!("/pypi/{package}/json"),
        |ver| format!("/pypi/{package}/{ver}/json"),
    );
    let api_url = join_base(&ctx.endpoints.pypi, &suffix)?;
    let payload = ctx.fetch_text(&api_url, "application/json").await?;
    let env: PyPiEnvelope = serde_json::from_str(&payload.body).ok()?;
    let info = env.metadata;

    let mut out = format!("# {} {} (PyPI)", info.name, info.version);
    if let Some(summary) = info.summary.as_deref() {
        push_paragraph(&mut out, summary);
    }
    let mut meta = Vec::new();
    if let Some(lic) = info.license.as_deref().filter(|s| !s.trim().is_empty()) {
        meta.push(format!("- License: {}", lic.trim()));
    }
    if let Some(py) = info
        .requires_python
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        meta.push(format!("- Requires Python: {py}"));
    }
    if let Some(author) = info.author.as_deref().filter(|s| !s.trim().is_empty()) {
        meta.push(format!("- Author: {author}"));
    }
    if let Some(home) = info.home_page.as_deref().filter(|s| !s.trim().is_empty()) {
        meta.push(format!("- Homepage: {home}"));
    }
    for (label, url) in &info.project_urls {
        if !url.trim().is_empty() && Url::parse(url).is_ok() {
            meta.push(format!("- {label}: {url}"));
        }
    }
    if !meta.is_empty() {
        push_paragraph(&mut out, &meta.join("\n"));
    }
    if let Some(desc) = info.description.as_deref().filter(|d| !d.trim().is_empty()) {
        push_paragraph(&mut out, desc);
    }
    Some(ctx.build_result(SiteOutput {
        final_url: api_url,
        mime: "text/markdown",
        method: "site:pypi",
        body: out,
        truncated: payload.truncated,
    }))
}

pub(super) async fn fetch_pkg_go_dev(
    ctx: &SiteContext<'_>,
    module_path: &str,
    requested_version: Option<&str>,
) -> Option<FetchResult> {
    let suffix = requested_version.map_or_else(
        || format!("/{module_path}"),
        |ver| format!("/{module_path}@{ver}"),
    );
    let target = join_base(&ctx.endpoints.pkg_go_dev, &suffix)?;
    let payload = ctx
        .fetch_text(&target, "text/html, application/xhtml+xml;q=0.9")
        .await?;
    let inspection = inspect_html(&payload.body, &payload.final_url, payload.status.as_u16());
    let markdown = inspection.markdown?;
    let heading = requested_version.map_or_else(
        || format!("# {module_path} (pkg.go.dev)"),
        |ver| format!("# {module_path}@{ver} (pkg.go.dev)"),
    );
    let mut out = heading;
    push_paragraph(&mut out, &markdown);
    Some(ctx.build_result(SiteOutput {
        final_url: payload.final_url,
        mime: "text/markdown",
        method: "site:pkg-go-dev",
        body: out,
        truncated: payload.truncated,
    }))
}
