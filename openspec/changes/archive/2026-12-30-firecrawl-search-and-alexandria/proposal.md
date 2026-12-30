# Proposal: Firecrawl v2 search, Alexandria discovery, and batch scrape

## Motivation

`lookup` currently wires only Firecrawl's `/scrape`, `/map`, and `/search/developer` endpoints, leaving Firecrawl's full web search, 0-credit Alexandria tool catalogue discovery, vertical government and research-paper indexes, async `/batch/scrape`, and structured `/extract` endpoints unused. Operators with a `FIRECRAWL_API_KEY` cannot use Firecrawl as a `lookup search` provider, cannot discover Alexandria tool contracts alongside web hits, and cannot fall back to Firecrawl batch scraping when multi-URL free fetches fail.

## Changes

- Extend `firecrawl` in [.config/openapi-providers.toml][openapi-providers] with `allow_keyless = true` and `required_paths` covering `/search`, `/search/gov`, `/search/research/papers`, `/batch/scrape`, `/batch/scrape/{id}`, `/extract`, and `/extract/{id}`, and regenerate [lookup-firecrawl-api][firecrawl-api].
- Add `[firecrawl]` configuration in [crates/core/src/config/firecrawl.rs][config-firecrawl] (`lane`, `keyless_fallback`, `batch_poll_interval`, `batch_timeout`) and defaults in [defaults.toml][defaults-toml].
- Add `SearchProvider::Firecrawl`, Alexandria 0-credit tool contract discovery (`sources: ["alexandria"]` and `domainTools`), vertical `/search/gov` and `/search/research/papers` routing, and strict keyless fallback (used only when `FIRECRAWL_API_KEY` is absent and `firecrawl.keyless_fallback` is enabled) in [crates/core/src/providers/firecrawl_search.rs][firecrawl-search].
- Add Firecrawl `/batch/scrape` and `/extract` polling adapters in [crates/core/src/paid_fetch/firecrawl_batch.rs][firecrawl-batch] and expose batch-scrape and extract helpers on [LookupClient][client-rs].
- Surface Firecrawl search flags and Alexandria tool contracts across [CLI][cli-rs], [MCP][mcp-lib], [SkillDoc][cli-skill], [docs/design/lookup.md][design-doc], rustdoc, and `.changeset/firecrawl-search-alexandria.md`.

## Capabilities

### New Capabilities

- `firecrawl-search`: Typed Firecrawl v2 web search, 0-credit Alexandria tool discovery, vertical gov and research-paper search, async `/batch/scrape` and `/extract`, and strict no-key-only keyless fallback.

### Modified Capabilities

- None (existing search and fetch provider orders remain unchanged unless configured or explicitly selected).

## Impact

- Generated client: `crates/firecrawl-api/` gains seven typed endpoints and `Client::new_keyless_with_client`.
- Core SDK: `lookup-core` adds `[firecrawl]`, `SearchProvider::Firecrawl`, `AlexandriaToolContract`, vertical query options, and batch scrape / extract APIs.
- CLI & MCP: `lookup search` and MCP `search` accept Firecrawl sources, categories, lane, `--domain-tools`, and gov/paper vertical filters and render returned Alexandria tool contracts.

[openapi-providers]: ../../../../.config/openapi-providers.toml
[firecrawl-api]: ../../../../crates/firecrawl-api/src/lib.rs
[config-firecrawl]: ../../../../crates/core/src/config/firecrawl.rs
[defaults-toml]: ../../../../crates/core/src/assets/defaults.toml
[firecrawl-search]: ../../../../crates/core/src/providers/firecrawl_search.rs
[firecrawl-batch]: ../../../../crates/core/src/paid_fetch/firecrawl_batch.rs
[client-rs]: ../../../../crates/core/src/client.rs
[cli-rs]: ../../../../crates/lookup/src/cli.rs
[mcp-lib]: ../../../../crates/mcp/src/lib.rs
[cli-skill]: ../../../../crates/lookup/src/cli/skill.rs
[design-doc]: ../../../../docs/design/lookup.md
