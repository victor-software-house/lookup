# lookup

A Rust CLI and workspace of crates that search, fetch, scrape, and synthesize web content.
It tries free sources before paid providers and builds on [`unixd`](https://github.com/victor-software-house/unixd) for per-user socket-activated daemon coalescing and bounded on-disk caching.

## Install

```sh
mise use packslip:victor-software-house/lookup
cargo binstall lookup
cargo install lookup
```

While `lookup` is on the `0.0.1-rc.*` prerelease train, pass `--version` explicitly to Cargo (`cargo install lookup --version 0.0.1-rc.7` or `cargo binstall lookup --version 0.0.1-rc.7`).

To use `lookup` as a Rust library without CLI or MCP dependencies:

```sh
cargo add lookup --no-default-features
cargo add lookup --no-default-features --features mcp
cargo add lookup --no-default-features --features providers
```

## Workspace layout

- `crates/lookup`: `lookup` (`lookup` binary by default via `cli` feature, plus feature-gated Rust facade over `lookup-core`, `lookup-mcp`, and the provider API clients)
- `crates/core`: `lookup-core` pure Rust SDK (`LookupClient`, fetch, search, answer, decide, map, crawl, cache, daemon)
- `crates/mcp`: `lookup-mcp` `rmcp` MCP server over `lookup-core`
- `crates/api-auth`: `lookup-api-auth` shared sensitive header auth helper and `progeny` runtime support
- `crates/exa-api`: `lookup-exa-api` generated typed client for the Exa API (`jiff` timestamps, `reqwest`)
- `crates/firecrawl-api`: `lookup-firecrawl-api` generated typed client for the Firecrawl v2 API
- `crates/parallel-api`: `lookup-parallel-api` generated typed client for the Parallel Search and Extract API
- `crates/perplexity-api`: `lookup-perplexity-api` generated typed client for the Perplexity API
- `crates/typesafe-api`: `lookup-typesafe-api` generated typed client for the TypeSafe System One API
- `codegen/`: standalone excluded `progeny` + `askama` OpenAPI code generator (`mise run generate`)

## License

MIT.
