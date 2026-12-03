#!/usr/bin/env bash
# Runs every Rust ast-grep practice rule configured in sgconfig.yml.
set -euo pipefail

if [ ! -f sgconfig.yml ] || ! compgen -G '.ast-grep/rules/rust-*.yml' >/dev/null; then
  exit 0
fi

exec ast-grep scan --globs '*.rs' --error=unused-suppression --error=no-suppress-all "$@"
