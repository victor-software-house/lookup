# Design: Developer Package, Security, and Docs Indexes

## Context

`lookup` already serves free Step 1 site handlers (`crates.io`, `npm`, `pypi`,
`docs.rs`) and multi-engine code search (`lookup code`). Adding first-class
`lookup pkg` and `lookup docs` commands completes the free-first developer
resource surface across registries, vulnerability advisories, rustdoc JSON,
repository wikis, and versioned library documentation.

## Decisions

### User-Agent policy and redirect isolation

`effective_user_agent(http: &HttpConfig)` in [`http.rs`][http] returns a
trimmed `[http].user_agent` override when configured, or defaults to
`lookup/<version> (+https://github.com/victor-software-house/lookup)` to comply
with `crates.io` crawler policy. Public unauthenticated registry/docs requests
follow up to 5 redirects; authenticated requests (`Context7` with
`CONTEXT7_API_KEY` and Firecrawl `alexandria`) run over `RedirectPolicy::none()`
so credentials never cross origins.

### Package and advisory registries (`lookup pkg`)

[`providers/pkg.rs`][pkg-mod] defines `PkgProvider` (`crates-io`, `npm`,
`pkg-go-dev`, `deps-dev`, `osv`), `PkgEcosystem`, `PkgQuery`, `PkgHit`,
`PkgAdvisory`, `PkgResult`, `PkgError`, `PkgEndpoints`, and `pkg_cache_key`
(caching by schema version, endpoints fingerprint, provider selection,
ecosystem, version, advisories flag, limit, and query). Default order walks
ecosystem-matched free registries first, then `deps-dev` and `osv`.

### Library documentation indexers (`lookup docs`)

[`providers/docs.rs`][docs-mod] defines `DocsProvider` (`context7`, `docs-rs`,
`deepwiki`, `alexandria`), `DocsQuery`, `DocsHit`, `DocsResult`, `DocsError`,
`DocsEndpoints`, and `docs_cache_key`:

- `context7` resolves library IDs via `/api/v2/libs/search` (skipping directly
  when the query begins with `/`) and retrieves focused snippets via
  `/api/v2/context`, using `CONTEXT7_API_KEY` when set and keyless access when
  unset.
- `docs-rs` fetches `/crate/{name}/{version|latest}/json`, detects
  `application/zstd` or zstd frame magic, decompresses with pure-Rust `ruzstd`
  under a strict 32 MiB output cap, and filters rustdoc `index` items by
  `--topic`.
- `deepwiki` invokes official MCP Streamable HTTP tools (`ask_question` when
  `--topic` is set, otherwise `read_wiki_structure`) for `owner/repo` targets.
- `alexandria` delegates to Firecrawl `/search/developer` and skips cleanly
  under `--no-paid` or missing `FIRECRAWL_API_KEY`.

### Surface parity

[`client/dev_indexes.rs`][client-dev] exposes `LookupClient::pkg` and
`LookupClient::docs` with `unixd-cache` TTLs (`1h`/`24h` for `pkg`, `6h`/`72h`
for `docs`). CLI subcommands live in [`cli/pkg.rs`][cli-pkg] and
[`cli/docs.rs`][cli-docs], MCP handlers live in [`mcp/src/pkg.rs`][mcp-pkg] and
[`mcp/src/docs.rs`][mcp-docs], and [`skill.rs`][skill] updates `SkillDoc` and
`CommandMeta` together.

[http]: ../../../../crates/core/src/http.rs
[pkg-mod]: ../../../../crates/core/src/providers/pkg.rs
[docs-mod]: ../../../../crates/core/src/providers/docs.rs
[client-dev]: ../../../../crates/core/src/client/dev_indexes.rs
[cli-pkg]: ../../../../crates/lookup/src/cli/pkg.rs
[cli-docs]: ../../../../crates/lookup/src/cli/docs.rs
[mcp-pkg]: ../../../../crates/mcp/src/pkg.rs
[mcp-docs]: ../../../../crates/mcp/src/docs.rs
[skill]: ../../../../crates/lookup/src/cli/skill.rs
