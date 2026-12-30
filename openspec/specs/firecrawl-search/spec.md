# firecrawl-search Specification

## Purpose

Define Firecrawl v2 search (`SearchProvider::Firecrawl`), Alexandria 0-credit tool discovery, vertical gov and paper search, strict keyless-only-without-key fallback, and bounded `/batch/scrape` and `/extract` polling.

## Requirements

### Requirement: Typed Firecrawl search and batch codegen

`lookup-firecrawl-api` SHALL expose typed operations generated from `crates/firecrawl-api/openapi/firecrawl.json` for `/search`, `/search/gov`, `/search/research/papers`, `/batch/scrape`, `/batch/scrape/{id}`, `/extract`, and `/extract/{id}`, plus `Client::new_keyless_with_client`.

#### Scenario: Codegen check passes with extended Firecrawl paths

- **WHEN** `mise run generate:check` runs against `.config/openapi-providers.toml`
- **THEN** all five provider crates match their generated modules with zero drift and only `lookup-firecrawl-api` exposes `Client::new_keyless_with_client`

### Requirement: Firecrawl search provider and Alexandria discovery

`lookup search` and `LookupClient::search` SHALL support `SearchProvider::Firecrawl` (`--provider firecrawl`), forwarding `sources`, `categories`, `lane`, `domainTools`, `includeDomains`, `excludeDomains`, and `date.from`, and decoding web, news, paper hits, and 0-credit Alexandria tool contracts into `SearchResult`.

#### Scenario: Alexandria discovery returns tool contracts alongside web hits

- **WHEN** a caller runs `lookup search --provider firecrawl --source web --source alexandria --domain-tools "example query"`
- **THEN** the request posts `sources` including `web` and `alexandria` with `domainTools: true` and returns both `results` and structured `tools` contracts

#### Scenario: Vertical gov and paper filters route to dedicated endpoints

- **WHEN** a caller supplies `--gov-jurisdiction` or `--gov-court` with `--provider firecrawl`
- **THEN** `lookup` calls `POST /search/gov` with those filters
- **WHEN** a caller supplies `--paper-author` or `--paper-category` with `--provider firecrawl`, no `--source` other than `papers`, and no `--domain-tools`
- **THEN** `lookup` calls `GET /search/research/papers` with those query parameters

### Requirement: Strict keyless fallback only when no key is configured

Firecrawl calls SHALL authenticate with `Authorization: Bearer <key>` whenever `FIRECRAWL_API_KEY` is configured and SHALL NOT downgrade to keyless on errors. Keyless fallback SHALL run only when no `FIRECRAWL_API_KEY` is configured and `[firecrawl].keyless_fallback` is `true`, recording a diagnostic note.

#### Scenario: Keyless fallback runs only when key is absent

- **WHEN** `FIRECRAWL_API_KEY` is unset and `[firecrawl].keyless_fallback` is `true`
- **THEN** an explicit `--provider firecrawl` search or scrape sends no `Authorization` header and appends a keyless-fallback note
- **WHEN** `FIRECRAWL_API_KEY` is set and the upstream returns HTTP 401 or 429
- **THEN** `lookup` returns the error without issuing an unauthenticated keyless retry

### Requirement: Bounded Firecrawl batch scrape and extract

`LookupClient` SHALL expose typed `firecrawl_batch_scrape` and `firecrawl_extract` methods backed by `POST /batch/scrape`, `GET /batch/scrape/{id}`, `POST /extract`, and `GET /extract/{id}` with bounded polling governed by `[firecrawl].batch_poll_interval` and `[firecrawl].batch_timeout`.

#### Scenario: Batch scrape polls until completed and preserves URL mapping

- **WHEN** `firecrawl_batch_scrape` submits multiple URLs and the job transitions from `scraping` to `completed`
- **THEN** `lookup` returns each scraped page's Markdown content without leaking credentials and aborts cleanly if `batch_timeout` expires
