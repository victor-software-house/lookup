//! Generates `lookup`'s provider REST API bindings from vendored OpenAPI
//! descriptions using `progeny` and Askama templates.

mod emit;
mod slice;

use std::{
    collections::{BTreeMap, BTreeSet},
    env, fs, io,
    path::{Path, PathBuf},
    process::ExitCode,
};

use emit::{KeylessSupport, emit_provider_files, render_support_module, require_progeny_file};
use progeny::{
    Config as ProgenyConfig, DateTimeCrate, Decoding, Derive, Docs, Emit, Packaging, RejectError,
    SerdeImpl,
};
use serde::Deserialize;
use serde_json::Value;
use slice::slice_openapi;
use thiserror::Error;
use toml::de::Error as TomlError;

const SUPPORT_OUTPUT_PATH: &str = "crates/api-auth/src/support.rs";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RunMode {
    Write,
    Check,
}

#[derive(Debug, Deserialize)]
struct ProvidersManifest {
    providers: Vec<ProviderSpec>,
}

#[derive(Debug, Deserialize)]
struct ProviderSpec {
    name: String,
    format: SpecFormat,
    spec_path: PathBuf,
    generated_path: PathBuf,
    auth_method: String,
    #[serde(default)]
    allow_keyless: bool,
    required_paths: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum SpecFormat {
    Json,
    Yaml,
}

#[derive(Debug, Error)]
pub(crate) enum CodegenError {
    #[error("read {path}: {source}")]
    Read { path: PathBuf, source: io::Error },
    #[error("write {path}: {source}")]
    Write { path: PathBuf, source: io::Error },
    #[error("parse manifest {path}: {source}")]
    Manifest { path: PathBuf, source: TomlError },
    #[error("parse OpenAPI JSON {path}: {source}")]
    OpenApiJson {
        path: PathBuf,
        source: serde_json::Error,
    },
    #[error("parse OpenAPI YAML {path}: {detail}")]
    OpenApiYaml { path: PathBuf, detail: String },
    #[error("invalid OpenAPI structure: {provider}: root is not a JSON object")]
    RootNotObject { provider: String },
    #[error("invalid OpenAPI structure: {provider}: missing top-level `paths`")]
    MissingPaths { provider: String },
    #[error("invalid OpenAPI structure: {provider}: required path `{path}` missing from spec")]
    MissingRequiredPath { provider: String, path: String },
    #[error("invalid OpenAPI structure: no providers configured in .config/openapi-providers.toml")]
    EmptyManifest,
    #[error("progeny rejected spec: {0}")]
    Progeny(#[from] RejectError),
    #[error("transform generated output: progeny output missing `{file}`")]
    MissingProgenyFile { file: String },
    #[error("transform generated output: parse {label}: {source}")]
    ParseRust { label: String, source: syn::Error },
    #[error(
        "transform generated output: {provider}: expected `Client::new` in progeny output before removing it"
    )]
    MissingClientNew { provider: String },
    #[error(
        "transform generated output: {provider}: configured auth_method `{method}` not found on generated Client"
    )]
    MissingAuthMethod { provider: String, method: String },
    #[error("transform generated output: {provider}: generated_path has no parent directory")]
    MissingGeneratedParent { provider: String },
    #[error(
        "transform generated output: {provider}: progeny emitted a different src/support.rs than previous providers"
    )]
    DivergentSupport { provider: String },
    #[error("render template: {0}")]
    Template(String),
    #[error("generated files are out of date: {0}")]
    OutOfDate(String),
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("lookup-codegen failed: {err}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), CodegenError> {
    let mode = if env::args().any(|arg| arg == "--check") {
        RunMode::Check
    } else {
        RunMode::Write
    };
    let root = repo_root();
    let manifest_path = root.join(".config/openapi-providers.toml");
    let manifest_raw = fs::read_to_string(&manifest_path).map_err(|source| CodegenError::Read {
        path: manifest_path.clone(),
        source,
    })?;
    let manifest: ProvidersManifest =
        toml::from_str(&manifest_raw).map_err(|source| CodegenError::Manifest {
            path: manifest_path,
            source,
        })?;

    let mut expected_files: BTreeMap<PathBuf, String> = BTreeMap::new();
    let mut managed_dirs: Vec<PathBuf> = Vec::new();
    let mut shared_support: Option<String> = None;

    for provider in &manifest.providers {
        let raw_doc = load_spec(&root.join(&provider.spec_path), provider.format)?;
        let sliced = slice_openapi(&raw_doc, &provider.required_paths, &provider.name)?;
        let sliced_bytes =
            serde_json::to_vec(&sliced).map_err(|source| CodegenError::OpenApiJson {
                path: provider.spec_path.clone(),
                source,
            })?;

        let cfg = progeny_config(&provider.name);
        let output = progeny::generate(&sliced_bytes, &cfg)?;

        let support_src = require_progeny_file(&output.files, "src/support.rs")?;
        record_shared_support(&mut shared_support, support_src, &provider.name)?;

        let spec_display = provider.spec_path.to_string_lossy();
        let keyless = if provider.allow_keyless {
            KeylessSupport::Allowed
        } else {
            KeylessSupport::Disallowed
        };
        let emitted = emit_provider_files(
            &output.files,
            &provider.name,
            &spec_display,
            &provider.auth_method,
            keyless,
        )?;

        let generated_root = root.join(&provider.generated_path);
        let src_dir =
            generated_root
                .parent()
                .ok_or_else(|| CodegenError::MissingGeneratedParent {
                    provider: provider.name.clone(),
                })?;
        managed_dirs.push(src_dir.join("generated"));

        for (rel, content) in emitted {
            expected_files.insert(src_dir.join(rel), content);
        }
    }

    let raw_support = shared_support.ok_or(CodegenError::EmptyManifest)?;
    let support_rendered = render_support_module(&raw_support)?;
    expected_files.insert(root.join(SUPPORT_OUTPUT_PATH), support_rendered);

    let written = sync_outputs(&root, &expected_files, &managed_dirs, mode)?;
    eprintln!(
        "lookup-codegen: {} providers, {} files ({} written, mode={mode:?})",
        manifest.providers.len(),
        expected_files.len(),
        written,
    );
    Ok(())
}

fn load_spec(path: &Path, format: SpecFormat) -> Result<Value, CodegenError> {
    let raw = fs::read_to_string(path).map_err(|source| CodegenError::Read {
        path: path.to_path_buf(),
        source,
    })?;
    match format {
        SpecFormat::Json => {
            serde_json::from_str(&raw).map_err(|source| CodegenError::OpenApiJson {
                path: path.to_path_buf(),
                source,
            })
        }
        SpecFormat::Yaml => serde_saphyr::from_str(&raw).map_err(|err| CodegenError::OpenApiYaml {
            path: path.to_path_buf(),
            detail: err.to_string(),
        }),
    }
}

fn progeny_config(provider_name: &str) -> ProgenyConfig {
    let mut cfg = ProgenyConfig {
        emit: Emit {
            types: true,
            client: true,
            server: false,
        },
        docs: Docs::None,
        decoding: Decoding::Strict,
        serde_impl: SerdeImpl::HandWrittenWhereEligible,
        packaging: Packaging::Crate,
        ..ProgenyConfig::default()
    };
    cfg.formats.date_time = DateTimeCrate::Jiff;
    cfg.derives.insert(Derive::Default);
    cfg.package.name = format!("lookup_{provider_name}_api");
    cfg
}

fn record_shared_support(
    slot: &mut Option<String>,
    candidate: &str,
    provider_name: &str,
) -> Result<(), CodegenError> {
    match slot {
        Some(existing) if existing != candidate => Err(CodegenError::DivergentSupport {
            provider: provider_name.to_owned(),
        }),
        Some(_) => Ok(()),
        None => {
            *slot = Some(candidate.to_owned());
            Ok(())
        }
    }
}

fn sync_outputs(
    root: &Path,
    expected_files: &BTreeMap<PathBuf, String>,
    managed_dirs: &[PathBuf],
    mode: RunMode,
) -> Result<usize, CodegenError> {
    let expected_paths: BTreeSet<&PathBuf> = expected_files.keys().collect();
    let mut stale: Vec<String> = Vec::new();
    let mut written: usize = 0;

    for (dest, content) in expected_files {
        let current = fs::read_to_string(dest).ok();
        if current.as_deref() == Some(content.as_str()) {
            continue;
        }
        let rel = dest
            .strip_prefix(root)
            .unwrap_or(dest)
            .display()
            .to_string();
        match mode {
            RunMode::Check => stale.push(format!("  stale: {rel}")),
            RunMode::Write => {
                if let Some(parent) = dest.parent() {
                    fs::create_dir_all(parent).map_err(|source| CodegenError::Write {
                        path: parent.to_path_buf(),
                        source,
                    })?;
                }
                fs::write(dest, content).map_err(|source| CodegenError::Write {
                    path: dest.clone(),
                    source,
                })?;
                written += 1;
            }
        }
    }

    for dir in managed_dirs {
        if !dir.exists() {
            continue;
        }
        let mut existing = Vec::new();
        collect_files(dir, &mut existing)?;
        for path in existing {
            if expected_paths.contains(&path) {
                continue;
            }
            let rel = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .display()
                .to_string();
            match mode {
                RunMode::Check => stale.push(format!("  extra: {rel}")),
                RunMode::Write => {
                    fs::remove_file(&path)
                        .map_err(|source| CodegenError::Write { path, source })?;
                }
            }
        }
    }

    if !stale.is_empty() {
        return Err(CodegenError::OutOfDate(stale.join(", ")));
    }
    Ok(written)
}

fn collect_files(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), CodegenError> {
    let entries = fs::read_dir(dir).map_err(|source| CodegenError::Read {
        path: dir.to_path_buf(),
        source,
    })?;
    for entry in entries {
        let entry = entry.map_err(|source| CodegenError::Read {
            path: dir.to_path_buf(),
            source,
        })?;
        let path = entry.path();
        if path.is_dir() {
            collect_files(&path, out)?;
        } else {
            out.push(path);
        }
    }
    Ok(())
}

fn repo_root() -> PathBuf {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    manifest_dir
        .parent()
        .map_or_else(|| manifest_dir.to_path_buf(), Path::to_path_buf)
}
