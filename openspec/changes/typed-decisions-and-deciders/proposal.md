# Proposal: Typed Decisions and Standalone Decider Providers

## Motivation

`lookup search` currently accepts only untyped yes/no Exa Decisions strings and formats every answer as opaque text.
There is no shared domain model for `noul`, `choice`, and `score` questions, no calibrated unsettled band, no dilution warning, and no standalone System 1 decider for evaluating fetched pages or non-Exa search snippets.
Tracked as `LKP-017` in `tasks.yaml`.

## Changes

- Add `crates/api-auth` (`lookup-api-auth`) to eliminate repeated sensitive header and `ClientHooks` code across generated API crates while preserving each crate's public API.
- Add generated `crates/typesafe-api` (`lookup-typesafe-api`) for TypeSafe System One (`POST /v1/systemone`, `GET /v1/models`) and enable `POST /v1/decisions` in `crates/perplexity-api` (`lookup-perplexity-api`).
- Add a shared `lookup_core::decisions` module providing typed `DecisionQuestion` (`noul`, `choice`, `score`), calibrated `DecisionAnswer` with `unsettled` detection, dilution warnings, short/long context routing (`typesafe` `jev-latest` for inputs up to 96 KiB; `perplexity` `pplx-decider-latest` above 96 KiB with fallback), `unixd-cache` support, and `[decide]` configuration.
- Add `ProviderKey::Typesafe` (`TYPESAFE_API_KEY`) to `SecretBroker` and `lookup auth`.
- Upgrade Exa inline Decisions (`--decision`) to full typed questions and calibrated answers, and add standalone `lookup decide`, `lookup search --decide`, `lookup fetch --decide`, and MCP `decide` / `fetch.decide` / `search.decide`.
- Extract shared Markdown renderers into `lookup_core::render` and remove duplicate CLI/MCP presentation and core utility code flagged by static inspection.

## Capabilities

### New Capabilities

- `decisions`: Typed `noul`, `choice`, and `score` decision questions, calibrated unsettled verdicts, dilution guards, and short/long System 1 decider routing across TypeSafe (`jev-latest`), Perplexity (`pplx-decider-flash-latest`, `pplx-decider-latest`), and Exa inline Decisions.

### Modified Capabilities

None.

## Impact

- New workspace crates: `crates/api-auth` (`lookup-api-auth`), `crates/typesafe-api` (`lookup-typesafe-api`).
- Updated workspace crates: `crates/exa-api`, `crates/firecrawl-api`, `crates/perplexity-api`, `crates/core`, `crates/mcp`, `crates/cli`.
- Cache schema version increments so typed `DecisionAnswer` entries do not collide with prior stringified search cache entries.
- CLI and MCP JSON outputs emit structured `DecisionAnswer` objects under `decisions` (and `answers` on `lookup decide`).
