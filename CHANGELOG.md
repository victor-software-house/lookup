# Changelog

## lookup [0.0.1-rc.14](https://github.com/victor-software-house/lookup/compare/v0.0.1-rc.13...v0.0.1-rc.14) - 2026-12-30

- Upgrade `unixd` to `0.1.0-rc.4` and `ctl-core` to `0.9.0-rc.31`, ensuring private `0700` daemon socket directories and omitting the repeated skill summary below the heading ([`2464908`](https://github.com/victor-software-house/lookup/commit/2464908c943423530c38a65686928fb25273da74)).

## lookup [0.0.1-rc.13](https://github.com/victor-software-house/lookup/compare/v0.0.1-rc.12...v0.0.1-rc.13) - 2026-12-29

### Changed

- Upgrade `bok` to `0.0.4` and `ctl-core` to `0.9.0-rc.19` ([`35c38c3`](https://github.com/victor-software-house/lookup/commit/35c38c31565eb8c00c25e6040565fa9de654127c)).
- Upgrade `ctl-core` and `ctl-fixture` to `0.9.0-rc.30` and `bok` to `0.0.5`, adopting declarative `ctl_core::doc!` presentation and compact help table wrapping across CLI outputs ([`9ce1f64`](https://github.com/victor-software-house/lookup/commit/9ce1f64abf7557ba885c0e96121d93bcb10a41e1)).
- Upgrade `ctl-core` and `ctl-fixture` to `0.9.0-rc.18` and `bok` to `0.0.3`, replacing manual `FromStr` parsing with `bok::EnumStr` (`trim`, `case_insensitive`, `parse_str`) and collapsing per-field `#[bok(nested)]` onto `Config` ([`a5e56a6`](https://github.com/victor-software-house/lookup/commit/a5e56a6f611ff38555f011c56ebb3373ce77254a)).
- Add free developer package, security advisory, and library documentation indexes (`lookup pkg`, `lookup docs`, `site:pkg-go-dev`, and MCP `pkg`/`docs` tools), compliant default and configurable `[http].user_agent` headers, `ProviderKey::Context7`, and pure-Rust `ruzstd` decompression for `docs.rs` rustdoc JSON ([`ba0ee57`](https://github.com/victor-software-house/lookup/commit/ba0ee57d25bfae6019861bc3056997292d92a933)).
- Add Exa (`instant`/`fast`/`deep-lite`/`deep-reasoning`, `--exa-category`, `--until`, validated custom `--output-schema`, `/agent/runs`), Perplexity (`--until`, `--recency`, `--lang`, `--country`, `/v1/context` `criteria` and `max_age_seconds`, `/v1/async/sonar`), and Parallel (`DecideProvider::Parallel` via `/v1/decisions`, multi-query `search_queries`, `/v1/tasks/runs`, `/v1/responses`) provider parity and bounded async research SDK workflows ([`74ed012`](https://github.com/victor-software-house/lookup/commit/74ed0122f85b517a2964a98a904dabbad0db1e84)).

### Breaking

- Add multi-engine public code search (`lookup code`, `LookupClient::code`, and the MCP `code` tool) across `grep-app` MCP (`https://mcp.grep.app`), GitHub REST (`GitHubAuth`), Sourcegraph SSE, GitLab v4, and Firecrawl's generated `/search/developer` endpoint, plus `[code]` configuration, `[cache.ttl.code]`, and `ProviderKey::Sourcegraph` / `ProviderKey::GitLab` ([`59c46ce`](https://github.com/victor-software-house/lookup/commit/59c46ced2817c386e10c4daa06028f5459cbc366)).
- Add Firecrawl v2 search (`SearchProvider::Firecrawl`), 0-credit Alexandria tool catalogue discovery (`--source alexandria` / `--domain-tools`), vertical `/search/gov` and `/search/research/papers` routing, bounded `/batch/scrape` and `/extract` polling, and strict no-key-only keyless fallback controlled by `[firecrawl]` ([`e988fcc`](https://github.com/victor-software-house/lookup/commit/e988fcc913c22ed445e0d750dd9258371be3e362)).
- Add host-scoped GitHub authentication (`GitHubAuth`), `gh` CLI discovery, GitHub App OAuth Device Flow (`lookup auth login github` / `logout github`) backed by `unixd-secrets`, `[github]` configuration, and `X-RateLimit-*` header tracking wired into `site:github` and `lookup auth status` ([`b86e52f`](https://github.com/victor-software-house/lookup/commit/b86e52fd9206641b3df375ee62ff35c787687c87)).
- Migrate all five OpenAPI provider clients from `progenitor` to an excluded `progeny 0.3.0` + `askama` code generator (`codegen/`) sharing a single `lookup-api-auth::support` runtime, retiring `to-3.0.jq`, `progenitor`, `regress`, and 41 transitive crates ([`d42ce97`](https://github.com/victor-software-house/lookup/commit/d42ce971c50fb5608711465c0471197fe8d25ac6)).
- Sync with Copier template `v0.0.257`, adopt `bok 0.0.4` and `ctl-core`/`ctl-fixture 0.9.0-rc.19`, refresh all five vendored OpenAPI specs, migrate catch-all errors to structured `thiserror` variants, and eliminate manual twin-struct field projections across `lookup-core`, `lookup-mcp`, and `lookup` ([`f2e49b0`](https://github.com/victor-software-house/lookup/commit/f2e49b0cd094e264ec0d3c236c2dfe67495ca2cf)).

## lookup [0.0.1-rc.12](https://github.com/victor-software-house/lookup/compare/v0.0.1-rc.11...v0.0.1-rc.12) - 2026-12-26

- Adopt `bok` `0.0.1` across `lookup-core` for `With` config updates, `EnumStr` provider and mode enums, and compile-time TOML `Defaults` loaded from `crates/core/src/assets/defaults.toml` ([`f7d24d8`](https://github.com/victor-software-house/lookup/commit/f7d24d872f70da2e05fe4b0531d410321c8a7fd4)).

## lookup [0.0.1-rc.11](https://github.com/victor-software-house/lookup/compare/v0.0.1-rc.10...v0.0.1-rc.11) - 2026-12-24

### Breaking

- Upgrade `ctl-core` to `0.9.0-rc.13` with aligned skill tables and CLI surface snapshots.
  Add D8-A CLI skill details and D11 MCP server instructions ([`7493cbd`](https://github.com/victor-software-house/lookup/commit/7493cbd6258270b441fb31beaca0190faf2c3a7b)).

## lookup [0.0.1-rc.10](https://github.com/victor-software-house/lookup/compare/v0.0.1-rc.9...v0.0.1-rc.10) - 2026-12-23

### Breaking

- Adopt `ctl-core` `0.9.0-rc.9` structured `Document` AST, native progressive `lookup skill` (`providers`, `auth`, `decisions`, `config`), and `lookup describe`, pack the generated Tier 1 skill stub into release archives via `packslip`, and list `parallel` in `lookup auth set|delete` ([`b8ff5af`](https://github.com/victor-software-house/lookup/commit/b8ff5af32a0f5fa469275d3d52087af59119a681)).

## lookup [0.0.1-rc.9](https://github.com/victor-software-house/lookup/compare/v0.0.1-rc.8...v0.0.1-rc.9) - 2026-12-22

### Breaking

- Retry Perplexity HTTP 429 responses in `lookup answer` using `Retry-After` up to configurable `[answer]` count (`retry_429_max_retries`, default `2`) and total wait (`retry_429_max_wait`, default `5s`) bounds, all within the request timeout, before falling back to the next provider ([`aad30bc`](https://github.com/victor-software-house/lookup/commit/aad30bc8ffa0c20cf428eba5e64d409fccb40d08)).

## lookup [0.0.1-rc.8](https://github.com/victor-software-house/lookup/compare/v0.0.1-rc.7...v0.0.1-rc.8) - 2026-12-21

- Move to `ctl-core` 0.9.0-rc.7 and `unixd` 0.1.0-rc.2.
  `lookup daemon install` now writes a unit that uses named socket activation; a unit installed earlier keeps working ([`7e6a64d`](https://github.com/victor-software-house/lookup/commit/7e6a64d0501d2f9589f488c6986bf3fb8f9ce659)).

## lookup [0.0.1-rc.7](https://github.com/victor-software-house/lookup/compare/v0.0.1-rc.6...v0.0.1-rc.7) - 2026-12-08

### Breaking

- Promote `crates/cli` (`lookup-cli`) to the canonical `lookup` crate (`crates/lookup`) with `default = ["cli"]`, opt-in `mcp` and `providers` facade features, and `[package.metadata.binstall]` prebuilt archive metadata ([`dfb3f43`](https://github.com/victor-software-house/lookup/commit/dfb3f43109ee2827202ffae79d3be3a168887bae)).

## lookup-cli 0.0.1-rc.6

- Expose Exa `additionalQueries` (`--additional-query` / MCP `additional_queries`, up to 10 variations on `type=deep`) across `search` and `synthesize`, isolate cache keys by additional queries and effective Exa mode, and auto-route multi-claim Exa inline Decisions (`>= 2` questions) and `additionalQueries` requests to `type=deep` unless `--type` is explicitly set ([`02c2d1c`](https://github.com/victor-software-house/lookup/commit/02c2d1c656a7095018d9456a32dbc46b2016a17e)).
- Add MCP 2026-07-28 tool annotations, typed output schemas, unified `lookup://pages/{id}` and `lookup://artifacts/{id}` resource templates, progress notifications on batch fetch and crawl, and real upstream cost, latency, and cache telemetry across fetch, search, synthesize, and answer ([`133994f`](https://github.com/victor-software-house/lookup/commit/133994fe00c406768e44aaff022374d6bdce9a2b)).

## lookup-cli 0.0.1-rc.5

- Add `lookup completion <shell>`, `--usage-spec` KDL generation, and signed `packslip.sigstore.json` release manifests ([`c5d6658`](https://github.com/victor-software-house/lookup/commit/c5d665867e8968814878786c5bd0a4ce19eb2cd5)).

## lookup-cli 0.0.1-rc.4

### Breaking

- Add the generated `lookup-parallel-api` OpenAPI client (`POST /v1/search` and `POST /v1/extract`) and optional `parallel` search and paid-fetch provider support (`PARALLEL_API_KEY`, `[parallel]` config with `search` mode and `max_age_seconds` freshness routing, and full-content forum extraction) ([`2cf0509`](https://github.com/victor-software-house/lookup/commit/2cf0509fa672409da0ba44782ac9ae03d1e3fb25)).

## lookup-cli 0.0.1-rc.3

### Breaking

- Strip OpenAPI `default` values from optional request-body properties in `crates/codegen` so generated `lookup-exa-api`, `lookup-firecrawl-api`, and `lookup-perplexity-api` request builders emit `Option<T>` with `skip_serializing_if = "Option::is_none"` and omit unset fields on the wire, fixing Exa `type: "lite"` HTTP 400 errors on `stream`, `contents.livecrawlTimeout`, and `contents.subpages` ([`54f1db2`](https://github.com/victor-software-house/lookup/commit/54f1db2394823f3bf285f8800e86103c4239918a)).

## lookup-cli 0.0.1-rc.2

### Breaking

- Add typed System-1 Decisions (`noul`, `choice`, `score`) across `lookup-core`, `lookup-mcp`, and `lookup-cli`, generated `lookup-typesafe-api` and Perplexity `/v1/decisions` clients, shared `lookup-api-auth`, calibrated `unsettled` detection, short and long context routing, and uniform crate directory names under `crates/` ([`524479c`](https://github.com/victor-software-house/lookup/commit/524479cda037fb634fbb6f09c7dba1ef70809c34)).

## lookup-cli 0.0.1-rc.1

- Initial release candidate for `lookup-cli`, `lookup-core`, `lookup-mcp`, and the generated API crates (`lookup-exa-api`, `lookup-perplexity-api`, `lookup-firecrawl-api`) ([`07552c8`](https://github.com/victor-software-house/lookup/commit/07552c871a2979f32183d867dca202bc06849393)).
