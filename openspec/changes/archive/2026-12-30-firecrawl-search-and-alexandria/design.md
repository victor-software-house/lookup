# Design: Firecrawl v2 search, Alexandria discovery, and batch scrape

## Context

Firecrawl v2 exposes specialized search and batch endpoints inside the already-vendored [firecrawl.json][firecrawl-spec] specification:

1. `POST /search` supports `sources` (`web`, `news`, `images`, `papers`, `alexandria`), `categories` (`developer`, `gov`, `research`, `pdf`), `lane` (`instant` | `ultra`), `domainTools` (0 credits), `toolDetail`, `includeDomains`, `excludeDomains`, and `date`.
2. `POST /search/gov` provides filtered government and legal search (`jurisdiction`, `court`, `courtType`, `cites`, `domain`).
3. `GET /search/research/papers` queries the free Research Index (`authors`, `categories`, `from`, `to`, `sort`).
4. `POST /batch/scrape` + `GET /batch/scrape/{id}` scrapes multiple URLs in one async job, and `POST /extract` + `GET /extract/{id}` extracts structured JSON from URLs.

## Decisions

### 1. Declarative `allow_keyless` codegen opt-in

Extend [codegen/src/main.rs][codegen-main] and [codegen/templates/client_mod.rs.j2][client-template] with `#[serde(default)] allow_keyless: bool` on `ProviderSpec`. Only providers declaring `allow_keyless = true` (`firecrawl`) emit `Client::new_keyless_with_client`, preserving compile-time required keys on Exa, Perplexity, Parallel, and Typesafe.

### 2. Strict keyless fallback boundary

When `FIRECRAWL_API_KEY` is configured (env or `SecretBroker`), `lookup` always sends `Authorization: Bearer <key>` and never downgrades to keyless on failure. Keyless mode runs only when `FIRECRAWL_API_KEY` is absent, `[firecrawl].keyless_fallback` is `true`, and either `firecrawl` is explicitly selected or reached in a provider walk, recording an explicit diagnostic note on the result.

### 3. Unified `SearchProvider::Firecrawl` with vertical routing

Add `SearchProvider::Firecrawl` (`firecrawl`) to [crates/core/src/providers.rs][providers-rs] while keeping default `[search].order` at `["exa", "perplexity", "duckduckgo"]` so existing paid routing does not shift unexpectedly. Add a `FirecrawlSearchOptions` sub-struct on `SearchQuery` (`sources`, `categories`, `lane`, `domain_tools`, `gov_jurisdiction`, `gov_court`, `paper_authors`, `paper_categories`) and `tools: Vec<AlexandriaToolContract>` on `SearchResult`:

- When `gov_jurisdiction` or `gov_court` is set, route to typed `POST /search/gov`.
- When `paper_authors` or `paper_categories` is set (and no non-paper source is requested), route to typed `GET /search/research/papers`.
- Otherwise route to typed `POST /search`, mapping `--since` to `date.from`, domain filters to `includeDomains` / `excludeDomains`, and decoding `data.web`, `data.news`, `data.images`, `data.papers`, and `data.tools` (Alexandria tool contracts).
- Non-Firecrawl search providers explicitly reject Firecrawl-only flags with `SearchError::ProviderUnsupportedFlag`.

### 4. Bounded async polling for `/batch/scrape` and `/extract`

Implement [crates/core/src/paid_fetch/firecrawl_batch.rs][firecrawl-batch] with bounded polling driven by `[firecrawl].batch_poll_interval` (default `1s`) and `[firecrawl].batch_timeout` (default `45s`), enforcing `reqwest::redirect::Policy::none()` and redacting API keys from every error string. Expose `LookupClient::firecrawl_batch_scrape` and `LookupClient::firecrawl_extract` so SDK callers and multi-URL fallback paths share one typed implementation.

### 5. Bundle parity and privacy hygiene

Update `lookup search` CLI args, `SearchOutput`, `SkillDoc`, MCP `search` tool schema and renderer, [docs/design/lookup.md][design-doc], rustdoc, and `.changeset/firecrawl-search-alexandria.md` together. Every integration test uses synthetic `.test` `wiremock` servers with zero real captures or third-party domains.

[firecrawl-spec]: ../../../../crates/firecrawl-api/openapi/firecrawl.json
[codegen-main]: ../../../../codegen/src/main.rs
[client-template]: ../../../../codegen/templates/client_mod.rs.j2
[providers-rs]: ../../../../crates/core/src/providers.rs
[firecrawl-batch]: ../../../../crates/core/src/paid_fetch/firecrawl_batch.rs
[design-doc]: ../../../../docs/design/lookup.md
