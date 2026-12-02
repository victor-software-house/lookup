# lookup

A Rust CLI and workspace of crates that search, fetch, scrape, and synthesize web content.
It tries free sources before paid providers and builds on [`unixd`](https://github.com/victor-software-house/unixd) for per-user socket-activated daemon coalescing and bounded on-disk caching.

## Workspace layout

- `crates/lookup-cli`: the `lookup` binary
- `crates/exa-api`: generated typed client for the Exa API (`jiff` timestamps, `reqwest`)
- `crates/codegen`: OpenAPI conversion and `progenitor` code generator (`mise run generate`)

## License

MIT.
