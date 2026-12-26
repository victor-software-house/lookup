#!/usr/bin/env nu
#MISE description="Generate all provider API clients and shared support runtime from vendored OpenAPI specs"

def main [] {
    with-env { CARGO_TARGET_DIR: "target/codegen" } {
        ^cargo run --locked --quiet --manifest-path codegen/Cargo.toml
    }
}
