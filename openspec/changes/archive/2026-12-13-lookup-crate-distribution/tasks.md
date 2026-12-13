# Tasks: Publish and distribute the canonical `lookup` crate

## 1. Crate consolidation and feature-gated facade

- [x] 1.1 Rename `crates/cli` to `crates/lookup`, change the package and library name from `lookup-cli` / `lookup_cli` to `lookup`, and update root `Cargo.toml` (`members`, `default-members`) and `.copier-answers.yml` (`feature_sets` for `lookup`).
  Verify: `cargo metadata --locked --format-version 1` lists `lookup` at `crates/lookup` and removes `lookup-cli`.
- [x] 1.2 Add `default = ["cli"]`, `cli`, `mcp`, and `providers` features to `crates/lookup/Cargo.toml`, gate both `[[bin]] name = "lookup"` and `[[test]] name = "it"` with `required-features = ["cli"]`, and wire `#[cfg(feature = "...")]` plus `#[cfg_attr(docsrs, doc(cfg(...)))]` re-exports in `crates/lookup/src/lib.rs`.
  Verify: CI `verify:lint` and `check:features` pass across `--no-default-features`, `--features mcp`, `--features providers`, default `cli`, and `--all-features`.
- [x] 1.3 Update integration tests under `crates/lookup/tests/it/` to import `lookup::` instead of `lookup_cli::` and verify in `check:features` and `crates/core` that `--no-default-features` compiles without CLI or MCP dependencies.
  Verify: CI `verify:test`, `verify:coverage`, and `verify:doc` pass on the PR.

## 2. Distribution metadata, release config, and docs

- [x] 2.1 Add `[package.metadata.binstall]` to `crates/lookup/Cargo.toml` matching `.config/ver.yaml` `assets` archive names for `darwin-arm64`, `linux-x64`, and `linux-arm64`, and add a crate-level `crates/lookup/README.md` covering `cargo install lookup`, `cargo binstall lookup`, `mise use packslip:victor-software-house/lookup`, and `cargo add lookup --no-default-features`.
  Verify: `cargo package --list -p lookup` includes `README.md`, `Cargo.toml`, and `src/`; `check:docs` passes.
- [x] 2.2 Update `.config/ver.yaml` (`packages[0].name: lookup`, `pins[0].package: lookup`, header comment), `README.md`, `AGENTS.md`, and `docs/design/lookup.md`, and add a `.changeset/canonical-lookup-crate.md` fragment targeting `lookup`.
  Verify: CI `verify:static`, `Package check`, `Semver check`, and `template / Template` pass.

## 3. Scheduled crates.io bootstrap (after `2026-12-08 09:58 UTC`)

- [x] 3.1 Confirm `https://crates.io/api/v1/crates/lookup` returns HTTP 404 after `2026-12-08 09:58 UTC` (`2026-12-08 06:58 BRT`), merge the implementation PR, and merge the resulting `0.0.1-rc.7` Version PR.
  Verify: `release.yml` publishes the eight existing crates at `0.0.1-rc.7` and stages the mutable draft Release `v0.0.1-rc.7` awaiting bootstrap for `lookup`.
  Evidence (2026-12-08): Merged implementation [PR #57](https://github.com/victor-software-house/lookup/pull/57) and Version [PR #58](https://github.com/victor-software-house/lookup/pull/58) (`v0.0.1-rc.7`).
- [x] 3.2 Run `ver release bootstrap lookup` locally with `GH_TOKEN`, `VERCTL_REGISTRY_TOKEN`, and `VERCTL_OWNER_TOKEN` to create `lookup` on crates.io, register OIDC trusted publishing (`trustpub_only = true`), publish `lookup 0.0.1-rc.7`, and publish GitHub Release `v0.0.1-rc.7`.
  Verify: `https://crates.io/api/v1/crates/lookup` lists `0.0.1-rc.7` with trusted publishing enabled, `https://docs.rs/lookup` builds cleanly, and `cargo install lookup --version 0.0.1-rc.7` installs a working `lookup --version` binary.
  Evidence (2026-12-13): Verified via crates.io API (`max_version: 0.0.1-rc.7`, `trustpub_only: true`), GitHub Release `v0.0.1-rc.7`, and installed `lookup 0.0.1-rc.7` via Packslip.
- [x] 3.3 Yank prerelease versions `0.0.1-rc.1` through `0.0.1-rc.6` of `lookup-cli` on crates.io, archive `openspec/changes/lookup-crate-distribution/`, and close `LKP-031` in `tasks.yaml`.
  Verify: `crates.io` lists all `lookup-cli` versions as yanked and `mise run q check` passes.
  Evidence (2026-12-13): Yanked `lookup-cli@0.0.1-rc.1` through `0.0.1-rc.6` via `cargo yank` (keeping `0.0.0`), verified `yanked: true` on crates.io, archived change, and closed `LKP-031`.
