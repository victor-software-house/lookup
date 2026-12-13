# distribution Specification

## Purpose

Define how the canonical `lookup` top-level package, feature-gated Rust facade, prebuilt release binaries, and crates.io releases are packaged and distributed.

## Requirements

### Requirement: Canonical `lookup` top-level crate

The workspace SHALL publish its top-level package as `lookup` from `crates/lookup`, shipping both the `lookup` binary and a feature-gated Rust library facade over the workspace crates.

#### Scenario: Zero-flag binary installation with Cargo

- **WHEN** a user runs `cargo install lookup` once a stable release is published (or `cargo install lookup --version <rc>` during the prerelease train) with default features
- **THEN** Cargo compiles and installs the `lookup` executable containing the CLI commands, daemon subcommands, and embedded `lookup mcp` server.

#### Scenario: Zero-CLI Rust SDK import via `lookup`

- **WHEN** a downstream crate depends on `lookup` with `default-features = false`
- **THEN** `lookup` re-exports the `lookup-core` SDK modules at the crate root without compiling `clap`, `ctl-core`, or `rmcp`.

#### Scenario: Optional MCP and provider feature tiers

- **WHEN** a downstream crate enables `features = ["mcp"]` or `features = ["providers"]` with `default-features = false`
- **THEN** `lookup` exposes `lookup::mcp` (re-exporting `lookup-mcp`) or `lookup::api` (re-exporting the five generated provider API crates) with matching `docs.rs` `doc(cfg(...))` annotations and zero CLI dependencies.

### Requirement: Prebuilt binary distribution metadata

`crates/lookup/Cargo.toml` and `.config/packslip.toml` SHALL describe matching GitHub Release tarballs for all supported release targets.

#### Scenario: Binary metadata aligns with release archives

- **WHEN** a release publishes `v{version}` tarballs for `aarch64-apple-darwin`, `x86_64-unknown-linux-gnu`, and `aarch64-unknown-linux-gnu`
- **THEN** `[package.metadata.binstall]` and `.config/packslip.toml` resolve the `lookup` binary from those exact release archives, and `packslip` ships shell completions and `share/usage/lookup.kdl`.

### Requirement: Single top-level release package and `lookup-cli` retirement

`.config/ver.yaml` SHALL track `lookup` as the virtual workspace release package and publish all nine crates in topological order without shipping a duplicate `lookup-cli` binary crate.

#### Scenario: Initial crates.io bootstrap after name availability

- **WHEN** the `lookup` crate name becomes available after `2026-12-08 09:58 UTC` and the release commit merges
- **THEN** `ver release bootstrap lookup` creates the `lookup` crate on crates.io, registers GitHub Actions OIDC trusted publishing with `trustpub_only = true`, publishes `lookup`, and publishes the GitHub Release.

#### Scenario: Pre-stable retirement of `lookup-cli`

- **WHEN** `lookup` is live and verified on crates.io and docs.rs
- **THEN** the prerelease versions `0.0.1-rc.1` through `0.0.1-rc.6` of `lookup-cli` are yanked so crates.io discovery directs callers to `lookup`.
