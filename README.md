# lookup

A Rust CLI and workspace of crates that search, fetch, scrape, and synthesize web content.
It tries free sources before paid providers and builds on [`unixd`](https://github.com/victor-software-house/unixd) for per-user socket-activated daemon coalescing and bounded on-disk caching.

## Workspace layout

- `crates/core`: `lookup-core` pure Rust SDK (`LookupClient`, fetch, search, answer, decide, map, crawl, cache, daemon)
- `crates/mcp`: `lookup-mcp` `rmcp` MCP server over `lookup-core`
- `crates/cli`: `lookup-cli` (`lookup` binary)
- `crates/api-auth`: `lookup-api-auth` shared sensitive header auth helper
- `crates/exa-api`: `lookup-exa-api` generated typed client for the Exa API (`jiff` timestamps, `reqwest`)
- `crates/firecrawl-api`: `lookup-firecrawl-api` generated typed client for the Firecrawl v2 API
- `crates/perplexity-api`: `lookup-perplexity-api` generated typed client for the Perplexity API
- `crates/typesafe-api`: `lookup-typesafe-api` generated typed client for the TypeSafe System One API
- `crates/codegen`: OpenAPI conversion and `progenitor` code generator (`mise run generate`)

## License

MIT.
