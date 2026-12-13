# Design: Canonical `lookup` crate and workspace distribution

## Goal

Distribute every layer of the workspace through clean, predictable crate names so command-line users, Rust library callers, MCP embedders, and direct API-client users each pull only what they need.

## Crate roles and dependency graph

The workspace keeps its layered crate boundary and promotes the top-level crate to `lookup`:

```text
lookup-api-auth ──► lookup-exa-api        ┐
                    lookup-perplexity-api ├─► lookup-core ──► lookup-mcp ──┐
                    lookup-firecrawl-api  │        │                       ▼
                    lookup-parallel-api   │        └──────────────► lookup (crates/lookup)
                    lookup-typesafe-api   ┘                         ├─ bin: lookup (feature = cli, default)
                                                                    ├─ lib root: lookup_core re-exports
                                                                    ├─ lib::mcp (feature = mcp)
                                                                    ├─ lib::cli, lib::format (feature = cli)
                                                                    └─ lib::api (feature = providers)
```

| Crate | Path | Audience | Purpose |
|:--|:--|:--|:--|
| `lookup` | `crates/lookup` | CLI users and Rust facade users | Ships the `lookup` binary by default (`default = ["cli"]`) and re-exports the workspace library surface behind opt-in features |
| `lookup-core` | `crates/core` | Rust apps and language bindings | Pure Rust SDK (`LookupClient`, fetch, search, answer, decide, map, crawl, cache, daemon, credentials) with zero CLI or MCP dependencies |
| `lookup-mcp` | `crates/mcp` | Rust MCP embedders | Reusable `rmcp` MCP server over `lookup-core` with zero CLI dependencies |
| `lookup-api-auth` | `crates/api-auth` | Internal and API-client users | Shared `SensitiveHeader` and auth macro for generated API crates |
| `lookup-exa-api`, `lookup-perplexity-api`, `lookup-firecrawl-api`, `lookup-parallel-api`, `lookup-typesafe-api` | `crates/*-api` | Direct provider API callers | Standalone generated OpenAPI clients |
| `codegen` | `crates/codegen` | Contributors only (`publish = false`) | Generates the five API clients from pinned OpenAPI descriptions |

## Feature tiers in `crates/lookup`

`crates/lookup/Cargo.toml` defines three explicit features so every Cargo command works cleanly:

```toml
[features]
default = ["cli"]
cli = [
  "mcp",
  "dep:anyhow",
  "dep:clap",
  "dep:ctl-core",
  "dep:serde",
  "dep:tokio",
  "dep:unixd",
  "dep:url",
]
mcp = ["dep:lookup-mcp"]
providers = [
  "dep:lookup-exa-api",
  "dep:lookup-firecrawl-api",
  "dep:lookup-parallel-api",
  "dep:lookup-perplexity-api",
  "dep:lookup-typesafe-api",
]

[[bin]]
name = "lookup"
path = "src/main.rs"
required-features = ["cli"]

[[test]]
name = "it"
path = "tests/it/main.rs"
required-features = ["cli"]
```

This layout satisfies every common installation path without requiring extra crates or flags for CLI users:

1. `cargo install lookup` enables default features (`cli`) and builds the `lookup` binary with zero extra flags once stable `0.0.1` ships (while on the `rc` train, callers pass `--version 0.0.1-rc.7` because Cargo skips prereleases by default).
2. `cargo add lookup --no-default-features` compiles only `lookup-core` with zero `clap`, `ctl-core`, or `rmcp` dependencies.
3. `cargo add lookup --no-default-features --features mcp` exposes `lookup::mcp` over `lookup-core` without CLI dependencies.
4. `cargo add lookup --no-default-features --features providers` exposes `lookup::api::{exa, firecrawl, parallel, perplexity, typesafe}` for typed provider requests.
5. `cargo add lookup-core` remains the minimal direct dependency for downstream Rust libraries and future foreign-function bindings (`napi-rs`, `PyO3`, `UniFFI`).

Gating `[[test]] name = "it"` on `required-features = ["cli"]` keeps `--no-default-features` target builds clean while `crates/lookup/tests/it/` exercises the CLI binary and `lookup::cli::output`.
Feature-isolation checks for `--no-default-features` run through `check:features` and `crates/core` tests, which compile without `cli` or `mcp`.

`crates/lookup/src/lib.rs` gates `pub mod cli`, `pub mod format`, `pub mod mcp`, and `pub mod api` with `#[cfg(feature = "...")]` and `#[cfg_attr(docsrs, doc(cfg(feature = "...")))]` so `docs.rs/lookup` marks every optional module clearly.
Workspace `check:features` verifies `--no-default-features`, `--no-default-features --features mcp`, `--no-default-features --features providers`, default `cli`, and `--all-features` on every pull request.

## Distribution channels

Every distribution channel installs the same `lookup` binary and release artifacts:

| Channel | Command | Backing metadata |
|:--|:--|:--|
| Cargo source build | `cargo install lookup` | `crates/lookup/Cargo.toml` (`default = ["cli"]`) |
| Prebuilt Cargo binary | `cargo binstall lookup` | `[package.metadata.binstall]` in `crates/lookup/Cargo.toml` |
| Mise packslip | `mise use packslip:victor-software-house/lookup` | `.config/packslip.toml` and signed `packslip.sigstore.json` |
| GitHub Releases | Download tarball or macOS `.pkg` / `.app.zip` | `.config/ver.yaml` `assets` and `LKP-020` Apple signing |
| Rust library | `cargo add lookup --no-default-features` or `cargo add lookup-core` | Crates.io workspace release |

`[package.metadata.binstall]` points at the `verctl` GitHub Release tarball URLs (`v{version}`) for `aarch64-apple-darwin`, `x86_64-unknown-linux-gnu`, and `aarch64-unknown-linux-gnu` so `cargo-binstall` downloads verified archives instead of compiling from source.

## Release orchestration and `lookup-cli` retirement

`.config/ver.yaml` changes `packages[0].name` and `pins[0].package` from `lookup-cli` to `lookup`.
Because `Cargo.toml` is a virtual workspace, `verctl` publishes all nine publishable crates in topological order (`lookup-api-auth`, the five generated API crates, `lookup-core`, `lookup-mcp`, and `lookup` last) under one shared version.

`lookup-cli` has only prerelease versions (`0.0.1-rc.1` through `0.0.1-rc.6`) and no stable release.
Replacing `lookup-cli` directly with `lookup` before cutting `0.0.1` avoids maintaining two crates that ship the same binary.
After `lookup` is bootstrapped and verified on crates.io, yanking `lookup-cli` `0.0.1-rc.1` through `0.0.1-rc.6` removes duplicate search results while keeping existing lockfiles resolvable.

## Scheduled bootstrap window

The `lookup` crate name opens for registration on crates.io after `2026-12-08 09:58 UTC` (`2026-12-08 06:58 BRT`).
The rollout runs in two steps:

1. Land this plan (`LKP-031`) now and prepare the implementation PR (`crates/cli` to `crates/lookup`, feature tiers, `binstall` metadata, `ver.yaml`, and a `.changeset` fragment).
2. After `2026-12-08 09:58 UTC`, verify `https://crates.io/api/v1/crates/lookup` returns HTTP 404, merge the implementation PR, merge the resulting `0.0.1-rc.7` Version PR, and run `ver release bootstrap lookup` locally with `GH_TOKEN`, `VERCTL_REGISTRY_TOKEN`, and `VERCTL_OWNER_TOKEN` so crates.io registers `lookup`, enables OIDC trusted publishing (`trustpub_only = true`), publishes `lookup 0.0.1-rc.7`, and publishes the GitHub Release.
