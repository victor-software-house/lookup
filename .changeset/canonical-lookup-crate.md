---
lookup: patch!
---

Promote `crates/cli` (`lookup-cli`) to the canonical `lookup` crate (`crates/lookup`) with `default = ["cli"]`, opt-in `mcp` and `providers` facade features, and `[package.metadata.binstall]` prebuilt archive metadata.
