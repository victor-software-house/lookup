# decisions Specification

## Purpose

Define calibrated System-1 decision evaluation (`noul`, `choice`, and `score`) across Exa inline Decisions, TypeSafe System One, and Perplexity Decisions, including short-versus-long context routing, automatic failover, and composition with `fetch`, `search`, and MCP session pages.

## Requirements

### Requirement: Typed decision questions and calibrated answers

`lookup-core` SHALL support `noul`, `choice`, and `score` decision questions across Exa inline Decisions, TypeSafe System One, and Perplexity Decisions, returning typed `DecisionAnswer` values with a calibrated `unsettled` flag.

#### Scenario: Calibrated unsettled band on noul, choice, and score

- **WHEN** a `noul` probability falls strictly between `decide.noul_low` (`0.15`) and `decide.noul_high` (`0.85`), or a `choice` or `score` confidence falls below `decide.min_confidence` (`0.75`), or a provider returns a refusal
- **THEN** the decoded `DecisionAnswer` marks `unsettled: true` (and `verdict: "unsettled"` for `noul`) while preserving the raw probability, score, confidence, and probability map.

#### Scenario: Typed Exa search decisions and dilution guard

- **WHEN** a caller runs `lookup search QUERY --decision ...` with `noul`, `choice`, or `score` specs
- **THEN** `lookup` sends the matching typed `DecisionQuestion` variants in Exa's `/search` `decisions` payload, returns calibrated `DecisionAnswer` objects, and emits a dilution warning when `limit` exceeds `decide.exa_dilution_limit` (`5`).

### Requirement: Short and long context System 1 routing

`LookupClient::decide`, `lookup decide`, `lookup search --decide`, `lookup fetch --decide`, and MCP `decide` SHALL route inputs based on state byte length and fall back cleanly across TypeSafe System One and Perplexity Decisions.

#### Scenario: Short state routes to TypeSafe Jev with Perplexity fallback

- **WHEN** `state.len() <= decide.long_context_bytes` (`98_304` bytes) and no `--provider` override is set
- **THEN** `lookup` evaluates all questions in one batched call on `typesafe` (`jev-latest`), falling back to `perplexity` (`pplx-decider-flash-latest`) if `TYPESAFE_API_KEY` is absent or the call fails.

#### Scenario: Long state routes to Perplexity long-context with TypeSafe danger-zone fallback

- **WHEN** `state.len() > decide.long_context_bytes` (`98_304` bytes) and no `--provider` override is set
- **THEN** `lookup` routes to `perplexity` (`pplx-decider-latest`, 256K), falling back to `typesafe` (`jev-latest` with `TypeSafe-Danger-Zone-Long-Context: true`) and attaching a `long_context_danger_zone` warning.

#### Scenario: Dense short input hitting TypeSafe token ceiling

- **WHEN** `typesafe` rejects a request under `98_304` bytes with HTTP 400 `max_tokens_exceeded`
- **THEN** `lookup` automatically routes to the long-context path without failing when a long-context provider or `allow_typesafe_long_context` is available.

### Requirement: Post-fetch, post-search, and MCP session page decisions

`lookup fetch --decide`, `lookup search --decide`, and MCP `decide` SHALL evaluate questions against fetched pages or search result snippets without re-sending credentials or exposing secrets.

#### Scenario: Fetch with --decide and MCP decide by page_id

- **WHEN** a caller passes `--decide` to `lookup fetch URL` or calls MCP `decide` with a retained `page_id`
- **THEN** `lookup` evaluates all questions against the full fetched document body in one batched call, attaches typed `DecisionAnswer` entries and any warnings, and redacts every API key from errors and cache keys.
