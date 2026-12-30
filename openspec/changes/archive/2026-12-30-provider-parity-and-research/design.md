# Design: Provider Parity and Async Research Workflows

## OpenAPI Codegen Surface

Extend [`.config/openapi-providers.toml`][providers-toml] `required_paths` so
generated clients remain the single source of truth for wire schemas:

- `exa`: add `/agent/runs` and `/agent/runs/{id}`.
- `perplexity`: add `/v1/async/sonar` and `/v1/async/sonar/{api_request}`.
- `parallel`: add `/v1/decisions`, `/v1/tasks/runs`, `/v1/tasks/runs/{run_id}`,
  `/v1/tasks/runs/{run_id}/result`, and `/v1/responses`.

## Search and Synthesize Parity

### Exa Modes, Category, Date Ceiling, and `outputSchema` Guard

- Expand `ExaSearchMode` in [`config.rs`][config] to `Instant`, `Fast`, `Lite`
  (default), `Auto`, `DeepLite`, `Deep`, and `DeepReasoning`, with kebab-case
  CLI/TOML spellings (`deep-lite`, `deep-reasoning`).
- Treat `DeepLite`, `Deep`, and `DeepReasoning` as deep-search variants that
  support `additionalQueries` and synthesis (`outputSchema`).
- Add `ExaCategory` (`company`, `publication`, `news`, `personal-site`,
  `financial-report`, `people`) mapped to `SearchRequestCategory0`.
- Wire `--until YYYY-MM-DD` to Exa `end_published_date` (`{date}T23:59:59Z`)
  and reject `--since > --until` up front.
- Add optional custom JSON `output_schema` on search and synthesize. Before
  issuing any Exa request, validate the schema tree client-side in a dedicated
  helper:
  - root must be a JSON object with `"type": "object"`,
  - at most 8 total property definitions across the schema tree,
  - maximum nesting depth of 5,
  - only allowed JSON Schema keys (`type`, `properties`, `required`,
    `additionalProperties`, `items`, `description`, `enum`); explicitly reject
    `format`.
- Reject Exa-only flags (`--category`, `--output-schema`, `--type`,
  `--decision`) on non-Exa providers with structured `SearchError` errors.

### Perplexity `/search` and `/v1/context` Parity

- Wire `--until YYYY-MM-DD` (`search_before_date_filter` as `M/D/YYYY`),
  `--recency <hour|day|week|month|year>` (`search_recency_filter`),
  `--lang <ISO-639-1>` (repeatable `search_language_filter`), and
  `--country <ISO-3166-1>` (`country`) on Perplexity `/search`.
- Reject Perplexity-only search flags (`--recency`, `--lang`, `--country`) on
  non-Perplexity providers.
- Wire optional `criteria` (`--context-criteria` / `FetchCallOptions`) and
  `[perplexity].max_age_seconds` into Perplexity `POST /v1/context`.

### Parallel Multi-Query Search

- Accept `--additional-query` (up to 10 entries) on `SearchProvider::Parallel`,
  forwarding `[query, ...additional_queries]` in `V1SearchRequest.search_queries`
  while keeping `objective = Some(query)`.

## `DecideProvider::Parallel` (`POST /v1/decisions`)

- Add `DecideProvider::Parallel` (`parallel`, `PARALLEL_API_KEY`) alongside
  `typesafe` and `perplexity`.
- Add `DecideEndpoints::parallel` (defaulting to
  `lookup_parallel_api::BASE_URL`) and `DecideConfig::parallel_model`.
- Keep existing default `short_order` (`[typesafe, perplexity]`) and
  `long_order` (`[perplexity, typesafe]`) unchanged so callers without
  `PARALLEL_API_KEY` see zero surprise failover, while allowing explicit
  `--provider parallel` or `[decide].short_order` / `long_order` inclusion.
- Implement Parallel decision request encoding and calibrated response decoding
  in [`crates/core/src/providers/decisions/parallel.rs`][decide-parallel] so
  `decisions/providers.rs` stays well below 800 lines.
- Include citations in `DecideResult.notes` when Parallel returns grounding
  citations so callers can audit supporting sources without breaking existing
  JSON shapes.

## Bounded Async Research SDK Workflows

Add [`crates/core/src/providers/research.rs`][research-mod] and
[`crates/core/src/client/research.rs`][client-research] (keeping `client.rs`
under 800 lines) with typed bounded pollers and strict secret redaction:

- `LookupClient::exa_agent_run`: creates an Exa agent run via
  `POST /agent/runs` and polls `GET /agent/runs/{id}` until terminal status or
  deadline.
- `LookupClient::perplexity_async_sonar`: submits `POST /v1/async/sonar` and
  polls `GET /v1/async/sonar/{api_request}` until completion or deadline.
- `LookupClient::parallel_task_run`: creates `POST /v1/tasks/runs`, polls
  `GET /v1/tasks/runs/{run_id}`, and fetches
  `GET /v1/tasks/runs/{run_id}/result` on completion.
- `LookupClient::parallel_response`: executes synchronous
  `POST /v1/responses` with structured output/citations decoding.

All polling loops enforce explicit `poll_interval` and `timeout` caps, redact
API keys from errors, and keep zero file sizes past the 800-line structure cap.

[providers-toml]: ../../../../.config/openapi-providers.toml
[config]: ../../../../crates/core/src/config.rs
[decide-parallel]: ../../../../crates/core/src/providers/decisions/parallel.rs
[research-mod]: ../../../../crates/core/src/providers/research.rs
[client-research]: ../../../../crates/core/src/client/research.rs
