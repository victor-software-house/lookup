#!/usr/bin/env bash
set -euo pipefail

cargo clippy --locked --workspace --all-features -- -D warnings
cargo clippy --locked --workspace --tests --examples --benches --all-features -- \
  -A clippy::indexing_slicing \
  -A clippy::string_slice \
  -A clippy::exit \
  -A clippy::mem_forget \
  -A unfulfilled_lint_expectations \
  -D warnings
