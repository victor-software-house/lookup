# Tasks: Provider Parity and Async Research Workflows

- [x] **T1: Regenerate OpenAPI clients for Exa, Perplexity, and Parallel.**
  Add `/agent/runs` (Exa), `/v1/async/sonar` (Perplexity), and
  `/v1/decisions`, `/v1/tasks/runs`, `/v1/responses` (Parallel) to
  [`.config/openapi-providers.toml`][providers-toml] and run `mise run generate`.
  Verify: `mise run generate:check` passes on Linux with zero drift.
  *Evidence (2026-12-28 UTC):* Updated [`.config/openapi-providers.toml`][providers-toml] and regenerated `exa-api`, `perplexity-api`, and `parallel-api` clients on Linux (x86_64); `mise run generate:check` passed (5 providers, 21 files, 0 written).

- [x] **T2: Expand Exa, Perplexity, and Parallel search/fetch parity.**
  Wire expanded `ExaSearchMode`, `ExaCategory`, `--until`, validated custom
  `output_schema`, Perplexity `--recency`/`--lang`/`--country`/context
  `criteria` + `max_age_seconds`, and Parallel multi-query `search_queries`.
  Verify: `#[rstest]` + `wiremock` integration tests cover happy paths and
  provider flag rejections.
  *Evidence (2026-12-28 UTC):* Implemented expanded search/fetch parity across `exa_search.rs`, `perplexity_search.rs`, `parallel_search.rs`, and `perplexity_context.rs`; all synthetic `.test` `wiremock` tests in [`provider_parity.rs`][core-tests] passed on Linux (x86_64).

- [x] **T3: Add `DecideProvider::Parallel` (`POST /v1/decisions`).**
  Add `DecideProvider::Parallel`, `DecideEndpoints::parallel`,
  `DecideConfig::parallel_model`, and calibrated Parallel adapter in
  [`decisions/parallel.rs`][decide-parallel].
  Verify: `wiremock` tests cover `noul`, `choice`, `score`, citations, and
  explicit `--provider parallel` routing.
  *Evidence (2026-12-28 UTC):* Added `DecideProvider::Parallel` and calibrated adapter in [`decisions/parallel.rs`][decide-parallel]; `wiremock` tests in [`provider_parity.rs`][core-tests] and [`mcp/tests/it/provider_parity.rs`][mcp-tests] passed on Linux (x86_64).

- [x] **T4: Implement bounded async research SDK helpers on `LookupClient`.**
  Add `exa_agent_run`, `perplexity_async_sonar`, `parallel_task_run`, and
  `parallel_response` in [`research.rs`][research-mod] and
  [`client/research.rs`][client-research].
  Verify: `wiremock` tests cover multi-poll completion, terminal failure, and
  timeout bounds.
  *Evidence (2026-12-28 UTC):* Added bounded async runners in [`research.rs`][research-mod] and [`client/research.rs`][client-research]; `wiremock` multi-poll, failure, and timeout tests in [`provider_parity.rs`][core-tests] passed on Linux (x86_64).

- [x] **T5: Update CLI, MCP, `SkillDoc`, design doc, and changeset.**
  Wire new flags in [`cli.rs`][cli] and [`lookup-mcp`][mcp-lib], update
  [`SkillDoc`][skill] and [`docs/design/lookup.md`][design-doc], add
  [`.changeset/provider-parity-research.md`][changeset], and review all updated
  snapshots.
  Verify: `mise run -c verify` and `openspec validate --all --strict` pass on
  Linux.
  *Evidence (2026-12-28 UTC):* Updated CLI, MCP, [`SkillDoc`][skill], [`docs/design/lookup.md`][design-doc], and [`.changeset/provider-parity-research.md`][changeset]; reviewed all 9 updated snapshots; `mise run -c verify` and `openspec validate --all --strict` passed on Linux (x86_64).

[providers-toml]: ../../../.config/openapi-providers.toml
[decide-parallel]: ../../../crates/core/src/providers/decisions/parallel.rs
[research-mod]: ../../../crates/core/src/providers/research.rs
[client-research]: ../../../crates/core/src/client/research.rs
[core-tests]: ../../../crates/core/tests/it/provider_parity.rs
[mcp-tests]: ../../../crates/mcp/tests/it/provider_parity.rs
[cli]: ../../../crates/lookup/src/cli.rs
[mcp-lib]: ../../../crates/mcp/src/lib.rs
[skill]: ../../../crates/lookup/src/cli/skill.rs
[design-doc]: ../../../docs/design/lookup.md
[changeset]: ../../../.changeset/provider-parity-research.md
