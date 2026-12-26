#!/usr/bin/env nu
#MISE description="Generate all provider API clients and shared support runtime from vendored OpenAPI specs"

def main [] {
    ^cargo run --locked --quiet --manifest-path codegen/Cargo.toml
}
