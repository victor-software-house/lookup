# Provider Parity and Async Research Workflows

## Motivation

The vendored OpenAPI specifications for [Exa][exa-spec],
[Perplexity][perplexity-spec], and [Parallel][parallel-spec] already expose
high-value capabilities that `lookup` has not wired yet:

- Exa supports `instant`, `fast`, `deep-lite`, and `deep-reasoning` search
  modes, structured `category` filtering, upper publication bounds
  (`endPublishedDate`), custom JSON `outputSchema` synthesis, and async
  `/agent/runs` research.
- Perplexity `/search` supports upper publication date bounds, recency windows,
  language filters, and country targeting; `/v1/context` supports `criteria`
  and `max_age_seconds`; and `/v1/async/sonar` provides bounded async research.
- Parallel exposes a third System-1 decider at `POST /v1/decisions`
  (`GroundedDecisionRequest`) with citations, accepts multi-query arrays in
  `POST /v1/search`, and offers async `/v1/tasks/runs` plus `/v1/responses`.

Wiring these typed capabilities gives operators full bang-for-buck from
existing paid API keys while preserving `lookup`'s free-first, stateless, and
bounded design.

## Changes

- Regenerate [`lookup-exa-api`][exa-api],
  [`lookup-perplexity-api`][perplexity-api], and
  [`lookup-parallel-api`][parallel-api] with `required_paths` covering Exa
  `/agent/runs`, Perplexity `/v1/async/sonar`, and Parallel `/v1/decisions`,
  `/v1/tasks/runs`, `/v1/tasks/runs/{run_id}`, `/v1/tasks/runs/{run_id}/result`,
  and `/v1/responses`.
- Expand `ExaSearchMode` (`instant`, `fast`, `lite`, `auto`, `deep-lite`,
  `deep`, `deep-reasoning`), add `ExaCategory`, `--until YYYY-MM-DD`, and
  validated custom JSON `output_schema` (enforcing the conservative 8-property
  / depth-5 / allowed-keys client guard) on search and synthesize.
- Wire Perplexity `/search` filters (`--until`, `--recency`, `--lang`,
  `--country`) and `/v1/context` options (`criteria`,
  `[perplexity].max_age_seconds`).
- Add `DecideProvider::Parallel` (`parallel`) backed by `POST /v1/decisions`
  (decoding `noul`, `choice`, `score`, `refusal`, citations, and usage) and
  wire `--additional-query` as multi-query `search_queries` on Parallel
  `/v1/search`.
- Expose bounded SDK research helpers on [`LookupClient`][client] for Exa
  `/agent/runs`, Perplexity `/v1/async/sonar`, Parallel `/v1/tasks/runs`, and
  Parallel `/v1/responses`.

## Capabilities

### New Capabilities

- `provider-parity`: Full Exa, Perplexity, and Parallel search/fetch/decide
  parameter parity, `DecideProvider::Parallel`, Exa `outputSchema` client
  validation, and bounded async research SDK workflows.

### Modified Capabilities

- None; existing search, fetch, synthesize, and decide contracts stay backward
  compatible.

## Impact

- Updates [`.config/openapi-providers.toml`][providers-toml] and generated API
  crates (`exa-api`, `perplexity-api`, `parallel-api`).
- Updates [`lookup-core`][core-lib], [`lookup` CLI][cli],
  [`lookup-mcp`][mcp-lib], [`SkillDoc`][skill], and
  [`docs/design/lookup.md`][design-doc].
- Adds synthetic `.test` integration tests and a changeset fragment.

[exa-spec]: ../../../../crates/exa-api/openapi/exa.yaml
[perplexity-spec]: ../../../../crates/perplexity-api/openapi/perplexity.json
[parallel-spec]: ../../../../crates/parallel-api/openapi/parallel.json
[exa-api]: ../../../../crates/exa-api/Cargo.toml
[perplexity-api]: ../../../../crates/perplexity-api/Cargo.toml
[parallel-api]: ../../../../crates/parallel-api/Cargo.toml
[client]: ../../../../crates/core/src/client.rs
[providers-toml]: ../../../../.config/openapi-providers.toml
[core-lib]: ../../../../crates/core/src/lib.rs
[cli]: ../../../../crates/lookup/src/cli.rs
[mcp-lib]: ../../../../crates/mcp/src/lib.rs
[skill]: ../../../../crates/lookup/src/cli/skill.rs
[design-doc]: ../../../../docs/design/lookup.md
