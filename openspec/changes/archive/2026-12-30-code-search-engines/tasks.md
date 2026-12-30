# Tasks: Multi-engine public code search (`lookup code`)

## 1. Configuration, credentials, and Firecrawl `/search/developer` codegen

- [x] 1.1 Add `"/search/developer"` to `firecrawl` `required_paths` in [.config/openapi-providers.toml][openapi-providers] and regenerate [crates/firecrawl-api/src/generated.rs][firecrawl-generated].
  Verify: `mise run generate:check` passes and `lookup-firecrawl-api` exposes typed `/search/developer` operations.
  Evidence (2026-12-28 UTC): Added `"/search/developer"` and regenerated `crates/firecrawl-api/src/generated/{client,operations,types}.rs`; `mise run generate:check` passed (`5 providers, 21 files, 0 written`) on Linux.
- [x] 1.2 Add `[code]` config (`CodeConfig`) in [crates/core/src/config/code.rs][config-code], `[cache.ttl.code]` in [crates/core/src/config/limits.rs][config-limits], defaults in [defaults.toml][defaults-toml], and `ProviderKey::Sourcegraph` / `ProviderKey::GitLab` in [crates/core/src/credentials.rs][credentials-rs].
  Verify: config and credential tests parse `[code]`, `[cache.ttl.code]`, and new `ProviderKey` variants cleanly.
  Evidence (2026-12-28 UTC): Added `[code]`, `[cache.ttl.code]`, and `ProviderKey::{Sourcegraph,GitLab}`; `mise run test` passed all config and credential suites on Linux.

## 2. Core code search engine and adapters

- [x] 2.1 Implement `CodeProvider`, `CodeSearchScope`, `CodeQuery`, `CodeHit`, `CodeResult`, `CodeEndpoints`, `CodeError`, caching, and ordered fallback walking in [crates/core/src/providers/code.rs][providers-code].
  Verify: `lookup-core` integration tests prove fallback order, empty-hit fallthrough, `--regex` capability routing, and `--no-paid` enforcement.
  Evidence (2026-12-28 UTC): Implemented ordered walking, caching, and capability checks; `crates/core/tests/it/code_search.rs` passed all fallback, regex, and `--no-paid` cases on Linux.
- [x] 2.2 Implement `grep-app` MCP, `github` REST (`GitHubAuth`), `sourcegraph` SSE, `gitlab` v4, and `firecrawl` `/search/developer` adapters under `crates/core/src/providers/code/`.
  Verify: synthetic `.test` `wiremock` tests verify wire requests, SSE/JSON parsing, error handling, and zero secret leakage for all five engines.
  Evidence (2026-12-28 UTC): Implemented all five adapters with synthetic `.test` `wiremock` integration tests; `mise run test` and `mise run check:test-domains` passed on Linux.
- [x] 2.3 Add `CodeCallOptions` and cached `LookupClient::code` in [crates/core/src/client.rs][client-rs] and `LookupClientBuilder::code_endpoints`.
  Verify: SDK tests confirm cache hit/bypass/refresh and endpoint injection.
  Evidence (2026-12-28 UTC): Added `CodeCallOptions`, `LookupClient::code`, and `code_endpoints`; `lookup-core` cache hit, bypass, and refresh tests passed on Linux.

## 3. CLI, MCP tool, docs, and verification

- [x] 3.1 Add `lookup code` CLI subcommand in [crates/lookup/src/cli/code.rs][cli-code], `CodeOutput` in [crates/lookup/src/cli/output.rs][cli-output], and `code` MCP tool in [crates/mcp/src/][mcp-lib].
  Verify: CLI and MCP integration tests verify text, JSON, Markdown, and `outputSchema` responses.
  Evidence (2026-12-28 UTC): Added `lookup code` CLI and `code` MCP tool; `crates/lookup/tests/it/code_search.rs` and `crates/mcp/tests/it/code.rs` passed on Linux.
- [x] 3.2 Update [crates/lookup/src/cli/skill.rs][cli-skill], [docs/design/lookup.md][design-doc], rustdoc, `.changeset/code-search-engines.md`, and surface snapshots, then pass full Linux verification.
  Verify: `INSTA_UPDATE=no mise run -c verify` and `mise run specs ::: specs:budget` pass with zero errors.
  Evidence (2026-12-28 UTC): Updated skill, design doc, rustdoc, changeset, and snapshots; `deny`, `deny:advisories`, `format`, `lint`, `test`, `test:doc`, `doc`, `check:features`, `check:docs`, `generate:check`, `specs`, and `specs:budget` all passed.

[openapi-providers]: ../../../../.config/openapi-providers.toml
[firecrawl-generated]: ../../../../crates/firecrawl-api/src/generated.rs
[config-code]: ../../../../crates/core/src/config/code.rs
[config-limits]: ../../../../crates/core/src/config/limits.rs
[defaults-toml]: ../../../../crates/core/src/assets/defaults.toml
[credentials-rs]: ../../../../crates/core/src/credentials.rs
[providers-code]: ../../../../crates/core/src/providers/code.rs
[client-rs]: ../../../../crates/core/src/client.rs
[cli-code]: ../../../../crates/lookup/src/cli/code.rs
[cli-output]: ../../../../crates/lookup/src/cli/output.rs
[mcp-lib]: ../../../../crates/mcp/src/lib.rs
[cli-skill]: ../../../../crates/lookup/src/cli/skill.rs
[design-doc]: ../../../../docs/design/lookup.md
