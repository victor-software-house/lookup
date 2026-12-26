#!/usr/bin/env nu
#MISE description="Fail when any generated provider API client differs from a fresh run"

def main [] {
    ^cargo run --locked --quiet --manifest-path codegen/Cargo.toml -- --check
}
