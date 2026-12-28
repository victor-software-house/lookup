# Provider Parity Specification

## Purpose

Defines Exa, Perplexity, and Parallel search, fetch, decide, and async research
parity requirements across `lookup-core`, `lookup`, and `lookup-mcp`.

## ADDED Requirements

### Requirement: Exa search mode and filter parity

`lookup search` and `lookup synthesize` SHALL support Exa modes `instant`,
`fast`, `lite`, `auto`, `deep-lite`, `deep`, and `deep-reasoning`, optional
Exa `category`, and inclusive upper date bound `--until YYYY-MM-DD`.

#### Scenario: Exa deep-reasoning with category and until date

- **WHEN** a caller runs `lookup search` with `--provider exa`,
  `--type deep-reasoning`, `--category publication`, and `--until 2026-06-30`
- **THEN** `lookup` sends `type = "deep-reasoning"`, `category = "publication"`,
  and `endPublishedDate = "2026-06-30T23:59:59Z"` to Exa `/search`

#### Scenario: Invalid date range rejected

- **WHEN** a caller passes `--since 2026-07-01` and `--until 2026-06-30`
- **THEN** `lookup` fails with an unsupported-flag error before issuing any
  upstream HTTP request

### Requirement: Exa outputSchema client safety guard

Before sending a custom JSON `outputSchema` to Exa, `lookup` MUST validate that
it is a JSON object schema with at most 8 total property definitions, nesting
depth at most 5, and no unsupported keys such as `format`.

#### Scenario: Valid custom output schema forwarded

- **WHEN** a caller supplies a valid 3-property object JSON schema to
  `lookup synthesize` or `lookup search --provider exa --type deep`
- **THEN** `lookup` forwards `outputSchema` to Exa `/search` and decodes the
  returned structured synthesis output

#### Scenario: Oversized or unsupported schema rejected locally

- **WHEN** a caller supplies a schema containing 9 properties, nesting depth 6,
  or a `"format"` key
- **THEN** `lookup` rejects the request locally without sending an HTTP call to
  Exa

### Requirement: Perplexity search and context parity

`lookup search` SHALL forward `--until`, `--recency`, `--lang`, and `--country`
to Perplexity `/search`, and `lookup fetch` SHALL forward optional context
`criteria` and `[perplexity].max_age_seconds` to Perplexity `/v1/context`.

#### Scenario: Perplexity search filters applied

- **WHEN** a caller runs `lookup search` with `--provider perplexity`,
  `--until 2026-06-30`, `--recency week`, `--lang en`, and `--country US`
- **THEN** `lookup` sends `search_before_date_filter = "6/30/2026"`,
  `search_recency_filter = "week"`, `search_language_filter = ["en"]`, and
  `country = "US"`

#### Scenario: Perplexity-only search filter rejected on Exa

- **WHEN** a caller runs `lookup search` with `--provider exa` and
  `--recency day`
- **THEN** `lookup` rejects `--recency` as unsupported for `exa`

### Requirement: Parallel multi-query search and decider provider

`lookup search --provider parallel` SHALL accept `--additional-query` entries
in `search_queries`, and `lookup decide` SHALL support `DecideProvider::Parallel`
(`--provider parallel`) backed by Parallel `POST /v1/decisions`.

#### Scenario: Parallel multi-query search

- **WHEN** a caller runs `lookup search "rust async"` with
  `--provider parallel` and `--additional-query "tokio runtime"`
- **THEN** `lookup` sends `search_queries = ["rust async", "tokio runtime"]`
  to Parallel `/v1/search`

#### Scenario: Parallel decision evaluation

- **WHEN** a caller runs `lookup decide` with `--provider parallel` and
  `PARALLEL_API_KEY` set
- **THEN** `lookup` posts the batched questions to Parallel `/v1/decisions`,
  applies standard `DecisionCalibration`, and returns `provider = "parallel"`

### Requirement: Bounded async research SDK helpers

`LookupClient` SHALL provide bounded async helpers for Exa `/agent/runs`,
Perplexity `/v1/async/sonar`, Parallel `/v1/tasks/runs`, and Parallel
`/v1/responses`, respecting explicit poll intervals, deadlines, and secret
redaction.

#### Scenario: Async task polls to completion

- **WHEN** a caller invokes `exa_agent_run`, `perplexity_async_sonar`, or
  `parallel_task_run` against a mock server transitioning from queued/running
  to completed
- **THEN** the helper polls until completion and returns the decoded output

#### Scenario: Async task exceeds deadline

- **WHEN** an upstream async job stays pending past the configured timeout
- **THEN** the helper stops polling and returns a structured timeout error
