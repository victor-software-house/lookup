# Proposal: Publish and distribute the canonical `lookup` crate

## Motivation

The `lookup` crate name on crates.io becomes available for registration after `2026-12-08 09:58 UTC`.
Today the workspace publishes the binary under `lookup-cli` while keeping the pure Rust software development kit (SDK) in `lookup-core` and the Model Context Protocol (MCP) server in `lookup-mcp`.
Because no stable `0.0.1` release has shipped yet, consolidating the top-level package under `lookup` before cutting `0.0.1` lets callers run `cargo install lookup`, `cargo binstall lookup`, and `cargo add lookup --no-default-features` without guessing a suffixed crate name.
Tracked as `LKP-031` in `tasks.yaml`.

## Changes

- Move `crates/cli` (`lookup-cli`) to `crates/lookup` (`lookup`) and make `crates/lookup` the default workspace member.
- Expose `lookup` as both the canonical binary crate (`default = ["cli"]`) and a feature-gated Rust facade over `lookup-core`, optional `mcp` (`lookup-mcp`), and optional `providers` (the five generated provider API crates).
- Add `[package.metadata.binstall]` and `docs.rs` feature labels to `crates/lookup/Cargo.toml` alongside the existing `.config/packslip.toml` manifest and GitHub Release tarballs.
- Switch `.config/ver.yaml` from `lookup-cli` to `lookup` while keeping the `rc` prerelease train active for the initial bootstrap release.
- Retire `lookup-cli` after `lookup` is bootstrapped and verified on crates.io by yanking its prerelease versions (`0.0.1-rc.1` through `0.0.1-rc.6`).

## Capabilities

### New Capabilities

- `distribution`: Canonical `lookup` crate packaging, feature-gated library and binary tiers, crates.io trusted publishing bootstrap, `cargo-binstall` metadata, and pre-stable retirement of `lookup-cli`.

### Modified Capabilities

None.

## Impact

- Workspace layout: `crates/cli` renames to `crates/lookup`, and the package name changes from `lookup-cli` to `lookup`.
- Release configuration: `.config/ver.yaml`, root `Cargo.toml`, `README.md`, `AGENTS.md`, and `docs/design/lookup.md` name `lookup` as the top-level crate.
- External consumers: `lookup-core`, `lookup-mcp`, `lookup-api-auth`, and all five generated `lookup-*-api` crates keep their names and public APIs.
- Bootstrap schedule: the implementation PR merges after `2026-12-08 09:58 UTC`, followed by a one-time `ver release bootstrap lookup` run to claim the name and enable crates.io trusted publishing (`trustpub_only = true`).
