# lookup

Search, fetch, scrape, and synthesize web content, free sources first.

## Install the CLI

Install a prebuilt binary with `mise` (packslip) or `cargo-binstall`, or compile from crates.io with Cargo:

```sh
mise use packslip:victor-software-house/lookup
cargo binstall lookup
cargo install lookup
```

While `lookup` is on the `0.0.1-rc.*` prerelease train, pass `--version` explicitly to Cargo (`cargo install lookup --version 0.0.1-rc.7` or `cargo binstall lookup --version 0.0.1-rc.7`).

## Use as a Rust library

Disable default features to pull only `lookup-core` without CLI or MCP dependencies, then enable optional modules as needed:

```sh
cargo add lookup --no-default-features
cargo add lookup --no-default-features --features mcp
cargo add lookup --no-default-features --features providers
```

Downstream Rust libraries and foreign-function bindings can also depend on `lookup-core` directly.

## License

MIT.
