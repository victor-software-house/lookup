# Design: Typed Decisions and Standalone Decider Providers

## Architecture

### Shared API authentication crate (`crates/api-auth`)

All generated `progenitor` crates (`exa-api`, `firecrawl-api`, `perplexity-api`, `typesafe-api`) need a sensitive `ApiKey` header wrapper, a unit `InvalidApiKey` error, redacted `Debug`, and `ClientHooks<ApiKey>`.
`lookup-api-auth` centralizes the sensitive `HeaderValue` construction and exposes a declarative macro that generates each crate's `ApiKey`, `InvalidApiKey`, and `ClientHooks` implementation with zero duplicated code and zero public API breakage.

### Generated wire crates

- `crates/perplexity-api`: add `"/v1/decisions"` to `openapi/to-3.0.jq` and regenerate `perplexity-3.0.json` and `src/generated.rs`.
- `crates/typesafe-api`: vendor TypeSafe's OpenAPI 3.1 schema (`openapi/typesafe.json`), convert to OpenAPI 3.0.3 via `openapi/to-3.0.jq`, generate `src/generated.rs` through `crates/codegen`, and register it in `mise-tasks/generate.toml`, `.config/ver.yaml`, `.copier-answers.yml`, and workspace `Cargo.toml`.

### Shared Decisions domain (`crates/core/src/decisions/`)

One domain layer serves Exa inline Decisions, TypeSafe System One, and Perplexity Decisions:

- `DecisionQuestion`: tagged enum (`Noul`, `Choice`, `Score`) with a human-friendly shorthand and JSON parser (`parse_decision_specs`) that stays backward-compatible with plain `QUESTION` and `NAME=QUESTION` prompts while supporting `noul:PROMPT`, `[NAME=]choice:k1:d1,k2:d2|PROMPT`, `[NAME=]score:l0,l1,l2|PROMPT`, and JSON objects.
- `DecisionCalibration`: empirically calibrated defaults (`noul_low = 0.15`, `noul_high = 0.85`, `min_confidence = 0.75`), validated on config load (`0.0 <= noul_low < noul_high <= 1.0`, `0.0 <= min_confidence <= 1.0`).
- `DecisionAnswer`: tagged enum (`Noul`, `Choice`, `Score`, `Refusal`) carrying raw numeric probabilities/confidence alongside calibrated `verdict` and `unsettled: bool`.
- `DecideProvider`: `Typesafe` (`TYPESAFE_API_KEY`) and `Perplexity` (`PERPLEXITY_API_KEY`), implementing `ProviderSpec` for `walk_providers`.

### Short/long routing and dilution guards

- Inputs at or below `decide.long_context_bytes` (default `98_304` bytes / 96 KiB, safely below TypeSafe's default 32K per-question limit) route along `decide.short_order` (`[typesafe, perplexity]` using `jev-latest` and `pplx-decider-flash-latest`).
- Inputs above `98_304` bytes route along `decide.long_order` (`[perplexity, typesafe]` using `pplx-decider-latest` native 256K and `jev-latest` with `TypeSafe-Danger-Zone-Long-Context: true`).
- If `typesafe` answers HTTP 400 `max_tokens_exceeded` on a dense short input, routing falls over to `perplexity` (`pplx-decider-latest`) or retries `typesafe` once with `TypeSafe-Danger-Zone-Long-Context: true` when allowed.
- Dilution guards emit structured warnings when `TypeSafe-Danger-Zone-Long-Context: true` is used, or when Exa inline Decisions run over more hits than `decide.exa_dilution_limit` (default 5).
- All questions for one state always batch into a single provider call.

### Shared rendering and CLI/MCP surfaces

- `lookup_core::render` centralizes Markdown link escaping, synthesis grounding, typed decision rendering, and paragraph joining for both `lookup-cli` and `lookup-mcp`.
- `lookup-cli` adds `lookup decide` (`--text`, `--file`, `--url`, stdin, `-q/--question`, `--questions-file`, `--provider`, `--model`), `--decide` / `--decide-provider` on `fetch` and `search`, and `typesafe` in `lookup auth`.
- `lookup-mcp` adds the `decide` tool (accepting `state` or session `page_id`) and optional `decide` evaluation on `fetch` and `search`.
