# Tasks: Typed Decisions and Standalone Decider Providers

## 1. Shared auth crate and generated API clients

- [x] 1.1 Create `crates/api-auth` (`lookup-api-auth`) and migrate `exa-api`, `firecrawl-api`, and `perplexity-api` to eliminate duplicated `ApiKey` / `ClientHooks` code.
  Verify: `mise run verify` and zero IntelliJ `DuplicatedCode` warnings on `crates/*-api/src/lib.rs`.
- [x] 1.2 Enable `POST /v1/decisions` in `crates/perplexity-api/openapi/to-3.0.jq`, regenerate, and add wiremock fixture tests.
  Verify: `mise run generate:check` and `perplexity-api` integration tests pass.
- [x] 1.3 Create `crates/typesafe-api` (`lookup-typesafe-api`) with vendored `openapi/typesafe.json`, `to-3.0.jq`, `codegen` output, `.copier-answers.yml` / `.config/ver.yaml` registration, and wiremock fixture tests.
  Verify: `mise run generate:check`, `mise run template:check`, and `typesafe-api` integration tests pass.

## 2. Shared Decisions domain, routing, and workspace cleanup

- [x] 2.1 Add `ProviderKey::Typesafe` (`TYPESAFE_API_KEY`) to `SecretBroker`, `PaidKeys`, and `lookup auth`, and deduplicate `non_empty_env`, `join_paragraphs`, and site helpers.
  Verify: `lookup-core` credential and site tests pass.
- [x] 2.2 Implement `crates/core/src/decisions` (`DecisionQuestion`, shorthand + JSON parser, `DecisionCalibration`, `DecisionAnswer`, short/long router, TypeSafe 400 retry, dilution guard, caching, `[decide]` config).
  Verify: unit and wiremock integration tests covering all question types, unsettled bands, routing crossover, 400 failover, and cache key isolation.
- [x] 2.3 Upgrade Exa inline Decisions (`exa_search.rs`) to typed `DecisionQuestion` and calibrated `DecisionAnswer` with dilution warning, and bump `CACHE_SCHEMA_VERSION`.
  Verify: Exa search fixture tests cover `noul`, `choice`, `score`, `refusal`, unsettled flags, and dilution notes.
- [x] 2.4 Extract `crates/core/src/render.rs` shared by `lookup-cli` and `lookup-mcp`, and simplify CLI output wrappers and crawl dispatch.
  Verify: zero IntelliJ `DuplicatedCode` warnings across `lookup-core`, `lookup-mcp`, and `lookup-cli`.

## 3. CLI, MCP, docs, and verification

- [x] 3.1 Wire `LookupClient::decide`, `fetch --decide`, `search --decide`, and `lookup decide` in `lookup-core` and `lookup-cli`.
  Verify: CLI integration tests cover `lookup decide` (`--text`, `--file`, `--url`, stdin), `fetch --decide`, `search --decide`, `search --decision` typed specs, and `auth status` with `typesafe`.
- [x] 3.2 Add MCP `decide` tool (supporting `state` and `page_id`) and optional `decide` on MCP `fetch` and `search`.
  Verify: `lookup-mcp` integration tests verify tool schema, `page_id` decisions, `fetch`/`search` decisions, and Markdown + `structuredContent`.
- [x] 3.3 Update `docs/design/lookup.md`, `README.md`, and `tasks.yaml` (`LKP-017`), validate OpenSpec, and verify PR CI + Kody + IntelliJ diagnostics.
  Verify: `mise run specs`, `mise run specs:budget`, pull request CI green, zero unresolved Kody threads.
