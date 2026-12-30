# Tasks: Firecrawl v2 search, Alexandria discovery, and batch scrape

## 1. Codegen and configuration

- [x] 1.1 Add `allow_keyless` support in [codegen/src/main.rs][codegen-main], [codegen/src/emit.rs][codegen-emit], and [codegen/templates/client_mod.rs.j2][client-template], extend `firecrawl` `required_paths` in [.config/openapi-providers.toml][openapi-providers], and regenerate [crates/firecrawl-api/][firecrawl-api].
  Verify: `mise run generate:check` passes and `lookup-firecrawl-api` exposes typed search, gov, papers, batch-scrape, extract, and `new_keyless_with_client`.
  Evidence (2026-12-28 UTC): Added `allow_keyless` and extended `firecrawl` `required_paths`; `mise run generate:check` and `cargo check --manifest-path codegen/Cargo.toml` passed on Linux with zero drift.
- [x] 1.2 Add `[firecrawl]` config (`FirecrawlConfig`, `FirecrawlSearchLane`) in [crates/core/src/config/firecrawl.rs][config-firecrawl] and defaults in [defaults.toml][defaults-toml].
  Verify: config tests validate `[firecrawl]` defaults, `lane`, `keyless_fallback`, and non-zero poll/timeout durations.
  Evidence (2026-12-28 UTC): Added `[firecrawl]` config and validation; `firecrawl_config_rejects_invalid_settings` and config integration tests passed on Linux.

## 2. Core Firecrawl search, Alexandria, and batch adapters

- [x] 2.1 Add `SearchProvider::Firecrawl`, `FirecrawlSearchOptions`, `AlexandriaToolContract`, vertical `/search/gov` and `/search/research/papers` routing, and strict no-key-only keyless fallback in [crates/core/src/providers/firecrawl_search.rs][firecrawl-search] and [crates/core/src/providers/search.rs][providers-search].
  Verify: synthetic `.test` `wiremock` tests verify `/search`, Alexandria tools, `/search/gov`, `/search/research/papers`, keyless fallback only when key is absent, and flag validation.
  Evidence (2026-12-28 UTC): Implemented Firecrawl search, Alexandria decoding, vertical endpoints, and strict keyless guard; `crates/core/tests/it/firecrawl_search.rs` passed on Linux.
- [x] 2.2 Wire strict no-key-only keyless fallback into Firecrawl `/scrape` and implement `/batch/scrape` and `/extract` polling in [crates/core/src/paid_fetch/firecrawl_batch.rs][firecrawl-batch] and [crates/core/src/client.rs][client-rs].
  Verify: synthetic `.test` `wiremock` tests verify polling completion, timeout enforcement, keyless-only-without-key guard, and secret redaction.
  Evidence (2026-12-28 UTC): Wired keyless fallback into `/scrape` and added bounded `/batch/scrape` and `/extract` polling; `firecrawl_batch_scrape_and_extract_poll_to_completion_and_enforce_guards` passed on Linux.

## 3. CLI, MCP, docs, and verification

- [x] 3.1 Expose Firecrawl search flags and Alexandria tool rendering across [crates/lookup/src/cli.rs][cli-rs], [crates/lookup/src/cli/output.rs][cli-output], and [crates/mcp/src/][mcp-lib].
  Verify: CLI and MCP tests verify JSON, Markdown, and text output with Firecrawl search and Alexandria tool contracts.
  Evidence (2026-12-28 UTC): Added CLI/MCP Firecrawl flags and `## Alexandria Tools` rendering; `crates/mcp/tests/it/firecrawl.rs` and CLI tests passed on Linux.
- [x] 3.2 Update [crates/lookup/src/cli/skill.rs][cli-skill], [docs/design/lookup.md][design-doc], rustdoc, `.changeset/firecrawl-search-alexandria.md`, and surface snapshots, then pass full Linux verification.
  Verify: Linux verification (`deny`, `format`, `lint`, `test`, `test:doc`, `doc`, `check:features`, `check:docs`, `generate:check`) and `specs` / `specs:budget` pass.
  Evidence (2026-12-28 UTC): Updated skill, design doc, rustdoc, changeset, and 5 reviewed snapshots; all Linux verification gates, `specs`, and `specs:budget` passed.

[codegen-main]: ../../../../codegen/src/main.rs
[codegen-emit]: ../../../../codegen/src/emit.rs
[client-template]: ../../../../codegen/templates/client_mod.rs.j2
[openapi-providers]: ../../../../.config/openapi-providers.toml
[firecrawl-api]: ../../../../crates/firecrawl-api/src/lib.rs
[config-firecrawl]: ../../../../crates/core/src/config/firecrawl.rs
[defaults-toml]: ../../../../crates/core/src/assets/defaults.toml
[firecrawl-search]: ../../../../crates/core/src/providers/firecrawl_search.rs
[providers-search]: ../../../../crates/core/src/providers/search.rs
[firecrawl-batch]: ../../../../crates/core/src/paid_fetch/firecrawl_batch.rs
[client-rs]: ../../../../crates/core/src/client.rs
[cli-rs]: ../../../../crates/lookup/src/cli.rs
[cli-output]: ../../../../crates/lookup/src/cli/output.rs
[mcp-lib]: ../../../../crates/mcp/src/lib.rs
[cli-skill]: ../../../../crates/lookup/src/cli/skill.rs
[design-doc]: ../../../../docs/design/lookup.md
