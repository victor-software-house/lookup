#!/usr/bin/env bash
# Runs every Rust ast-grep practice rule configured in sgconfig.yml.
set -euo pipefail

if [ ! -f sgconfig.yml ] || ! compgen -G '.ast-grep/rules/*.yml' >/dev/null; then
  exit 0
fi

ast-grep scan --globs '*.rs' \
  --error=unused-suppression --error=no-suppress-all "$@"
if compgen -G '.ast-grep/tests/*.yml' >/dev/null ||
  compgen -G '.ast-grep/tests/*.yaml' >/dev/null; then
  ast-grep test --skip-snapshot-tests
fi
