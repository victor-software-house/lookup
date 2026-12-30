# dev-indexes Specification

## Purpose

Define configurable compliant HTTP `User-Agent` headers, `site:pkg-go-dev`, multi-registry package and advisory lookup (`lookup pkg`), and multi-engine developer documentation lookup (`lookup docs`) across CLI, SDK, and MCP.

## Requirements

### Requirement: Configurable compliant User-Agent

`lookup` MUST send `lookup/<version> (+<repository>)` as the default
`User-Agent` across direct HTTP fetches, package registry calls, and
documentation indexers, and MUST honor a non-empty `[http].user_agent` override.

#### Scenario: Custom User-Agent override reaches registry requests

- **WHEN** `[http].user_agent` is set to `"custom-agent/2.0"`
- **THEN** `lookup pkg` and all `lookup docs` indexers (`context7`, `docs-rs`,
  `deepwiki`, `alexandria`) send `User-Agent: custom-agent/2.0`

### Requirement: Step 1 Go package site handler

`lookup fetch` MUST recognize `pkg.go.dev/<module>` URLs as `site:pkg-go-dev`
and extract clean Markdown module documentation before generic HTML steps.

#### Scenario: Fetching a pkg.go.dev URL

- **WHEN** a user fetches `https://pkg.go.dev/example.test/mod`
- **THEN** `match_site` resolves `SiteMatch::PkgGoDev` and returns Markdown
  with `method = "site:pkg-go-dev"`

### Requirement: Multi-registry package and advisory lookup

`lookup pkg` MUST support `crates-io`, `npm`, `pkg-go-dev`, `deps-dev`, and
`osv` across CLI, `LookupClient::pkg`, and MCP `pkg`, caching results in
`unixd-cache` with `[cache.ttl.pkg]`.

#### Scenario: Ecosystem-aware package search and OSV advisories

- **WHEN** a caller queries `lookup pkg` with `--ecosystem cargo` or
  `--provider osv`
- **THEN** `lookup` returns structured `PkgHit` records including version,
  canonical URL, metadata, and any reported `PkgAdvisory` items

### Requirement: Multi-engine developer documentation lookup

`lookup docs` MUST support `context7` (optional `CONTEXT7_API_KEY` with keyless
fallback), `docs-rs` (bounded pure-Rust `ruzstd` rustdoc JSON decoding),
`deepwiki` (MCP Streamable HTTP), and paid `alexandria` across CLI,
`LookupClient::docs`, and MCP `docs`.

#### Scenario: Decompressing docs.rs zstd rustdoc JSON

- **WHEN** `docs.rs` serves `application/zstd` rustdoc JSON for a crate
- **THEN** `docs-rs` decompresses it under a 32 MiB cap and returns matching
  documented API items

#### Scenario: Paid docs fallback respects no-paid policy

- **WHEN** `--no-paid` is set on `lookup docs`
- **THEN** `alexandria` is skipped while free indexers continue normally
