# Proposal: Developer Package, Security, and Docs Indexes

## Why

Developers routinely look up crate/npm/Go package metadata, dependency
advisories, and library API documentation. Routing these queries through generic
web search wastes paid search credits and misses structured registry metadata,
machine-readable `docs.rs` rustdoc JSON, and up-to-date library docsets.

## What Changes

- Add an effective `User-Agent` helper (`lookup/<ver> (+repo)` by default,
  overridable via `[http].user_agent`) honored by free HTTP fetches, package
  registries, and documentation indexers.
- Add `site:pkg-go-dev` to the Step 1 site handlers in [`sites.rs`][sites] and
  [`packages.rs`][packages].
- Add `lookup pkg` (`LookupClient::pkg`, MCP `pkg` tool) walking free package
  and advisory registries: `crates-io`, `npm`, `pkg-go-dev`, `deps-dev` (v3),
  and `osv` (`POST /v1/query`).
- Add `lookup docs` (`LookupClient::docs`, MCP `docs` tool) walking
  `context7` (optional `CONTEXT7_API_KEY` with keyless fallback), `docs-rs`
  (pure-Rust `ruzstd` decompression of rustdoc `.json.zst`), `deepwiki`
  (official MCP Streamable HTTP), and paid `alexandria` (Firecrawl developer
  index).
- Add `ProviderKey::Context7` (`CONTEXT7_API_KEY`), `[pkg]`, `[docs]`, and
  `[cache.ttl.pkg]` / `[cache.ttl.docs]` configuration tables, plus `SkillDoc`,
  [`docs/design/lookup.md`][design-doc], and changeset updates.

## Capabilities

### New Capabilities

- `dev-indexes`: Free-first developer package registry, vulnerability advisory,
  and library documentation lookup across CLI, Rust SDK, and MCP.

### Modified Capabilities

- None; existing `fetch`, `search`, `code`, `answer`, and `decide` contracts
  remain backwards-compatible while honoring `[http].user_agent`.

## Impact

- Adds pure-Rust `ruzstd` (MIT) to [`Cargo.toml`][root-toml] and
  [`crates/core/Cargo.toml`][core-toml] with zero native C dependencies.
- Expands `[mcp].tools` defaults with `"pkg"` and `"docs"` and adds `pkg` and
  `docs` CLI subcommands and `SkillDoc` guidance.

[sites]: ../../../../crates/core/src/fetch/sites.rs
[packages]: ../../../../crates/core/src/fetch/sites/packages.rs
[design-doc]: ../../../../docs/design/lookup.md
[root-toml]: ../../../../Cargo.toml
[core-toml]: ../../../../crates/core/Cargo.toml
